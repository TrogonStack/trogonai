//! The file-mutation contract.
//!
//! The centerpiece is [`FileMutationTargets`], which is not a description of a
//! write but a *proof* about one. Between deciding a write is allowed and
//! performing it, the filesystem can change underneath: a directory on the path
//! can be swapped for a symlink pointing somewhere the user never authorized.
//! The proof records the device and inode of every directory walked, so the
//! authorization can be re-checked against the filesystem that is actually there
//! at write time rather than the one that was there at check time.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::rule_decision::RuleDecision;
use trogonai_harness_types::ContentHash;
pub use trogonai_harness_types::{FileIdentity, FileKind, MAX_FILE_TARGET_COMPONENTS, PathSpan};

mod constants;
use constants::MAX_PATH_BYTES;
pub use constants::{MAX_EXTERNAL_SCOPE_TAIL_BYTES, MAX_FILE_TARGET_PROOF_BYTES};

/// What a mutation does to a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationKind {
    /// Creates a file that does not exist.
    Create,
    /// Replaces the contents of an existing file.
    Overwrite,
    /// Edits part of an existing file.
    Edit,
    /// Deletes a path.
    Delete,
}

impl MutationKind {
    /// Whether the original contents survive the operation.
    #[must_use]
    pub fn is_destructive(self) -> bool {
        matches!(self, Self::Overwrite | Self::Delete)
    }
}

/// A pending change to one path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMutation {
    /// Absolute, already-resolved path.
    pub path: PathBuf,
    /// What will happen to it.
    pub kind: MutationKind,
}

/// Why a path could not be resolved to a mutation target.
///
/// Mirrors `FileTargetResolutionFailure`. Each arm is a distinct message the
/// model needs in order to correct itself, which is why they stay separate rather
/// than collapsing into one string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionError {
    /// The path resolved outside every workspace root.
    #[error("path resolves outside the workspace")]
    OutsideWorkspace,
    /// Nothing exists at the path.
    #[error("file not found")]
    NotFound,
    /// A `~` path was given but no home directory is configured.
    #[error("home directory is not set")]
    HomeNotSet,
    /// The path is not well formed.
    #[error("invalid path")]
    InvalidPath,
    /// The session has no workspace to resolve against.
    #[error("workspace unavailable")]
    WorkspaceUnavailable,
    /// The path had more components than the runtime will walk.
    #[error("too many path components")]
    TooManyComponents,
    /// The proof of what was walked exceeds what the runtime will carry.
    #[error("path proof exceeds the size trogonai will carry")]
    ProofTooLarge,
    /// The host refused access.
    #[error("access denied")]
    AccessDenied,
    /// A path component that had to be a directory was not.
    #[error("not a directory")]
    NotDirectory,
    /// Symlinks formed a loop.
    #[error("symlink loop")]
    SymlinkLoop,
    /// A single component was longer than the host accepts.
    #[error("name too long")]
    NameTooLong,
    /// The host rejected the path's bytes.
    #[error("bad path name")]
    BadPathName,
    /// The path changed between resolution and use, so the earlier decision no
    /// longer describes what would be written.
    #[error("path state changed during resolution")]
    StateChanged,
    /// The host does not support this operation on this path.
    #[error("unsupported path operation")]
    UnsupportedOperation,
    /// The host filesystem could not be reached at all.
    #[error("filesystem unavailable")]
    FilesystemUnavailable,
}

/// The name this error type had before error types carried the `Error` suffix.
pub type ResolutionFailure = ResolutionError;

impl ResolutionError {
    /// Spelled out rather than derived, like [`crate::DenialReason::tag_name`] and for
    /// the same reason: `@tagName` of this enum reaches the model inside the
    /// text of a refused file mutation, so a rename on the Rust side must not
    /// silently rewrite what a person reads in a transcript.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::OutsideWorkspace => "path_outside_workspace",
            Self::NotFound => "file_not_found",
            Self::HomeNotSet => "home_not_set",
            Self::InvalidPath => "invalid_path",
            Self::WorkspaceUnavailable => "workspace_unavailable",
            Self::TooManyComponents => "too_many_path_components",
            Self::ProofTooLarge => "policy_proof_too_large",
            Self::AccessDenied => "access_denied",
            Self::NotDirectory => "not_directory",
            Self::SymlinkLoop => "symlink_loop",
            Self::NameTooLong => "name_too_long",
            Self::BadPathName => "bad_path_name",
            Self::StateChanged => "path_state_changed",
            Self::UnsupportedOperation => "unsupported_path_operation",
            Self::FilesystemUnavailable => "filesystem_unavailable",
        }
    }
}

/// Whether the anchor is inside the workspace or deliberately outside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraversalScope {
    /// The anchor is a workspace root.
    Workspace,
    /// The anchor is outside the workspace, reached because the caller asked.
    External,
}

/// The verified directory the traversal starts from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraversalAnchor {
    /// Whether the anchor is in the workspace.
    pub scope: TraversalScope,
    /// How much of the canonical path the anchor covers.
    pub path_end: usize,
    /// Which directory the anchor is.
    pub identity: FileIdentity,
    /// The components below the anchor, in order, tiling the rest of the path.
    pub relative_components: Vec<PathSpan>,
}

/// Whether a directory on the path is there or would have to be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraversalState {
    /// The directory exists and was identified.
    Existing(FileIdentity),
    /// The directory does not exist. Creating it is authorized by the permission
    /// target at this index.
    Create {
        /// Index into the target list.
        permission_target_index: usize,
    },
}

/// One directory between the anchor and the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraversalDirectory {
    /// Which relative component this is.
    pub component_index: usize,
    /// How much of the canonical path it covers.
    pub path_end: usize,
    /// Whether it exists.
    pub state: TraversalState,
}

/// Whether a permission target names the file being written or a directory
/// above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionTargetKind {
    /// The entry being written.
    Target,
    /// A directory on the way to it.
    Parent,
}

impl PermissionTargetKind {
    /// Spelled out rather than derived, because these bytes go into the key a
    /// confirmed answer is remembered under, and a rename of the variant would
    /// otherwise silently forget every answer already given.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Parent => "parent",
        }
    }
}

/// What a permission target is being asked to authorize.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileTargetDisposition {
    /// Writing the entry itself.
    TargetEntry,
    /// Writing through a directory that is already there.
    ExistingParent,
    /// Creating a directory that is not.
    CreateParent,
}

impl FileTargetDisposition {
    /// Spelled out for the same reason as [`PermissionTargetKind::tag_name`].
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::TargetEntry => "target_entry",
            Self::ExistingParent => "existing_parent",
            Self::CreateParent => "create_parent",
        }
    }
}

/// A permission target before any policy has been applied to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPermissionTarget {
    /// Target or parent.
    pub kind: PermissionTargetKind,
    /// What it authorizes.
    pub disposition: FileTargetDisposition,
    /// How much of the canonical path it covers.
    pub path_end: usize,
    /// Which file it was, when it was there to identify.
    pub expected_identity: Option<FileIdentity>,
}

/// A permission target with the rules' answer attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluatedPermissionTarget {
    /// Target or parent.
    pub kind: PermissionTargetKind,
    /// What it authorizes.
    pub disposition: FileTargetDisposition,
    /// How much of the canonical path it covers.
    pub path_end: usize,
    /// Which file it was, when it was there to identify.
    pub expected_identity: Option<FileIdentity>,
    /// What the stored rules said.
    pub rule: RuleDecision,
    /// Whether a session grant may cover it.
    pub session_grant_allowed: bool,
}

/// The parts of a permission target the proof checks.
pub trait PermissionTargetShape {
    /// Target or parent.
    fn kind(&self) -> PermissionTargetKind;
    /// What it authorizes.
    fn disposition(&self) -> FileTargetDisposition;
    /// How much of the canonical path it covers.
    fn path_end(&self) -> usize;
    /// Which file it was.
    fn expected_identity(&self) -> Option<FileIdentity>;
}

impl PermissionTargetShape for ResolvedPermissionTarget {
    fn kind(&self) -> PermissionTargetKind {
        self.kind
    }
    fn disposition(&self) -> FileTargetDisposition {
        self.disposition
    }
    fn path_end(&self) -> usize {
        self.path_end
    }
    fn expected_identity(&self) -> Option<FileIdentity> {
        self.expected_identity
    }
}

impl PermissionTargetShape for EvaluatedPermissionTarget {
    fn kind(&self) -> PermissionTargetKind {
        self.kind
    }
    fn disposition(&self) -> FileTargetDisposition {
        self.disposition
    }
    fn path_end(&self) -> usize {
        self.path_end
    }
    fn expected_identity(&self) -> Option<FileIdentity> {
        self.expected_identity
    }
}

/// Why a proof was refused.
///
/// Naming the broken invariant cannot change the outcome, since every arm is a refusal, but it
/// is the difference between a debuggable rejection and a silent one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProofError {
    /// The canonical path is empty, relative, or longer than the host accepts.
    #[error("the canonical target path is not a usable absolute path")]
    TargetPathShape,
    /// The anchor covers none of the path, or more of it than exists, or is not
    /// a directory.
    #[error("the traversal anchor is not a directory covering part of the target path")]
    Anchor,
    /// There are no components, or more than the runtime will walk.
    #[error("the target path has no components, or more than {MAX_FILE_TARGET_COMPONENTS}")]
    ComponentCount,
    /// The components do not tile the path below the anchor.
    #[error("the path components do not cover the target path exactly once")]
    ComponentCoverage,
    /// The traversal does not have one entry per component below the target.
    #[error("the traversal does not describe every directory above the target")]
    TraversalShape,
    /// A directory was reported as existing below one that would be created.
    #[error("a directory below one that must be created was reported as existing")]
    TraversalOrder,
    /// Fewer than two permission targets, or more than one per component.
    #[error("the permission targets do not cover the entry and its parent")]
    TargetCount,
    /// A permission target does not match the thing it claims to authorize.
    #[error("a permission target does not match the path component it authorizes")]
    TargetMismatch,
    /// A permission target nothing refers to was carried along.
    #[error("a permission target authorizes nothing on the path")]
    UnusedTarget,
    /// The proof is larger than the runtime will carry.
    #[error("the proof exceeds {MAX_FILE_TARGET_PROOF_BYTES} bytes")]
    TooLarge,
}

impl From<ProofError> for ResolutionError {
    fn from(error: ProofError) -> Self {
        match error {
            ProofError::TooLarge => Self::ProofTooLarge,
            ProofError::ComponentCount => Self::TooManyComponents,
            _ => Self::InvalidPath,
        }
    }
}

/// A checked proof of what a mutation would touch and what authorized it.
///
/// Here the checks run in the constructor instead, so an invalid proof is not a value that
/// exists: there is no call site that can forget to ask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMutationTargets<T> {
    canonical_target_path: String,
    anchor: TraversalAnchor,
    traversal_directories: Vec<TraversalDirectory>,
    items: Vec<T>,
}

/// A proof with no policy attached yet.
pub type ResolvedFileMutationTargets = FileMutationTargets<ResolvedPermissionTarget>;

/// A proof carrying the rules' answer for each target.
pub type PolicyEvaluatedFileTargets = FileMutationTargets<EvaluatedPermissionTarget>;

impl<T: PermissionTargetShape> FileMutationTargets<T> {
    /// Checks a proof and takes ownership of it.
    ///
    /// # Errors
    ///
    /// Returns [`ProofError`] naming the first invariant that does not hold.
    pub fn new(
        canonical_target_path: impl Into<String>,
        anchor: TraversalAnchor,
        traversal_directories: Vec<TraversalDirectory>,
        items: Vec<T>,
    ) -> Result<Self, ProofError> {
        let targets = Self {
            canonical_target_path: canonical_target_path.into(),
            anchor,
            traversal_directories,
            items,
        };
        targets.check_target_path_shape()?;
        targets.check_permission_targets()?;
        let charge = proof_charge(
            targets.canonical_target_path.len(),
            targets.anchor.relative_components.len(),
            targets.traversal_directories.len(),
            targets.items.len(),
        )
        .ok_or(ProofError::TooLarge)?;
        if charge > MAX_FILE_TARGET_PROOF_BYTES {
            return Err(ProofError::TooLarge);
        }
        Ok(targets)
    }

    /// The full canonical path of the entry being written.
    #[must_use]
    pub fn canonical_target_path(&self) -> &str {
        &self.canonical_target_path
    }

    /// The verified directory the traversal starts from.
    #[must_use]
    pub fn anchor(&self) -> &TraversalAnchor {
        &self.anchor
    }

    /// The directories between the anchor and the target.
    #[must_use]
    pub fn traversal_directories(&self) -> &[TraversalDirectory] {
        &self.traversal_directories
    }

    /// The permission targets, the entry first and its parent second.
    #[must_use]
    pub fn items(&self) -> &[T] {
        &self.items
    }

    /// The anchor's own path.
    #[must_use]
    pub fn anchor_path(&self) -> &str {
        &self.canonical_target_path[..self.anchor.path_end]
    }

    /// One component's text.
    #[must_use]
    pub fn component(&self, span: PathSpan) -> &str {
        &self.canonical_target_path[span.start..span.end]
    }

    /// The path of a traversed directory.
    #[must_use]
    pub fn traversal_path(&self, entry: &TraversalDirectory) -> &str {
        &self.canonical_target_path[..entry.path_end]
    }

    /// The path a permission target covers.
    #[must_use]
    pub fn permission_path(&self, item: &T) -> &str {
        &self.canonical_target_path[..item.path_end()]
    }

    fn check_target_path_shape(&self) -> Result<(), ProofError> {
        let canonical = &self.canonical_target_path;
        if canonical.is_empty() || canonical.len() > MAX_PATH_BYTES {
            return Err(ProofError::TargetPathShape);
        }
        if !trogonai_harness_types::path::is_absolute(Path::new(canonical)) {
            return Err(ProofError::TargetPathShape);
        }
        if self.anchor.path_end == 0 || self.anchor.path_end > canonical.len() {
            return Err(ProofError::Anchor);
        }
        if !self.anchor.identity.is_directory() {
            return Err(ProofError::Anchor);
        }

        let components = &self.anchor.relative_components;
        if components.is_empty() || components.len() > MAX_FILE_TARGET_COMPONENTS {
            return Err(ProofError::ComponentCount);
        }
        if self.traversal_directories.len() != components.len() - 1 {
            return Err(ProofError::TraversalShape);
        }

        let bytes = canonical.as_bytes();
        let mut expected_start = self.anchor.path_end;
        if expected_start < bytes.len() && bytes[expected_start] == b'/' {
            expected_start += 1;
        }
        for component in components {
            if component.start != expected_start {
                return Err(ProofError::ComponentCoverage);
            }
            if component.end <= component.start || component.end > canonical.len() {
                return Err(ProofError::ComponentCoverage);
            }
            expected_start = component.end;
            if expected_start < bytes.len() && bytes[expected_start] == b'/' {
                expected_start += 1;
            }
        }
        if components[components.len() - 1].end != canonical.len() {
            return Err(ProofError::ComponentCoverage);
        }
        Ok(())
    }

    fn check_permission_targets(&self) -> Result<(), ProofError> {
        let components = &self.anchor.relative_components;
        let items = &self.items;
        if items.len() < 2 || items.len() > MAX_FILE_TARGET_COMPONENTS + 1 {
            return Err(ProofError::TargetCount);
        }
        if !matches(
            &items[0],
            PermissionTargetKind::Target,
            FileTargetDisposition::TargetEntry,
            self.canonical_target_path.len(),
            items[0].expected_identity(),
        ) {
            return Err(ProofError::TargetMismatch);
        }

        // Index 0 is the entry and index 1 its parent, so both are spoken for
        // before the walk starts. Everything else has to be claimed by a
        // directory that would be created, and index 1 is the one index a
        // directory may claim more than once because the parent is also the
        // last thing created.
        let mut used = vec![false; items.len()];
        used[0] = true;
        used[1] = true;

        let mut create_seen = false;
        for (index, entry) in self.traversal_directories.iter().enumerate() {
            if entry.component_index != index || entry.path_end != components[index].end {
                return Err(ProofError::TraversalShape);
            }
            match entry.state {
                TraversalState::Existing(identity) => {
                    if create_seen || !identity.is_directory() {
                        return Err(ProofError::TraversalOrder);
                    }
                }
                TraversalState::Create {
                    permission_target_index,
                } => {
                    create_seen = true;
                    if permission_target_index >= items.len() {
                        return Err(ProofError::TargetMismatch);
                    }
                    if used[permission_target_index] && permission_target_index != 1 {
                        return Err(ProofError::TargetMismatch);
                    }
                    if !matches(
                        &items[permission_target_index],
                        PermissionTargetKind::Parent,
                        FileTargetDisposition::CreateParent,
                        entry.path_end,
                        None,
                    ) {
                        return Err(ProofError::TargetMismatch);
                    }
                    used[permission_target_index] = true;
                }
            }
        }

        let parent_ok = match self.traversal_directories.last() {
            None => matches(
                &items[1],
                PermissionTargetKind::Parent,
                FileTargetDisposition::ExistingParent,
                self.anchor.path_end,
                Some(self.anchor.identity),
            ),
            Some(parent) => match parent.state {
                TraversalState::Existing(identity) => matches(
                    &items[1],
                    PermissionTargetKind::Parent,
                    FileTargetDisposition::ExistingParent,
                    parent.path_end,
                    Some(identity),
                ),
                TraversalState::Create {
                    permission_target_index,
                } => {
                    permission_target_index == 1
                        && matches(
                            &items[1],
                            PermissionTargetKind::Parent,
                            FileTargetDisposition::CreateParent,
                            parent.path_end,
                            None,
                        )
                }
            },
        };
        if !parent_ok {
            return Err(ProofError::TargetMismatch);
        }

        if used.iter().any(|claimed| !claimed) {
            return Err(ProofError::UnusedTarget);
        }
        Ok(())
    }
}

impl ResolvedFileMutationTargets {
    /// Attaches the policy answer for each target without touching the proof.
    ///
    /// Here the proof is moved through, so the path, the anchor and the traversal are the same
    /// bytes on both sides and no copy can disagree with its original.
    ///
    /// Infallible on purpose: `answer` may only add a decision and a grant flag,
    /// and every invariant [`FileMutationTargets::new`] checks is a property of
    /// the fields it cannot reach.
    #[must_use]
    pub fn with_policy(
        self,
        mut answer: impl FnMut(usize, &ResolvedPermissionTarget) -> (RuleDecision, bool),
    ) -> PolicyEvaluatedFileTargets {
        let items = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let (rule, session_grant_allowed) = answer(index, item);
                EvaluatedPermissionTarget {
                    kind: item.kind,
                    disposition: item.disposition,
                    path_end: item.path_end,
                    expected_identity: item.expected_identity,
                    rule,
                    session_grant_allowed,
                }
            })
            .collect();
        FileMutationTargets {
            canonical_target_path: self.canonical_target_path,
            anchor: self.anchor,
            traversal_directories: self.traversal_directories,
            items,
        }
    }
}

fn matches<T: PermissionTargetShape>(
    item: &T,
    kind: PermissionTargetKind,
    disposition: FileTargetDisposition,
    path_end: usize,
    expected_identity: Option<FileIdentity>,
) -> bool {
    item.kind() == kind
        && item.disposition() == disposition
        && item.path_end() == path_end
        && item.expected_identity() == expected_identity
}

/// What carrying a proof costs, or `None` when the arithmetic overflows.
///
/// This charges Rust's, so the cap binds on what the proof actually occupies here rather than
/// on what it would have occupied there.
#[must_use]
pub fn proof_charge(
    canonical_path_len: usize,
    component_count: usize,
    traversal_count: usize,
    item_count: usize,
) -> Option<usize> {
    let mut total = canonical_path_len;
    total = charge(total, component_count, size_of::<PathSpan>())?;
    total = charge(total, traversal_count, size_of::<TraversalDirectory>())?;
    charge(total, item_count, size_of::<EvaluatedPermissionTarget>())
}

fn charge(base: usize, count: usize, item_size: usize) -> Option<usize> {
    base.checked_add(count.checked_mul(item_size)?)
}

/// Which mutation tool a call came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationOperation {
    /// `write_file`, which replaces the whole contents.
    Write,
    /// `edit_file`, which replaces one span of them.
    Edit,
}

impl MutationOperation {
    /// The operation tag used to build mutation identities. Tool names remain separate because
    /// permission rules match them instead.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Edit => "edit",
        }
    }
}

/// A decoded mutation call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum MutationInput {
    /// Replace a file's contents.
    Write {
        /// The path as the model named it.
        path: String,
        /// What to write.
        content: String,
    },
    /// Replace spans of a file's contents, in order, all or none.
    Edit {
        /// The path as the model named it.
        path: String,
        /// The replacements, each applied to what the one before left. Never empty.
        edits: Vec<TextReplacement>,
    },
}

/// One exact-text replacement within an `edit_file` call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextReplacement {
    /// The text to find, which must occur exactly once.
    pub old_string: String,
    /// The text to put in its place.
    pub new_string: String,
}

impl MutationInput {
    /// An edit that replaces one span, the shape of a single-edit call.
    #[must_use]
    pub fn edit(path: impl Into<String>, old_string: impl Into<String>, new_string: impl Into<String>) -> Self {
        Self::Edit {
            path: path.into(),
            edits: vec![TextReplacement {
                old_string: old_string.into(),
                new_string: new_string.into(),
            }],
        }
    }

    /// The path the call named.
    #[must_use]
    pub fn path(&self) -> &str {
        match self {
            Self::Write { path, .. } | Self::Edit { path, .. } => path,
        }
    }

    /// Which tool this came from.
    #[must_use]
    pub fn operation(&self) -> MutationOperation {
        match self {
            Self::Write { .. } => MutationOperation::Write,
            Self::Edit { .. } => MutationOperation::Edit,
        }
    }
}

/// What was at the target before the mutation.
///
/// Generic over how the contents are held: a prepared mutation borrows them from
/// the buffer the file was read into, and a persisted record owns them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preimage<T = String> {
    /// Nothing was there.
    Absent,
    /// A file was there, with these contents.
    Present {
        /// What it held.
        content: T,
        /// The digest of what it held.
        content_hash: ContentHash,
    },
}

impl<T: AsRef<str>> Preimage<T> {
    /// Whether writing `after` would leave the file exactly as it is.
    ///
    /// Creating a file is never a no-op even when the content is empty, because
    /// the file not being there is the thing that changes.
    #[must_use]
    pub fn is_noop(&self, after: &str) -> bool {
        match self {
            Self::Absent => false,
            Self::Present { content, .. } => content.as_ref() == after,
        }
    }
}

/// What an approval is being asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileApprovalIntent {
    /// Permission to make the change.
    Mutation,
    /// Permission to reveal that the file already holds what would be written.
    EqualityDisclosure,
}

impl FileApprovalIntent {
    /// Spelled out for the same reason as [`MutationOperation::tag_name`]: a
    /// fingerprint is built from it, so it is a wire spelling rather than a
    /// label somebody reads.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::Mutation => "mutation",
            Self::EqualityDisclosure => "equality_disclosure",
        }
    }
}

/// How far an approval reaches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileApprovalScope {
    /// Every file in the workspace.
    WorkspaceFiles,
    /// One tree outside it.
    ExternalTree(String),
}

impl FileApprovalScope {
    /// Spelled out for the same reason as [`MutationOperation::tag_name`].
    #[must_use]
    pub const fn tag_name(&self) -> &'static str {
        match self {
            Self::WorkspaceFiles => "workspace_files",
            Self::ExternalTree(_) => "external_tree",
        }
    }
}

/// Whether a tool name is one the builtin components register their file mutations under.
///
/// Only for wording and presentation that has a name and nothing else to go on. Whether a
/// call is a change to a file is answered by its tool's declaration
/// ([`Tool::file_mutation`](crate::Tool::file_mutation)), never by this: a host tool may
/// declare a change under any name, and a tool merely called `write_file` declares none.
#[must_use]
pub fn is_mutation_tool(tool_name: &str) -> bool {
    tool_name == "write_file" || tool_name == "edit_file"
}

/// Whether a persisted tool result records a mutation that changed nothing.
///
/// Whether the call was a mutation is the caller's declaration-based answer;
/// this only reads the sentence.
#[must_use]
pub fn result_is_noop(output: &str) -> bool {
    output.starts_with("No changes to ")
}

/// Who approved a retained file change, as the host that commits it is told.
///
/// A host owns the side effect, so it is told whose approval it is acting on
/// rather than trusting that one exists. Nothing is ever recorded as a person's
/// answer unless a person was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MutationApprover {
    /// A person approved this change once.
    PersonOnce,
    /// A person approved this change and changes like it for the session.
    PersonAlways,
    /// The automatic reviewer gave a clear verdict on this change.
    Reviewer {
        /// How much damage the reviewer judged the change could do.
        risk: crate::review::Risk,
        /// The reviewer's own reason, as it gave it.
        rationale: crate::review::Rationale,
    },
    /// A configured rule, a session grant or the permission mode admitted it
    /// without anyone being asked.
    Rule,
}

#[cfg(test)]
mod tests;
