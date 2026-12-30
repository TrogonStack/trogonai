//! Host-owned resources for workspace file reads and staged mutations.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::collections::HashMap;
use std::fs;
use std::future::{Future, Ready, ready};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use futures_executor::block_on;
use trogonai_harness_contracts::permission::{ApprovedReadTarget, HeldReadResource};
use trogonai_harness_host::{
    CancelToken, Child, ChildEntry, Directory, DirectoryCoverage, DirectoryEntryLimit, DirectoryTree, FilePermissions,
    FinalSymlinkPolicy, OpenedRegularFile,
};
use trogonai_harness_host_native::NativeDirectoryTree;
use trogonai_harness_types::{ContentHash, ContentHasher, FileBirth, FileIdentity, FileKind};
use wasmtime::component::{Accessor, HasSelf, Linker, Resource, ResourceTable};

mod constants;
use constants::DEFAULT_DIRECTORY_SNAPSHOT_CAPACITY;

#[cfg(test)]
#[path = "workspace_files_snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
use crate::test_artifacts as cancellation_test_support;

#[cfg(test)]
#[path = "workspace_files_read_cancellation_tests.rs"]
mod read_cancellation_tests;

#[cfg(test)]
#[path = "workspace_files_search_cancellation_tests.rs"]
mod search_cancellation_tests;

#[cfg(test)]
#[path = "workspace_files_trap_tests.rs"]
mod trap_tests;

#[cfg(all(test, unix))]
#[path = "workspace_files_target_tests.rs"]
mod target_tests;

#[cfg(test)]
#[path = "workspace_files_identity_tests.rs"]
mod identity_tests;

#[cfg(test)]
#[path = "workspace_files_overlap_tests.rs"]
mod overlap_tests;

#[cfg(test)]
#[path = "workspace_files_offload_tests.rs"]
mod offload_tests;

/// Generated guest contract for the workspace mutation role.
#[allow(missing_docs)]
pub mod bindings;

use bindings::trogonstack::trogonai_tool::{
    types as wit_types, workspace_mutate as wit_mutate, workspace_read as wit_read,
};

pub(crate) type WorkspaceFileData = HasSelf<WorkspaceFiles>;

pub(crate) fn with_files<T, R>(
    accessor: &Accessor<T, WorkspaceFileData>,
    operation: impl FnOnce(&mut WorkspaceFiles) -> R,
) -> R {
    accessor.with(|mut access| operation(access.get()))
}

/// Links `workspace-read` into a store that owns a [`WorkspaceFiles`] field.
pub fn add_read_to_linker<T: Send>(
    linker: &mut Linker<T>,
    get: fn(&mut T) -> &mut WorkspaceFiles,
) -> wasmtime::Result<()> {
    wit_read::add_to_linker::<T, WorkspaceFileData>(linker, get)
}

/// Links `workspace-search` into a store that owns a [`WorkspaceFiles`] field.
pub fn add_search_to_linker<T: Send>(
    linker: &mut Linker<T>,
    get: fn(&mut T) -> &mut WorkspaceFiles,
) -> wasmtime::Result<()> {
    crate::workspace_search::add_to_linker(linker, get)
}

/// Links `workspace-read` and `workspace-mutate` into a store that owns a
/// [`WorkspaceFiles`] field.
pub fn add_mutation_to_linker<T: Send>(
    linker: &mut Linker<T>,
    get: fn(&mut T) -> &mut WorkspaceFiles,
) -> wasmtime::Result<()> {
    add_read_to_linker(linker, get)?;
    wit_mutate::add_to_linker::<T, WorkspaceFileData>(linker, get)
}

/// Adds workspace read and mutation imports for a store that is [`WorkspaceFiles`].
pub fn add_to_linker(linker: &mut Linker<WorkspaceFiles>) -> wasmtime::Result<()> {
    add_read_to_linker(linker, |state| state)?;
    wit_mutate::add_to_linker::<_, WorkspaceFileData>(linker, |state| state)
}

/// Limits applied before data enters the component boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceFileLimits {
    /// Maximum bytes returned by one read.
    pub read_bytes: usize,
    /// Maximum bytes accepted by one staged write.
    pub staged_write_bytes: usize,
    /// Maximum directory entries returned by one page.
    pub directory_entries: usize,
    /// Maximum bytes retained for a textual preview.
    pub preview_bytes: usize,
}

impl Default for WorkspaceFileLimits {
    fn default() -> Self {
        Self {
            read_bytes: 1024 * 1024,
            // The native preparation's bound, so a component can write any
            // file a native tool can.
            staged_write_bytes: trogonai_harness_tooling::MAX_CONTENT_BYTES,
            directory_entries: 256,
            preview_bytes: 16 * 1024,
        }
    }
}

/// Errors exposed by the workspace file boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceFileError {
    /// The workspace id was not admitted for this instance.
    #[error("workspace is not admitted")]
    PermissionDenied,
    /// The path was absent.
    #[error("entry was not found")]
    NotFound,
    /// The entry had the wrong kind.
    #[error("entry has the wrong kind")]
    WrongKind,
    /// A path tried to leave its admitted root or traverse a link.
    #[error("path escaped its admitted root")]
    EscapedRoot,
    /// An entry changed after its resource or precondition was minted.
    #[error("entry changed")]
    Conflict,
    /// The operation exceeded a host ceiling.
    #[error("host limit exceeded")]
    LimitExceeded,
    /// The destination already exists.
    #[error("entry already exists")]
    AlreadyExists,
    /// The directory was not empty.
    #[error("directory is not empty")]
    NotEmpty,
    /// Host policy refused the mutation.
    #[error("mutation was denied")]
    Denied,
    /// The operating system refused a file the host had admitted.
    #[error("operating system denied access")]
    OsPermissionDenied,
    /// The file is no longer the one the mutation was approved against.
    #[error("file changed since it was approved")]
    ChangedSinceApproval,
    /// The call was cancelled before mutation publication.
    #[error("mutation was cancelled")]
    Cancelled,
    /// The resource handle was stale or belonged to another table.
    #[error("invalid resource")]
    InvalidResource,
    /// The platform could not complete the operation.
    #[error("filesystem operation failed")]
    Failed,
}

/// Opaque identity plus content digest minted by the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRevision {
    identity: FileIdentity,
    content: ContentHash,
}

impl WorkspaceRevision {
    /// The length of [`WorkspaceRevision::identity_bytes`].
    pub const IDENTITY_BYTES: usize = 30;

    /// Encodes the host identity without exposing a native path.
    #[must_use]
    pub fn identity_bytes(&self) -> [u8; Self::IDENTITY_BYTES] {
        encode_identity(&self.identity)
    }

    /// Returns the content digest carried by the opaque revision.
    #[must_use]
    pub fn content_bytes(&self) -> [u8; 32] {
        *self.content.as_bytes()
    }

    /// Validates and reconstructs a revision returned by a component.
    pub fn from_opaque(identity: &[u8], content: &[u8]) -> Result<Self, WorkspaceFileError> {
        let identity: [u8; Self::IDENTITY_BYTES] = identity.try_into().map_err(|_| WorkspaceFileError::Conflict)?;
        let content: [u8; 32] = content.try_into().map_err(|_| WorkspaceFileError::Conflict)?;
        Ok(Self {
            identity: decode_identity(&identity).ok_or(WorkspaceFileError::Conflict)?,
            content: ContentHash::from_bytes(content),
        })
    }
}

/// The opaque form of an identity: device, inode, kind, then the birth time.
///
/// The birth is part of it because the device and inode alone are reused: a
/// revision minted for one file must not vouch for the next file the
/// filesystem gives the same inode number.
pub(crate) fn encode_identity(identity: &FileIdentity) -> [u8; WorkspaceRevision::IDENTITY_BYTES] {
    let mut bytes = [0_u8; WorkspaceRevision::IDENTITY_BYTES];
    bytes[..8].copy_from_slice(&identity.device.to_be_bytes());
    bytes[8..16].copy_from_slice(&identity.inode.to_be_bytes());
    bytes[16] = match identity.kind {
        FileKind::File => 0,
        FileKind::Directory => 1,
        FileKind::SymLink => 2,
        FileKind::Other => 3,
    };
    if let FileBirth::At { seconds, nanoseconds } = identity.birth {
        bytes[17] = 1;
        bytes[18..26].copy_from_slice(&seconds.to_be_bytes());
        bytes[26..30].copy_from_slice(&nanoseconds.to_be_bytes());
    }
    bytes
}

/// Reverses [`encode_identity`], refusing any encoding it would not produce.
fn decode_identity(bytes: &[u8; WorkspaceRevision::IDENTITY_BYTES]) -> Option<FileIdentity> {
    let kind = match bytes[16] {
        0 => FileKind::File,
        1 => FileKind::Directory,
        2 => FileKind::SymLink,
        3 => FileKind::Other,
        _ => return None,
    };
    let seconds = i64::from_be_bytes(bytes[18..26].try_into().ok()?);
    let nanoseconds = u32::from_be_bytes(bytes[26..30].try_into().ok()?);
    let birth = match bytes[17] {
        0 if seconds == 0 && nanoseconds == 0 => FileBirth::Unreported,
        1 if nanoseconds < 1_000_000_000 => FileBirth::At { seconds, nanoseconds },
        _ => return None,
    };
    Some(FileIdentity {
        device: u64::from_be_bytes(bytes[..8].try_into().ok()?),
        inode: u64::from_be_bytes(bytes[8..16].try_into().ok()?),
        kind,
        birth,
    })
}

/// Metadata safe to return across the component boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceMetadata {
    /// Entry kind without platform-specific mode bits.
    pub kind: FileKind,
    /// File length, or zero for a non-file entry.
    pub len: u64,
    /// Best-effort modification time.
    pub modified_unix_millis: Option<u64>,
    /// Host-minted revision.
    pub revision: WorkspaceRevision,
}

/// A directory entry whose name remains relative to the admitted directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceEntry {
    /// One path segment, never a native path.
    pub name: String,
    /// Current host metadata.
    pub metadata: WorkspaceMetadata,
}

/// A child as its directory names it, with nothing of it read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedEntry {
    /// The name, with no directory part.
    pub name: String,
    /// What the name is, with no link followed.
    pub kind: FileKind,
}

/// The names one directory read returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedEntries {
    /// The names read, in name order.
    pub entries: Vec<NamedEntry>,
    /// Whether the directory held more than was read.
    pub truncated: bool,
}

/// What a workspace id admitted for one approved target reaches.
///
/// A target grant is narrower than a root: the id names one file or one
/// directory, and no path beside or below it.
#[derive(Clone)]
enum TargetGrant {
    /// The one file of this name in the admitted parent: `open` and `stat`,
    /// both served from the file held since approval, never by the name.
    File {
        /// The name the guest reaches the file by.
        name: String,
        /// The file permission policy judged.
        file: Arc<dyn OpenedRegularFile>,
    },
    /// The admitted directory itself: `entries` and `stat`, never a child.
    Directory,
    /// The admitted directory and everything below it, reached by `search`
    /// alone: no `open`, `stat`, listing, or staging.
    SearchDirectory,
    /// The one held file of this name, reached by `search` alone and read
    /// from the file held since approval, never by the name.
    SearchFile {
        /// The name the search root names it by.
        name: String,
        /// The file permission policy judged.
        file: Arc<dyn OpenedRegularFile>,
    },
}

/// Which operations an approved target is lent for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetUse {
    /// `workspace-read`: the one file or the one directory level.
    Read,
    /// `workspace-search`: the file, or the directory and what is below it.
    Search,
}

/// What a search may reach through one admitted id.
pub(crate) enum SearchReach {
    /// A whole root: the workspace, or an approved external directory.
    Root,
    /// One approved external file, below the parent its id is rooted at.
    File {
        /// The name the file is reached by.
        name: String,
        /// The held file.
        file: Arc<dyn OpenedRegularFile>,
        /// The canonical parent the file's name is relative to.
        parent: PathBuf,
    },
}

/// The external target a call may reach, as the guest is told it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmittedTarget {
    /// The id the target is reached through.
    pub workspace_id: String,
    /// The one path within that id.
    pub relative_path: String,
    /// The canonical path named back to the model.
    pub shown: String,
}

/// A bounded directory page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryPage {
    /// Entries in stable lexical order.
    pub entries: Vec<WorkspaceEntry>,
    /// Host-minted continuation cursor.
    pub next: Option<String>,
    /// Whether more entries remain.
    pub truncated: bool,
}

/// Required state for a mutation target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Precondition {
    /// The target must not exist.
    Absent,
    /// The target must still have this host-minted revision.
    Matches(WorkspaceRevision),
}

/// An admitted path plus its required state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutationTarget {
    /// Opaque workspace id.
    pub workspace_id: String,
    /// Slash-separated path relative to the admitted root.
    pub relative_path: String,
    /// Required state at authorization and commit.
    pub expected: Precondition,
}

/// Permission behavior for a copied file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPermissions {
    /// Carry source permissions to the destination.
    PreserveSource,
    /// Use host defaults for a fresh destination.
    HostDefaults,
}

/// A single mutation prepared for host authorization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceChange {
    /// Atomically create or replace a file.
    Write {
        /// Destination and required prior state.
        target: MutationTarget,
        /// Complete replacement contents.
        bytes: Vec<u8>,
    },
    /// Remove one file or empty directory.
    Remove(MutationTarget),
    /// Atomically rename one entry.
    Rename {
        /// Existing source and its required revision.
        source: MutationTarget,
        /// Destination and its required prior state.
        destination: MutationTarget,
    },
    /// Atomically copy one file.
    Copy {
        /// Existing source and its required revision.
        source: MutationTarget,
        /// Destination and its required prior state.
        destination: MutationTarget,
        /// Permission behavior for the new file.
        permissions: CopyPermissions,
    },
    /// Create one directory, optionally including missing parents.
    CreateDirectory {
        /// Destination and required absent state.
        target: MutationTarget,
        /// Whether missing ancestors may also be created.
        parents: bool,
    },
}

/// What a prepared change does, as host policy sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutationKind {
    /// Creates a file that does not exist.
    Create,
    /// Replaces the contents of an existing file.
    Replace,
    /// Removes one entry.
    Remove,
    /// Renames one entry.
    Rename,
    /// Copies one file.
    Copy,
    /// Creates a directory.
    CreateDirectory,
}

/// Immutable information presented to host policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutationPreview {
    /// What the change does.
    pub kind: MutationKind,
    /// Admitted, guest-visible paths affected by the change.
    pub affected: Vec<(String, String)>,
    /// Bounded human-readable description.
    pub diff: String,
    /// Whether the description was truncated.
    pub truncated: bool,
}

/// Marker for a host-held open file resource.
pub enum OpenedFile {}

/// Marker for a host-held staged mutation resource.
pub enum StagedChange {}

struct OpenFileState {
    file: Arc<dyn OpenedRegularFile>,
    revision: WorkspaceRevision,
}

#[derive(Clone, Copy)]
pub(crate) struct ReadScope(u64);

struct PreparedRead {
    rep: u32,
    file: Arc<dyn OpenedRegularFile>,
    revision: WorkspaceRevision,
}

struct PreparedOpen {
    workspace_id: String,
    source: OpenSource,
    components: Vec<String>,
}

/// Where a prepared open finds its file.
enum OpenSource {
    /// Walked by name below an admitted root.
    Root(Arc<dyn Directory>),
    /// The file a target grant has held since approval.
    Held(Arc<dyn OpenedRegularFile>),
}

impl PreparedOpen {
    async fn open(&self) -> Result<(Arc<dyn OpenedRegularFile>, WorkspaceMetadata), WorkspaceFileError> {
        let root = match &self.source {
            OpenSource::Root(root) => root,
            OpenSource::Held(file) => {
                let metadata = metadata_for_opened_async(file.as_ref()).await?;
                return Ok((Arc::clone(file), metadata));
            }
        };
        let (name, parents) = self.components.split_last().ok_or(WorkspaceFileError::WrongKind)?;
        let mut parent = root.duplicate().await.map_err(map_fs_os)?;
        for segment in parents {
            parent = match parent.open_child(segment).await.map_err(map_fs_os)? {
                Child::Directory(directory) => directory,
                Child::SymLink => return Err(WorkspaceFileError::EscapedRoot),
            };
        }
        let file: Arc<dyn OpenedRegularFile> = Arc::from(
            parent
                .open_read_only_regular(Path::new(name), FinalSymlinkPolicy::NoFollow)
                .await
                .map_err(map_fs_os)?,
        );
        let metadata = metadata_for_opened_async(file.as_ref()).await?;
        Ok((file, metadata))
    }
}

/// A stat or a listing admitted against the store, walked without it, so
/// calls sharing the tool-roles thread overlap while one waits on the
/// filesystem.
struct PreparedLookup {
    workspace_id: String,
    relative_path: String,
    source: OpenSource,
    components: Vec<String>,
    snapshot_limit: DirectoryEntryLimit,
    page_entries: usize,
}

impl PreparedLookup {
    async fn stat(&self) -> Result<WorkspaceMetadata, WorkspaceFileError> {
        let root = match &self.source {
            OpenSource::Held(file) => return metadata_for_opened_async(file.as_ref()).await,
            OpenSource::Root(root) => root.as_ref(),
        };
        let Some((name, parents)) = self.components.split_last() else {
            return Ok(complete_directory_snapshot_async(root, self.snapshot_limit)
                .await?
                .metadata);
        };
        let parent = walk_directories(root, parents).await?;
        metadata_for_child_async(parent.as_ref(), name, self.snapshot_limit).await
    }

    async fn directory(&self) -> Result<Box<dyn Directory>, WorkspaceFileError> {
        match &self.source {
            // A file target's one name is a file, not a directory to list.
            OpenSource::Held(_) => Err(WorkspaceFileError::WrongKind),
            OpenSource::Root(root) => walk_directories(root.as_ref(), &self.components).await,
        }
    }

    async fn page(&self, cursor: Option<&str>, max_entries: u32) -> Result<DirectoryPage, WorkspaceFileError> {
        let directory = self.directory().await?;
        let before = complete_directory_snapshot_async(directory.as_ref(), self.snapshot_limit).await?;
        let offset = decode_cursor(
            cursor,
            &self.workspace_id,
            &self.relative_path,
            &before.metadata.revision,
        )?;
        let limit = usize::try_from(max_entries)
            .unwrap_or(usize::MAX)
            .min(self.page_entries);
        let mut entries = Vec::new();
        for child in before.entries.iter().skip(offset).take(limit) {
            entries.push(WorkspaceEntry {
                name: child.name.clone(),
                metadata: metadata_for_child_async(directory.as_ref(), &child.name, self.snapshot_limit).await?,
            });
        }
        let after = complete_directory_snapshot_async(directory.as_ref(), self.snapshot_limit)
            .await?
            .metadata;
        if after.revision != before.metadata.revision {
            return Err(WorkspaceFileError::Conflict);
        }
        let consumed = offset + entries.len();
        let truncated = consumed < before.entries.len();
        Ok(DirectoryPage {
            entries,
            next: truncated.then(|| {
                encode_cursor(
                    &self.workspace_id,
                    &self.relative_path,
                    &before.metadata.revision,
                    consumed,
                )
            }),
            truncated,
        })
    }

    async fn entries(&self, max_entries: u32) -> Result<NamedEntries, WorkspaceFileError> {
        let directory = self.directory().await?;
        let wanted = usize::try_from(max_entries)
            .unwrap_or(usize::MAX)
            .min(self.page_entries);
        // A read of no names still has to learn whether there were any.
        let limit =
            DirectoryEntryLimit::new(std::num::NonZeroUsize::new(wanted).unwrap_or(std::num::NonZeroUsize::MIN));
        let batch = directory.children_bounded(limit).await.map_err(map_fs)?;
        let complete = batch.coverage() == DirectoryCoverage::Complete;
        let mut entries: Vec<NamedEntry> = batch
            .into_entries()
            .into_iter()
            .map(|child| NamedEntry {
                name: child.name,
                kind: child.kind,
            })
            .collect();
        let truncated = !complete || entries.len() > wanted;
        entries.truncate(wanted);
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(NamedEntries { entries, truncated })
    }
}

struct StagedState {
    change: Option<PreparedChange>,
    preview: MutationPreview,
    authorized: bool,
}

/// A change that passed staging's checks that need no tree, waiting for its walk.
struct PendingStage {
    walk: MutationWalk,
    change: WorkspaceChange,
    preview: MutationPreview,
}

impl PendingStage {
    /// Walks the change on the blocking pool, keeping its preview.
    async fn walked(self) -> Result<(PreparedChange, MutationPreview), WorkspaceFileError> {
        let Self { walk, change, preview } = self;
        on_blocking_pool(move || walk.stage(change))
            .await
            .unwrap_or(Err(WorkspaceFileError::Failed))
            .map(|change| (change, preview))
    }
}

/// A settled, authorized change waiting for its walk.
/// The walk rechecks the call's token (see [`MutationWalk::unless_cancelled`]).
struct PendingCommit {
    walk: MutationWalk,
    change: PreparedChange,
}

impl PendingCommit {
    /// Applies the change on the blocking pool, answering the directory an
    /// approved change created, if any.
    async fn walked(self) -> Result<Option<FileIdentity>, WorkspaceFileError> {
        let Self { walk, change } = self;
        on_blocking_pool(move || walk.apply(change))
            .await
            .unwrap_or(Err(WorkspaceFileError::Failed))
    }
}

struct CompleteDirectorySnapshot {
    entries: Vec<ChildEntry>,
    metadata: WorkspaceMetadata,
}

struct ResolvedTarget {
    parent: Box<dyn Directory>,
    name: String,
    expected: Precondition,
}

struct RecursiveDirectoryTarget {
    base: Box<dyn Directory>,
    remaining: Vec<String>,
}

enum PreparedChange {
    Write {
        target: ResolvedTarget,
        bytes: Vec<u8>,
    },
    Remove(ResolvedTarget),
    Rename {
        source: ResolvedTarget,
        destination: ResolvedTarget,
    },
    Copy {
        source: ResolvedTarget,
        destination: ResolvedTarget,
        permissions: CopyPermissions,
    },
    CreateDirectory(RecursiveDirectoryTarget),
}

/// Host resource adapter for admitted workspace files.
///
/// # Blocking
///
/// The workspace tree may block whatever thread drives it, as the
/// [`Directory`] contract says. The tool-roles worker serves every call in
/// flight on one thread, so nothing that thread runs walks the tree: the
/// `workspace-read` imports walk it on the runtime's blocking pool through
/// `off_thread`, the `workspace-mutate` imports through [`MutationWalk`], and
/// the worker admits a call's workspace there too, through
/// [`on_blocking_pool`]. The synchronous methods here ([`Self::admit`],
/// [`Self::admit_target`], [`Self::admit_search_target`], [`Self::open`],
/// [`Self::read`], [`Self::opened_metadata`], [`Self::stat`],
/// [`Self::directory`], [`Self::entries`], [`Self::stage`],
/// [`Self::commit_staged`]) drive the tree in place instead: they are for a
/// caller already on a thread of its own, such as admission on the pool or a
/// synchronous test, and no guest import reaches them.
pub struct WorkspaceFiles {
    table: ResourceTable,
    roots: HashMap<String, Arc<dyn Directory>>,
    read_scopes: HashMap<u32, u64>,
    next_read_scope: u64,
    limits: WorkspaceFileLimits,
    directory_snapshot_limit: DirectoryEntryLimit,
    authorize: Arc<dyn Fn(&MutationPreview) -> bool + Send + Sync>,
    /// Where every workspace path is opened from: this machine's filesystem,
    /// unless the embedding supplies its own.
    directories: Arc<dyn DirectoryTree>,
    /// What a search walks to discover files: the same filesystem as
    /// `directories`, by path.
    files: Arc<dyn trogonai_harness_host::FileSystem>,
    /// Whether `directories` is this machine's filesystem, so a root may be
    /// resolved by its native path before it is opened.
    native_directories: bool,
    root_paths: HashMap<String, PathBuf>,
    /// Ids that reach one approved target rather than a whole root.
    target_grants: HashMap<String, TargetGrant>,
    /// The target the guest is told about, once one is admitted.
    admitted_target: Option<AdmittedTarget>,
    search_limits: crate::workspace_search::WorkspaceSearchLimits,
    search_cancel: CancelToken,
    /// The home directory the call carried, whose git config a search reads.
    search_home: Option<PathBuf>,
    /// The core's gate, asked about each file a search opens.
    search_judge: Option<trogonai_harness_tooling::search_read_judge::SearchReadJudge>,
    mutation_cancel: CancelToken,
    component_mutation_approval: Option<Arc<crate::mutation_approval::ComponentMutationApproval>>,
    /// The directory an approved change created for its file, once created:
    /// the one place that file may then be written.
    approved_directory: Option<FileIdentity>,
    next_staged_file: Arc<AtomicU64>,
    open_files: usize,
    staged_changes: usize,
}

impl WorkspaceFiles {
    /// Creates a default-deny adapter. Workspaces must be admitted explicitly.
    #[must_use]
    pub fn new(
        limits: WorkspaceFileLimits,
        authorize: impl Fn(&MutationPreview) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            table: ResourceTable::new(),
            roots: HashMap::new(),
            read_scopes: HashMap::new(),
            next_read_scope: 0,
            limits,
            directory_snapshot_limit: DirectoryEntryLimit::new(DEFAULT_DIRECTORY_SNAPSHOT_CAPACITY),
            authorize: Arc::new(authorize),
            directories: Arc::new(NativeDirectoryTree::new()),
            files: Arc::new(trogonai_harness_host_native::NativeFileSystem),
            native_directories: true,
            root_paths: HashMap::new(),
            target_grants: HashMap::new(),
            admitted_target: None,
            search_limits: crate::workspace_search::WorkspaceSearchLimits::default(),
            search_cancel: CancelToken::new(),
            search_home: None,
            search_judge: None,
            mutation_cancel: CancelToken::new(),
            component_mutation_approval: None,
            approved_directory: None,
            next_staged_file: Arc::new(AtomicU64::new(0)),
            open_files: 0,
            staged_changes: 0,
        }
    }

    /// Reaches every workspace path through the embedding's own files rather
    /// than this machine's filesystem: `directories` for opening, reading and
    /// changing them, and `files`, the same filesystem by path, for the file
    /// discovery a search does.
    ///
    /// An embedding that serves its own files hands them here, so a component
    /// reaches exactly what that embedding serves and nothing more. Roots
    /// admitted afterwards must then be absolute paths in that tree; they are
    /// not resolved through this machine's filesystem.
    pub fn set_host_files(
        &mut self,
        directories: Arc<dyn DirectoryTree>,
        files: Arc<dyn trogonai_harness_host::FileSystem>,
    ) {
        self.directories = directories;
        self.files = files;
        self.native_directories = false;
    }

    /// The filesystem a search discovers files through.
    pub(crate) fn search_files(&self) -> Arc<dyn trogonai_harness_host::FileSystem> {
        Arc::clone(&self.files)
    }

    /// Sets the trusted raw-child capacity for a complete directory revision.
    ///
    /// The default is 4096 immediate children, independent of the returned page
    /// limit. Requests cannot raise this host-owned acquisition ceiling.
    #[must_use]
    pub fn with_directory_snapshot_limit(mut self, limit: DirectoryEntryLimit) -> Self {
        self.directory_snapshot_limit = limit;
        self
    }

    pub(crate) fn set_component_mutation_approval(
        &mut self,
        approval: Arc<crate::mutation_approval::ComponentMutationApproval>,
    ) {
        self.component_mutation_approval = Some(approval);
        self.approved_directory = None;
    }

    /// Replaces the policy that settles authorization of a staged change.
    pub fn set_authorizer(&mut self, authorize: impl Fn(&MutationPreview) -> bool + Send + Sync + 'static) {
        self.authorize = Arc::new(authorize);
    }

    /// Replaces the ceilings every `workspace-search` call runs under.
    #[must_use]
    pub fn with_search_limits(mut self, limits: crate::workspace_search::WorkspaceSearchLimits) -> Self {
        self.search_limits = limits;
        self
    }

    /// Makes `cancel` the token searches observe.
    pub fn set_search_cancellation(&mut self, cancel: CancelToken) {
        self.search_cancel = cancel;
    }

    /// Makes `home` the directory whose user git config searches read, so a
    /// file ignored globally there is left out as natively. `None` reads only
    /// each repository's own config.
    pub fn set_search_home(&mut self, home: Option<PathBuf>) {
        self.search_home = home;
    }

    /// Makes `judge` the gate a search asks about each file below its root
    /// before reading it, so a rule that denies a file inside an allowed root
    /// holds as it does natively. `None` reads every file the root holds.
    pub fn set_search_judge(&mut self, judge: Option<trogonai_harness_tooling::search_read_judge::SearchReadJudge>) {
        self.search_judge = judge;
    }

    /// The gate a search asks about each file, if the call lent one.
    pub(crate) fn search_judge(&self) -> Option<trogonai_harness_tooling::search_read_judge::SearchReadJudge> {
        self.search_judge.clone()
    }

    /// The user git config a search reads: the one under the call's home, or
    /// none when the call carried no absolute home.
    pub(crate) fn search_git_config(&self) -> trogonai_harness_workspace::GitUserConfig {
        self.search_home
            .as_deref()
            .and_then(Path::to_str)
            .and_then(trogonai_harness_host::env::HomeDirectory::new)
            .map_or_else(
                trogonai_harness_workspace::GitUserConfig::none,
                trogonai_harness_workspace::GitUserConfig::at_home,
            )
    }

    pub(crate) fn set_mutation_cancellation(&mut self, cancel: CancelToken) {
        self.mutation_cancel = cancel;
    }

    pub(crate) const fn search_limits(&self) -> &crate::workspace_search::WorkspaceSearchLimits {
        &self.search_limits
    }

    pub(crate) fn search_cancellation(&self) -> CancelToken {
        self.search_cancel.clone()
    }

    /// The components of `path` inside the admitted workspace `workspace_id`.
    fn components(&self, workspace_id: &str, path: &str) -> Result<Vec<String>, WorkspaceFileError> {
        granted_components(&self.root_paths, &self.target_grants, workspace_id, path)
    }

    /// The components of `path` below the root of `workspace_id`, read as a
    /// model writes it: relative to the root, or absolute and inside it.
    pub(crate) fn rooted_components(&self, workspace_id: &str, path: &str) -> Result<Vec<String>, WorkspaceFileError> {
        rooted_components(self.root_paths.get(workspace_id).map(PathBuf::as_path), path)
    }

    /// Refuses an operation a target grant does not carry.
    fn whole_root(&self, workspace_id: &str) -> Result<(), WorkspaceFileError> {
        if self.target_grants.contains_key(workspace_id) {
            Err(WorkspaceFileError::PermissionDenied)
        } else {
            Ok(())
        }
    }

    /// `target` with its path as the admitted workspace names it.
    fn normalized_target(&self, mut target: MutationTarget) -> MutationTarget {
        if let Some(root) = self.root_paths.get(&target.workspace_id) {
            target.relative_path = relative_to_root(&target.relative_path, root);
        }
        target
    }

    /// `change` with every path it names as the admitted workspace names it, so
    /// a change by absolute path is checked and previewed as the same change.
    fn normalized_change(&self, change: WorkspaceChange) -> WorkspaceChange {
        match change {
            WorkspaceChange::Write { target, bytes } => WorkspaceChange::Write {
                target: self.normalized_target(target),
                bytes,
            },
            WorkspaceChange::Remove(target) => WorkspaceChange::Remove(self.normalized_target(target)),
            WorkspaceChange::Rename { source, destination } => WorkspaceChange::Rename {
                source: self.normalized_target(source),
                destination: self.normalized_target(destination),
            },
            WorkspaceChange::Copy {
                source,
                destination,
                permissions,
            } => WorkspaceChange::Copy {
                source: self.normalized_target(source),
                destination: self.normalized_target(destination),
                permissions,
            },
            WorkspaceChange::CreateDirectory { target, parents } => WorkspaceChange::CreateDirectory {
                target: self.normalized_target(target),
                parents,
            },
        }
    }

    /// Refuses a search through an id that a search may not walk as a root:
    /// one lent for reads, or one lent a single file.
    fn searchable_root(&self, workspace_id: &str) -> Result<(), WorkspaceFileError> {
        match self.target_grants.get(workspace_id) {
            None | Some(TargetGrant::SearchDirectory) => Ok(()),
            Some(_) => Err(WorkspaceFileError::PermissionDenied),
        }
    }

    /// What a search may reach through `workspace_id`.
    pub(crate) fn search_reach(&self, workspace_id: &str) -> Result<SearchReach, WorkspaceFileError> {
        match self.target_grants.get(workspace_id) {
            None | Some(TargetGrant::SearchDirectory) => Ok(SearchReach::Root),
            Some(TargetGrant::SearchFile { name, file }) => Ok(SearchReach::File {
                name: name.clone(),
                file: Arc::clone(file),
                parent: self
                    .root_paths
                    .get(workspace_id)
                    .cloned()
                    .ok_or(WorkspaceFileError::PermissionDenied)?,
            }),
            Some(_) => Err(WorkspaceFileError::PermissionDenied),
        }
    }

    pub(crate) fn root_path(&self, workspace_id: &str) -> Result<&Path, WorkspaceFileError> {
        self.searchable_root(workspace_id)?;
        self.root_paths
            .get(workspace_id)
            .map(PathBuf::as_path)
            .ok_or(WorkspaceFileError::PermissionDenied)
    }

    /// A duplicate of the held capability for an admitted workspace.
    pub(crate) fn duplicate_root(&self, workspace_id: &str) -> Result<Box<dyn Directory>, WorkspaceFileError> {
        self.searchable_root(workspace_id)?;
        block_on(self.root(workspace_id)?.duplicate()).map_err(map_fs)
    }

    /// Whether `components` name a directory or a regular file below the root,
    /// reached without following a link.
    pub(crate) fn search_target_kind(
        &self,
        workspace_id: &str,
        components: &[String],
    ) -> Result<FileKind, WorkspaceFileError> {
        self.searchable_root(workspace_id)?;
        if components.is_empty() {
            self.root(workspace_id)?;
            return Ok(FileKind::Directory);
        }
        let (parent, name) = self.resolve_parent_components(workspace_id, components)?;
        let state = block_on(parent.child_state(&name)).map_err(map_fs)?;
        Ok(state.identity.kind)
    }

    /// Admits one existing directory under an opaque component-visible id.
    pub fn admit(&mut self, workspace_id: impl Into<String>, root: impl AsRef<Path>) -> Result<(), WorkspaceFileError> {
        let root = if self.native_directories {
            let root = fs::canonicalize(root).map_err(map_io)?;
            let metadata = fs::symlink_metadata(&root).map_err(map_io)?;
            if !metadata.is_dir() {
                return Err(WorkspaceFileError::WrongKind);
            }
            root
        } else {
            // A supplied tree has no native path to resolve: the root is named
            // as it stands, and opening it walks the tree, refusing a link or a
            // file anywhere on the way.
            let root = root.as_ref();
            if !root.is_absolute() {
                return Err(WorkspaceFileError::PermissionDenied);
            }
            root.to_path_buf()
        };
        let directory = self.open_absolute_directory(&root)?;
        let workspace_id = workspace_id.into();
        self.root_paths.insert(workspace_id.clone(), root);
        self.roots.insert(workspace_id, Arc::from(directory));
        Ok(())
    }

    /// Admits one approved file or directory under `workspace_id`, and nothing
    /// beside or below it.
    ///
    /// `approved` is what permission policy judged: a canonical path, the
    /// identity held when it was judged, and the open resource both were read
    /// from. The target is served from that held resource and its path is
    /// never opened again, so a path retargeted since approval (a link, a
    /// file renamed or linked into place, or a file deleted and recreated
    /// under the same name, which may even reuse the inode) reaches nothing
    /// but the object judged. A file is reached by `open` and `stat`; a
    /// directory by `entries` and `stat`, which name its children without
    /// opening any.
    ///
    /// The held resource must still be what was judged: its identity must
    /// match, and a held file must still be named by the canonical path,
    /// because that path is what the guest is shown. A held directory has to
    /// list its children in bounded pages (`children_bounded`); one whose
    /// host cannot fails closed rather than reading anything else.
    pub fn admit_target(
        &mut self,
        workspace_id: impl Into<String>,
        approved: &ApprovedReadTarget,
    ) -> Result<AdmittedTarget, WorkspaceFileError> {
        self.admit_held(workspace_id.into(), approved, TargetUse::Read)
    }

    /// Admits one approved search root under `workspace_id`: a directory and
    /// everything below it, or one file alone, reached by `workspace-search`
    /// and nothing else.
    ///
    /// The checks are [`Self::admit_target`]'s: the target is served from the
    /// resource held since approval, which must still have the judged
    /// identity, and a held file must still be named by the canonical path.
    /// A directory is walked below the held handle, every file opened through
    /// it without following a link, so a search cannot leave the approved
    /// directory however its walk found a name. A file is read from its held
    /// handle alone. No id admitted this way opens, stats, lists, or stages
    /// anything.
    pub fn admit_search_target(
        &mut self,
        workspace_id: impl Into<String>,
        approved: &ApprovedReadTarget,
    ) -> Result<AdmittedTarget, WorkspaceFileError> {
        self.admit_held(workspace_id.into(), approved, TargetUse::Search)
    }

    fn admit_held(
        &mut self,
        workspace_id: String,
        approved: &ApprovedReadTarget,
        reach: TargetUse,
    ) -> Result<AdmittedTarget, WorkspaceFileError> {
        let judged = approved.target();
        let path = &judged.canonical_path;
        if !path.is_absolute() {
            return Err(WorkspaceFileError::EscapedRoot);
        }
        let shown = path.to_str().ok_or(WorkspaceFileError::Failed)?.to_owned();
        if self.roots.contains_key(&workspace_id) || self.target_grants.contains_key(&workspace_id) {
            return Err(WorkspaceFileError::Conflict);
        }
        let (root, parent, grant, relative_path) = match (judged.identity.kind, approved.held()) {
            (FileKind::File, HeldReadResource::File(file)) => {
                let parent = path.parent().ok_or(WorkspaceFileError::WrongKind)?;
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or(WorkspaceFileError::Failed)?
                    .to_owned();
                let state = block_on(file.state()).map_err(map_fs)?;
                if state.identity != judged.identity {
                    return Err(WorkspaceFileError::Conflict);
                }
                // A file deleted since it was judged has no path at all, and
                // one moved elsewhere has another: either way the name the
                // guest would be shown no longer names what it reads.
                match block_on(file.path_evidence()) {
                    Ok(evidence) if evidence == *path => {}
                    _ => return Err(WorkspaceFileError::Conflict),
                }
                let grant = match reach {
                    TargetUse::Read => TargetGrant::File {
                        name: name.clone(),
                        file: Arc::clone(file),
                    },
                    TargetUse::Search => TargetGrant::SearchFile {
                        name: name.clone(),
                        file: Arc::clone(file),
                    },
                };
                (None, parent.to_path_buf(), grant, name)
            }
            (FileKind::Directory, HeldReadResource::Directory(directory)) => {
                if block_on(directory.identity()).map_err(map_fs)? != judged.identity {
                    return Err(WorkspaceFileError::Conflict);
                }
                let grant = match reach {
                    TargetUse::Read => TargetGrant::Directory,
                    TargetUse::Search => TargetGrant::SearchDirectory,
                };
                (Some(Arc::clone(directory)), path.clone(), grant, ".".to_owned())
            }
            _ => return Err(WorkspaceFileError::WrongKind),
        };
        self.root_paths.insert(workspace_id.clone(), parent);
        if let Some(root) = root {
            self.roots.insert(workspace_id.clone(), root);
        }
        self.target_grants.insert(workspace_id.clone(), grant);
        let target = AdmittedTarget {
            workspace_id,
            relative_path,
            shown,
        };
        self.admitted_target = Some(target.clone());
        Ok(target)
    }

    /// The held file a file target grant serves at `components`, if any.
    ///
    /// The grant's own name is the only path it answers to; `components()`
    /// has already refused every other one.
    fn held_file(&self, workspace_id: &str, components: &[String]) -> Option<Arc<dyn OpenedRegularFile>> {
        match self.target_grants.get(workspace_id) {
            Some(TargetGrant::File { name, file }) if components == [name.clone()] => Some(Arc::clone(file)),
            _ => None,
        }
    }

    /// The external target admitted for this call, if any.
    #[must_use]
    pub fn admitted_target(&self) -> Option<&AdmittedTarget> {
        self.admitted_target.as_ref()
    }

    /// The external search root admitted for this call, if any. A target lent
    /// for reads is not one.
    pub(crate) fn search_target(&self) -> Option<&AdmittedTarget> {
        self.admitted_target.as_ref().filter(|target| {
            matches!(
                self.target_grants.get(&target.workspace_id),
                Some(TargetGrant::SearchDirectory | TargetGrant::SearchFile { .. })
            )
        })
    }

    /// Opens a file and binds the resource to its current identity and content.
    ///
    /// Blocks the calling thread while the tree answers; see
    /// [Blocking](Self#blocking).
    pub fn open(
        &mut self,
        workspace_id: &str,
        relative_path: &str,
    ) -> Result<Resource<OpenedFile>, WorkspaceFileError> {
        let components = self.components(workspace_id, relative_path)?;
        if let Some(file) = self.held_file(workspace_id, &components) {
            let metadata = metadata_for_opened(file.as_ref())?;
            return self.register_opened(file, metadata.revision);
        }
        let (parent, name) = self.resolve_parent(workspace_id, relative_path)?;
        let file =
            block_on(parent.open_read_only_regular(Path::new(&name), FinalSymlinkPolicy::NoFollow)).map_err(map_fs)?;
        let metadata = metadata_for_opened(file.as_ref())?;
        self.register_opened(Arc::from(file), metadata.revision)
    }

    fn register_opened(
        &mut self,
        file: Arc<dyn OpenedRegularFile>,
        revision: WorkspaceRevision,
    ) -> Result<Resource<OpenedFile>, WorkspaceFileError> {
        let next = self
            .next_read_scope
            .checked_add(1)
            .ok_or(WorkspaceFileError::LimitExceeded)?;
        let resource = self
            .table
            .push(OpenFileState { file, revision })
            .map(|resource| Resource::new_own(resource.rep()))
            .map_err(|_| WorkspaceFileError::LimitExceeded)?;
        self.read_scopes.insert(resource.rep(), self.next_read_scope);
        self.next_read_scope = next;
        self.open_files += 1;
        Ok(resource)
    }

    pub(crate) const fn read_scope(&self) -> ReadScope {
        ReadScope(self.next_read_scope)
    }

    pub(crate) fn release_reads_since(&mut self, scope: ReadScope) -> Result<(), WorkspaceFileError> {
        let abandoned: Vec<_> = self
            .read_scopes
            .iter()
            .filter_map(|(&rep, &created)| (created >= scope.0).then_some(rep))
            .collect();
        for rep in abandoned {
            self.drop_file(Resource::new_own(rep))?;
        }
        Ok(())
    }

    fn prepare_open(&self, workspace_id: String, relative: String) -> Result<PreparedOpen, WorkspaceFileError> {
        let components = self.components(&workspace_id, &relative)?;
        if let Some(file) = self.held_file(&workspace_id, &components) {
            return Ok(PreparedOpen {
                workspace_id,
                source: OpenSource::Held(file),
                components,
            });
        }
        let root = Arc::clone(
            self.roots
                .get(&workspace_id)
                .ok_or(WorkspaceFileError::PermissionDenied)?,
        );
        if components.is_empty() {
            return Err(WorkspaceFileError::WrongKind);
        }
        Ok(PreparedOpen {
            workspace_id,
            source: OpenSource::Root(root),
            components,
        })
    }

    fn finish_open(
        &mut self,
        prepared: &PreparedOpen,
        file: Arc<dyn OpenedRegularFile>,
        revision: WorkspaceRevision,
    ) -> Result<Resource<OpenedFile>, WorkspaceFileError> {
        // What was opened must still be what the id admits: the same root, or
        // the same held file.
        if !self.still_admitted(&prepared.workspace_id, &prepared.source, &prepared.components) {
            return Err(WorkspaceFileError::PermissionDenied);
        }
        self.register_opened(file, revision)
    }

    fn prepare_read(&self, rep: u32) -> Result<PreparedRead, WorkspaceFileError> {
        let state = self.open_state(&Resource::new_borrow(rep))?;
        Ok(PreparedRead {
            rep,
            file: Arc::clone(&state.file),
            revision: state.revision.clone(),
        })
    }

    fn validate_read(&self, prepared: &PreparedRead) -> Result<(), WorkspaceFileError> {
        let current = self.open_state(&Resource::new_borrow(prepared.rep))?;
        if !Arc::ptr_eq(&current.file, &prepared.file) || current.revision != prepared.revision {
            return Err(WorkspaceFileError::InvalidResource);
        }
        Ok(())
    }

    /// How many opened file resources the guest still holds.
    #[must_use]
    pub const fn open_file_count(&self) -> usize {
        self.open_files
    }

    /// How many staged changes the guest still holds, settled or not.
    #[must_use]
    pub const fn staged_change_count(&self) -> usize {
        self.staged_changes
    }

    /// Returns metadata only if the opened name still identifies the same content.
    ///
    /// Blocks the calling thread while the tree answers; see
    /// [Blocking](Self#blocking).
    pub fn opened_metadata(&self, file: &Resource<OpenedFile>) -> Result<WorkspaceMetadata, WorkspaceFileError> {
        let state = self.open_state(file)?;
        let metadata = metadata_for_opened(state.file.as_ref())?;
        if metadata.revision != state.revision {
            return Err(WorkspaceFileError::Conflict);
        }
        Ok(metadata)
    }

    /// Reads a bounded window after revalidating the resource revision.
    ///
    /// Blocks the calling thread while the tree answers; see
    /// [Blocking](Self#blocking).
    pub fn read(
        &self,
        file: &Resource<OpenedFile>,
        offset: u64,
        max_bytes: u32,
    ) -> Result<Vec<u8>, WorkspaceFileError> {
        let state = self.open_state(file)?;
        self.opened_metadata(file)?;
        let limit = usize::try_from(max_bytes)
            .unwrap_or(usize::MAX)
            .min(self.limits.read_bytes);
        block_on(state.file.read_range(offset, limit)).map_err(map_fs)
    }

    /// Releases an open file resource.
    pub fn drop_file(&mut self, file: Resource<OpenedFile>) -> Result<(), WorkspaceFileError> {
        let rep = file.rep();
        self.table
            .delete(Resource::<OpenFileState>::new_own(rep))
            .map(|_| {
                self.open_files -= 1;
                self.read_scopes.remove(&rep);
            })
            .map_err(|_| WorkspaceFileError::InvalidResource)
    }

    /// Returns current metadata for an admitted path.
    ///
    /// Blocks the calling thread while the tree answers; see
    /// [Blocking](Self#blocking).
    pub fn stat(&self, workspace_id: &str, relative_path: &str) -> Result<WorkspaceMetadata, WorkspaceFileError> {
        block_on(self.prepare_lookup(workspace_id, relative_path)?.stat())
    }

    /// Lists one bounded, revision-bound directory page.
    ///
    /// Blocks the calling thread while the tree answers; see
    /// [Blocking](Self#blocking).
    pub fn directory(
        &self,
        workspace_id: &str,
        relative_path: &str,
        cursor: Option<&str>,
        max_entries: u32,
    ) -> Result<DirectoryPage, WorkspaceFileError> {
        block_on(
            self.prepare_page(workspace_id, relative_path)?
                .page(cursor, max_entries),
        )
    }

    /// Names one directory level and the kind of each entry, reading only
    /// the directory.
    ///
    /// A listing names entries; it does not read them. Where
    /// [`Self::directory`] proves a revision for every entry, and so refuses a
    /// parent holding a child it cannot read or take a complete snapshot of,
    /// this opens no child at all. At most `max_entries` names are read,
    /// within the host's page ceiling, and a directory holding more says so.
    ///
    /// Blocks the calling thread while the tree answers; see
    /// [Blocking](Self#blocking).
    pub fn entries(
        &self,
        workspace_id: &str,
        relative_path: &str,
        max_entries: u32,
    ) -> Result<NamedEntries, WorkspaceFileError> {
        block_on(self.prepare_lookup(workspace_id, relative_path)?.entries(max_entries))
    }

    /// What a stat or a listing of `relative_path` reaches, taken from the
    /// store so the filesystem is then walked without holding it.
    fn prepare_lookup(&self, workspace_id: &str, relative_path: &str) -> Result<PreparedLookup, WorkspaceFileError> {
        let components = self.components(workspace_id, relative_path)?;
        let source = match self.held_file(workspace_id, &components) {
            Some(file) => OpenSource::Held(file),
            None => OpenSource::Root(Arc::clone(
                self.roots
                    .get(workspace_id)
                    .ok_or(WorkspaceFileError::PermissionDenied)?,
            )),
        };
        Ok(PreparedLookup {
            workspace_id: workspace_id.to_owned(),
            relative_path: relative_path.to_owned(),
            source,
            components,
            snapshot_limit: self.directory_snapshot_limit,
            page_entries: self.limits.directory_entries,
        })
    }

    /// [`Self::prepare_lookup`] for a revision-bound page, which a target
    /// grant does not carry: a page proves a revision for every child by
    /// opening it, and a grant names one directory and no child.
    fn prepare_page(&self, workspace_id: &str, relative_path: &str) -> Result<PreparedLookup, WorkspaceFileError> {
        self.whole_root(workspace_id)?;
        self.prepare_lookup(workspace_id, relative_path)
    }

    /// Whether `source` is still what `workspace_id` admits at `components`:
    /// the same root, or the same held file.
    fn still_admitted(&self, workspace_id: &str, source: &OpenSource, components: &[String]) -> bool {
        match source {
            OpenSource::Root(root) => self
                .roots
                .get(workspace_id)
                .is_some_and(|current| Arc::ptr_eq(current, root)),
            OpenSource::Held(held) => self
                .held_file(workspace_id, components)
                .is_some_and(|current| Arc::ptr_eq(&current, held)),
        }
    }

    /// Refuses an answer read through a lookup whose root or held file was
    /// replaced while it walked.
    fn finish_lookup<R>(&self, prepared: &PreparedLookup, answer: R) -> Result<R, WorkspaceFileError> {
        if self.still_admitted(&prepared.workspace_id, &prepared.source, &prepared.components) {
            Ok(answer)
        } else {
            Err(WorkspaceFileError::PermissionDenied)
        }
    }

    /// Prepares a mutation without changing the filesystem.
    ///
    /// Blocks the calling thread while the tree answers; the
    /// `workspace-mutate` import walks it on the blocking pool instead (see
    /// [`MutationWalk`]).
    pub fn stage(&mut self, change: WorkspaceChange) -> Result<Resource<StagedChange>, WorkspaceFileError> {
        let pending = self.begin_stage(change)?;
        let walked = pending.walk.stage(pending.change);
        self.finish_stage(walked.map(|change| (change, pending.preview)))
    }

    /// The checks staging makes without the tree, and what its walk needs.
    fn begin_stage(&self, change: WorkspaceChange) -> Result<PendingStage, WorkspaceFileError> {
        let change = self.normalized_change(change);
        if change_workspaces(&change).any(|id| self.target_grants.contains_key(id)) {
            return Err(WorkspaceFileError::Denied);
        }
        if matches!(&change, WorkspaceChange::Write { bytes, .. } if bytes.len() > self.limits.staged_write_bytes) {
            return Err(WorkspaceFileError::LimitExceeded);
        }
        if let Some(approval) = &self.component_mutation_approval {
            // A change approved into a missing directory may create exactly that
            // directory, once, before its write; nothing else may be staged.
            let creates_approved_directory = approval.matches_directory(&change) && self.approved_directory.is_none();
            if !creates_approved_directory {
                match approval.check(&change) {
                    crate::mutation_approval::ApprovalCheck::Matches => approval.note_write_staged(),
                    crate::mutation_approval::ApprovalCheck::Changed => {
                        approval.note_changed();
                        return Err(WorkspaceFileError::ChangedSinceApproval);
                    }
                    crate::mutation_approval::ApprovalCheck::Different => return Err(WorkspaceFileError::Denied),
                }
            }
        }
        Ok(PendingStage {
            preview: preview_for(&change, self.limits.preview_bytes),
            walk: self.mutation_walk(),
            change,
        })
    }

    /// Holds a walked change for the guest.
    fn finish_stage(
        &mut self,
        walked: Result<(PreparedChange, MutationPreview), WorkspaceFileError>,
    ) -> Result<Resource<StagedChange>, WorkspaceFileError> {
        let (change, preview) = walked?;
        let resource = self
            .table
            .push(StagedState {
                change: Some(change),
                preview,
                authorized: false,
            })
            .map(|resource| Resource::new_own(resource.rep()))
            .map_err(|_| WorkspaceFileError::LimitExceeded)?;
        self.staged_changes += 1;
        Ok(resource)
    }

    fn mutation_walk(&self) -> MutationWalk {
        MutationWalk {
            roots: self.roots.clone(),
            root_paths: self.root_paths.clone(),
            target_grants: self.target_grants.clone(),
            limits: self.limits,
            directory_snapshot_limit: self.directory_snapshot_limit,
            approval: self.component_mutation_approval.clone(),
            approved_directory: self.approved_directory,
            next_staged_file: Arc::clone(&self.next_staged_file),
            cancel: self.mutation_cancel.clone(),
        }
    }

    /// Returns the immutable preview captured at staging.
    pub fn preview(&self, staged: &Resource<StagedChange>) -> Result<MutationPreview, WorkspaceFileError> {
        Ok(self.staged_state(staged)?.preview.clone())
    }

    /// Lets host policy settle authorization. Truncated previews cannot be approved.
    pub fn authorize(&mut self, staged: &Resource<StagedChange>) -> Result<bool, WorkspaceFileError> {
        let key = Resource::<StagedState>::new_borrow(staged.rep());
        let state = self.table.get(&key).map_err(|_| WorkspaceFileError::InvalidResource)?;
        if state.change.is_none() {
            return Err(WorkspaceFileError::InvalidResource);
        }
        if self.mutation_cancel.is_cancelled() {
            return Err(WorkspaceFileError::Cancelled);
        }
        let preview = state.preview.clone();
        let allowed = !preview.truncated && (self.authorize)(&preview);
        if self.mutation_cancel.is_cancelled() {
            return Err(WorkspaceFileError::Cancelled);
        }
        self.table
            .get_mut(&key)
            .map_err(|_| WorkspaceFileError::InvalidResource)?
            .authorized = allowed;
        Ok(allowed)
    }

    /// Revalidates and applies the prepared change, consuming the resource.
    pub fn commit(&mut self, staged: Resource<StagedChange>) -> Result<(), WorkspaceFileError> {
        let outcome = self.commit_staged(&Resource::new_borrow(staged.rep()));
        let released = self.drop_staged(staged);
        outcome.and(released)
    }

    /// Aborts a staged change by consuming its host resource.
    pub fn abort(&mut self, staged: Resource<StagedChange>) -> Result<(), WorkspaceFileError> {
        self.abort_staged(&Resource::new_borrow(staged.rep()));
        self.drop_staged(staged)
    }

    /// Applies the change a guest still holds a handle to.
    ///
    /// The change is spent whatever the outcome: a denied or failed commit
    /// cannot be retried, and the host table slot stays reserved until the
    /// handle is dropped so a stale handle never names a later change.
    ///
    /// Blocks the calling thread while the tree answers; the
    /// `workspace-mutate` import walks it on the blocking pool instead (see
    /// [`MutationWalk`]).
    pub fn commit_staged(&mut self, staged: &Resource<StagedChange>) -> Result<(), WorkspaceFileError> {
        let pending = self.begin_commit(staged)?;
        let applied = pending.walk.apply(pending.change);
        self.finish_commit(applied)
    }

    /// Settles the change before anything walks the tree, so a commit whose
    /// caller stops waiting can never be started twice.
    fn begin_commit(&mut self, staged: &Resource<StagedChange>) -> Result<PendingCommit, WorkspaceFileError> {
        let state = self
            .table
            .get_mut(&Resource::<StagedState>::new_borrow(staged.rep()))
            .map_err(|_| WorkspaceFileError::InvalidResource)?;
        let change = state.change.take().ok_or(WorkspaceFileError::InvalidResource)?;
        if self.mutation_cancel.is_cancelled() {
            return Err(WorkspaceFileError::Cancelled);
        }
        if !state.authorized {
            return Err(WorkspaceFileError::Denied);
        }
        Ok(PendingCommit {
            walk: self.mutation_walk(),
            change,
        })
    }

    /// Records the directory an approved change created, the one place its
    /// file may then be written. A commit whose answer never arrives records
    /// none, so that write fails closed.
    fn finish_commit(
        &mut self,
        applied: Result<Option<FileIdentity>, WorkspaceFileError>,
    ) -> Result<(), WorkspaceFileError> {
        if let Some(created) = applied? {
            self.approved_directory = Some(created);
        }
        Ok(())
    }

    /// Discards the change a guest still holds a handle to.
    pub fn abort_staged(&mut self, staged: &Resource<StagedChange>) {
        if let Ok(state) = self.table.get_mut(&Resource::<StagedState>::new_borrow(staged.rep())) {
            state.change = None;
            state.authorized = false;
        }
    }

    /// Releases a staged change, aborting it if it was never settled.
    pub fn drop_staged(&mut self, staged: Resource<StagedChange>) -> Result<(), WorkspaceFileError> {
        self.table
            .delete(Resource::<StagedState>::new_own(staged.rep()))
            .map(|_| {
                self.staged_changes -= 1;
            })
            .map_err(|_| WorkspaceFileError::InvalidResource)
    }

    fn open_state(&self, file: &Resource<OpenedFile>) -> Result<&OpenFileState, WorkspaceFileError> {
        self.table
            .get(&Resource::<OpenFileState>::new_borrow(file.rep()))
            .map_err(|_| WorkspaceFileError::InvalidResource)
    }

    fn staged_state(&self, staged: &Resource<StagedChange>) -> Result<&StagedState, WorkspaceFileError> {
        self.table
            .get(&Resource::<StagedState>::new_borrow(staged.rep()))
            .map_err(|_| WorkspaceFileError::InvalidResource)
    }

    fn root(&self, workspace_id: &str) -> Result<&dyn Directory, WorkspaceFileError> {
        self.roots
            .get(workspace_id)
            .map(Arc::as_ref)
            .ok_or(WorkspaceFileError::PermissionDenied)
    }

    fn open_absolute_directory(&self, path: &Path) -> Result<Box<dyn Directory>, WorkspaceFileError> {
        let mut directory = self.unless_cancelled(self.directories.root())?;
        for component in path.components() {
            let Component::Normal(name) = component else {
                continue;
            };
            let name = name.to_str().ok_or(WorkspaceFileError::Failed)?;
            directory = match self.unless_cancelled(directory.open_child(name))? {
                Child::Directory(directory) => directory,
                Child::SymLink => return Err(WorkspaceFileError::EscapedRoot),
            };
        }
        Ok(directory)
    }

    /// Waits for `operation` unless the call is cancelled first.
    ///
    /// Admission opens the root before the component runs, on a blocking-pool
    /// thread. A host that never answers that open would otherwise hold that
    /// thread after the call has already answered Cancelled; racing the
    /// call's token drops the open instead.
    fn unless_cancelled<T>(
        &self,
        operation: impl std::future::Future<Output = Result<T, trogonai_harness_host::FsError>>,
    ) -> Result<T, WorkspaceFileError> {
        let cancel = self.mutation_cancel.clone();
        block_on(async {
            let operation = std::pin::pin!(operation);
            let cancelled = std::pin::pin!(cancel.cancelled());
            match futures_util::future::select(operation, cancelled).await {
                futures_util::future::Either::Left((result, _)) => result.map_err(map_fs),
                futures_util::future::Either::Right(((), _)) => Err(WorkspaceFileError::Cancelled),
            }
        })
    }

    fn resolve_parent(
        &self,
        workspace_id: &str,
        relative: &str,
    ) -> Result<(Box<dyn Directory>, String), WorkspaceFileError> {
        let components = self.components(workspace_id, relative)?;
        self.resolve_parent_components(workspace_id, &components)
    }

    fn resolve_parent_components(
        &self,
        workspace_id: &str,
        components: &[String],
    ) -> Result<(Box<dyn Directory>, String), WorkspaceFileError> {
        let (name, parents) = components.split_last().ok_or(WorkspaceFileError::WrongKind)?;
        let directory = block_on(walk_directories(self.root(workspace_id)?, parents))?;
        Ok((directory, name.clone()))
    }
}

/// The components of `path` inside the admitted workspace `workspace_id`, as
/// far as a target grant on that id reaches.
fn granted_components(
    root_paths: &HashMap<String, PathBuf>,
    target_grants: &HashMap<String, TargetGrant>,
    workspace_id: &str,
    path: &str,
) -> Result<Vec<String>, WorkspaceFileError> {
    let components = rooted_components(root_paths.get(workspace_id).map(PathBuf::as_path), path)?;
    // A target grant reaches its one path: the file's own name below the
    // parent it was admitted through, or the directory itself.
    match target_grants.get(workspace_id) {
        None => Ok(components),
        Some(TargetGrant::File { name, .. }) if components.len() == 1 && components[0] == *name => Ok(components),
        Some(TargetGrant::Directory) if components.is_empty() => Ok(components),
        Some(_) => Err(WorkspaceFileError::EscapedRoot),
    }
}

/// What staging or committing a change walks, copied out of the store.
///
/// The `workspace-mutate` imports are served on the one tool-roles thread,
/// which every call in flight on the tool-roles worker shares, and a host
/// directory tree such as the native one makes its syscalls inline. An import
/// takes this out of the store, walks it on the runtime's blocking pool, and
/// puts only the answer back (see [`on_blocking_pool`]). Every proof the walk
/// makes is the one an inline walk made, against the same held handles: the
/// approval's anchor and parent identities when staging, and every target's
/// precondition again when committing.
#[derive(Clone)]
struct MutationWalk {
    roots: HashMap<String, Arc<dyn Directory>>,
    root_paths: HashMap<String, PathBuf>,
    target_grants: HashMap<String, TargetGrant>,
    limits: WorkspaceFileLimits,
    directory_snapshot_limit: DirectoryEntryLimit,
    approval: Option<Arc<crate::mutation_approval::ComponentMutationApproval>>,
    /// The directory an approved change created, as the store held it when
    /// this was copied out.
    approved_directory: Option<FileIdentity>,
    next_staged_file: Arc<AtomicU64>,
    /// The call's token, checked again right before a commit changes the
    /// tree: the walk runs on the blocking pool after `begin_commit` checked
    /// it, and a call cancelled in between must not land its change.
    cancel: CancelToken,
}

impl MutationWalk {
    /// Refuses to go on once the call is cancelled.
    ///
    /// A commit checks this when its walk starts and again right before its
    /// first step that changes the tree. A cancel that arrives after that step does not undo it: the
    /// commit answers what it did, and the guest, which still waits on the
    /// commit, reports that.
    fn unless_cancelled(&self) -> Result<(), WorkspaceFileError> {
        if self.cancel.is_cancelled() {
            return Err(WorkspaceFileError::Cancelled);
        }
        Ok(())
    }

    fn components(&self, workspace_id: &str, path: &str) -> Result<Vec<String>, WorkspaceFileError> {
        granted_components(&self.root_paths, &self.target_grants, workspace_id, path)
    }

    fn root(&self, workspace_id: &str) -> Result<&dyn Directory, WorkspaceFileError> {
        self.roots
            .get(workspace_id)
            .map(Arc::as_ref)
            .ok_or(WorkspaceFileError::PermissionDenied)
    }

    fn resolve_parent(
        &self,
        workspace_id: &str,
        relative: &str,
    ) -> Result<(Box<dyn Directory>, String), WorkspaceFileError> {
        let components = self.components(workspace_id, relative)?;
        let (name, parents) = components.split_last().ok_or(WorkspaceFileError::WrongKind)?;
        let directory = block_on(walk_directories(self.root(workspace_id)?, parents))?;
        Ok((directory, name.clone()))
    }

    /// Proves `change` against the tree and resolves every target it names.
    ///
    /// Under a component approval the root must still be the approval's
    /// anchor, and the directory the change lands in the one it approved.
    fn stage(&self, change: WorkspaceChange) -> Result<PreparedChange, WorkspaceFileError> {
        if let Some(approval) = &self.approval {
            let root = self.roots.get(approval.workspace()).ok_or(WorkspaceFileError::Denied)?;
            if block_on(root.identity()).map_err(map_fs)? != approval.anchor() {
                return Err(WorkspaceFileError::Conflict);
            }
        }
        let change = self.prepare(change)?;
        if let Some(approval) = &self.approval {
            let (directory, expected) = match &change {
                // The missing directories are created from the deepest one that
                // existed when the change was approved.
                PreparedChange::CreateDirectory(target) => (&target.base, approval.parent()),
                // The file goes in the directory the approval names: the one it
                // created, when it had to create one.
                PreparedChange::Write { target, .. } => (
                    &target.parent,
                    match approval.created_directory() {
                        Some(_) => self.approved_directory.ok_or(WorkspaceFileError::Conflict)?,
                        None => approval.parent(),
                    },
                ),
                _ => return Err(WorkspaceFileError::Denied),
            };
            if block_on(directory.identity()).map_err(map_fs)? != expected {
                return Err(WorkspaceFileError::Conflict);
            }
        }
        Ok(change)
    }

    fn metadata_for_child(&self, parent: &dyn Directory, name: &str) -> Result<WorkspaceMetadata, WorkspaceFileError> {
        block_on(metadata_for_child_async(parent, name, self.directory_snapshot_limit))
    }

    fn resolved_target(&self, target: MutationTarget) -> Result<ResolvedTarget, WorkspaceFileError> {
        let (parent, name) = self.resolve_parent(&target.workspace_id, &target.relative_path)?;
        let resolved = ResolvedTarget {
            parent,
            name,
            expected: target.expected,
        };
        self.validate_target(&resolved)?;
        Ok(resolved)
    }

    fn validate_target(&self, target: &ResolvedTarget) -> Result<(), WorkspaceFileError> {
        match &target.expected {
            Precondition::Absent => match block_on(target.parent.child_state(&target.name)) {
                Err(trogonai_harness_host::FsError::NotFound(_)) => Ok(()),
                Ok(_) => Err(WorkspaceFileError::Conflict),
                Err(error) => Err(map_fs(error)),
            },
            Precondition::Matches(expected) => {
                let actual = self.metadata_for_child(target.parent.as_ref(), &target.name)?;
                if &actual.revision == expected {
                    Ok(())
                } else {
                    Err(WorkspaceFileError::Conflict)
                }
            }
        }
    }

    fn prepare(&self, change: WorkspaceChange) -> Result<PreparedChange, WorkspaceFileError> {
        Ok(match change {
            WorkspaceChange::Write { target, bytes } => {
                let wrong_kind = matches!(&target.expected, Precondition::Matches(revision) if revision.identity.kind != FileKind::File);
                let target = self.resolved_target(target)?;
                if wrong_kind {
                    return Err(WorkspaceFileError::WrongKind);
                }
                PreparedChange::Write { target, bytes }
            }
            WorkspaceChange::Remove(target) => PreparedChange::Remove(self.resolved_target(target)?),
            WorkspaceChange::Rename { source, destination } => PreparedChange::Rename {
                source: self.resolved_target(source)?,
                destination: self.resolved_target(destination)?,
            },
            WorkspaceChange::Copy {
                source,
                destination,
                permissions,
            } => PreparedChange::Copy {
                source: self.resolved_target(source)?,
                destination: self.resolved_target(destination)?,
                permissions,
            },
            WorkspaceChange::CreateDirectory { target, parents } => {
                PreparedChange::CreateDirectory(self.prepare_directory(target, parents)?)
            }
        })
    }

    fn prepare_directory(
        &self,
        target: MutationTarget,
        parents: bool,
    ) -> Result<RecursiveDirectoryTarget, WorkspaceFileError> {
        if !matches!(target.expected, Precondition::Absent) {
            return Err(WorkspaceFileError::Conflict);
        }
        let components = self.components(&target.workspace_id, &target.relative_path)?;
        if components.is_empty() {
            return Err(WorkspaceFileError::Conflict);
        }
        let mut directory = block_on(self.root(&target.workspace_id)?.duplicate()).map_err(map_fs)?;
        for (index, name) in components.iter().enumerate() {
            match block_on(directory.open_child(name)) {
                Ok(Child::Directory(next)) if parents && index + 1 < components.len() => {
                    directory = next;
                }
                Ok(Child::Directory(_)) => return Err(WorkspaceFileError::Conflict),
                Ok(Child::SymLink) => return Err(WorkspaceFileError::EscapedRoot),
                Err(trogonai_harness_host::FsError::NotFound(_)) => {
                    if !parents && index + 1 != components.len() {
                        return Err(WorkspaceFileError::NotFound);
                    }
                    return Ok(RecursiveDirectoryTarget {
                        base: directory,
                        remaining: components[index..].to_vec(),
                    });
                }
                Err(error) => return Err(map_fs(error)),
            }
        }
        Err(WorkspaceFileError::Conflict)
    }

    /// Applies `change`, answering the identity of the directory an approved
    /// change created for its file, when it created one.
    fn apply(&self, change: PreparedChange) -> Result<Option<FileIdentity>, WorkspaceFileError> {
        self.unless_cancelled()?;
        match change {
            PreparedChange::Write { target, bytes } => {
                let permissions = self.target_permissions(&target)?;
                self.atomic_write(target, &bytes, permissions).map(|()| None)
            }
            PreparedChange::Remove(target) => {
                self.validate_target(&target)?;
                let state = block_on(target.parent.child_state(&target.name)).map_err(map_fs)?;
                self.unless_cancelled()?;
                if state.identity.kind == FileKind::Directory {
                    block_on(target.parent.remove_child_dir(&target.name)).map_err(map_fs)?;
                } else {
                    block_on(target.parent.remove_child_file(&target.name)).map_err(map_fs)?;
                }
                Ok(None)
            }
            PreparedChange::Rename { source, destination } => {
                self.validate_target(&source)?;
                self.validate_target(&destination)?;
                let replace = matches!(destination.expected, Precondition::Matches(_));
                self.unless_cancelled()?;
                block_on(source.parent.rename_child_to(
                    &source.name,
                    destination.parent.as_ref(),
                    &destination.name,
                    replace,
                ))
                .map_err(map_fs)?;
                Ok(None)
            }
            PreparedChange::Copy {
                source,
                destination,
                permissions,
            } => {
                self.validate_target(&source)?;
                let file = block_on(
                    source
                        .parent
                        .open_read_only_regular(Path::new(&source.name), FinalSymlinkPolicy::NoFollow),
                )
                .map_err(map_fs)?;
                let source_metadata = metadata_for_opened(file.as_ref())?;
                if !matches!(&source.expected, Precondition::Matches(expected) if *expected == source_metadata.revision)
                {
                    return Err(WorkspaceFileError::Conflict);
                }
                let bytes = read_bounded(file.as_ref(), self.limits.staged_write_bytes)?;
                let permissions = match permissions {
                    CopyPermissions::PreserveSource => block_on(file.state()).map_err(map_fs)?.permissions,
                    CopyPermissions::HostDefaults => FilePermissions::DEFAULT_FILE,
                };
                self.atomic_write(destination, &bytes, permissions).map(|()| None)
            }
            PreparedChange::CreateDirectory(target) => {
                // Checked on entry; once the first directory is made the chain
                // is finished, so a cancel never leaves half of it behind.
                let mut directory = target.base;
                for name in target.remaining {
                    block_on(directory.create_child_dir(&name)).map_err(map_fs)?;
                    if let Some(approval) = &self.approval {
                        approval.note_directory_created();
                    }
                    directory = match block_on(directory.open_child(&name)).map_err(map_fs)? {
                        Child::Directory(directory) => directory,
                        Child::SymLink => return Err(WorkspaceFileError::Conflict),
                    };
                }
                // Under an approval this was its one directory; the write that
                // follows must land in what was just made, not a replacement.
                if self.approval.is_some() {
                    return Ok(Some(block_on(directory.identity()).map_err(map_fs)?));
                }
                Ok(None)
            }
        }
    }

    fn target_permissions(&self, target: &ResolvedTarget) -> Result<FilePermissions, WorkspaceFileError> {
        match target.expected {
            Precondition::Absent => Ok(FilePermissions::DEFAULT_FILE),
            Precondition::Matches(_) => block_on(target.parent.child_state(&target.name))
                .map(|state| state.permissions)
                .map_err(map_fs),
        }
    }

    fn atomic_write(
        &self,
        target: ResolvedTarget,
        bytes: &[u8],
        permissions: FilePermissions,
    ) -> Result<(), WorkspaceFileError> {
        self.validate_target(&target)?;
        let (temporary_name, mut temporary) = loop {
            let next = self.next_staged_file.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            let name = format!(".trogonai-staged-{next:016x}");
            match block_on(target.parent.create_child_file(&name, permissions)) {
                Ok(file) => break (name, file),
                Err(trogonai_harness_host::FsError::AlreadyExists(_)) => continue,
                Err(error) => return Err(map_fs(error)),
            }
        };
        let result = (|| {
            block_on(temporary.write_all(bytes)).map_err(map_fs)?;
            block_on(temporary.set_permissions(permissions)).map_err(map_fs)?;
            block_on(temporary.sync()).map_err(map_fs)?;
            let state = block_on(temporary.state()).map_err(map_fs)?;
            if state.size != bytes.len() as u64
                || state.names != 1
                || state.permissions != permissions
                || ContentHash::of(&block_on(temporary.read_all()).map_err(map_fs)?) != ContentHash::of(bytes)
            {
                return Err(WorkspaceFileError::Conflict);
            }
            self.validate_target(&target)?;
            self.unless_cancelled()?;
            block_on(target.parent.rename_child_to(
                &temporary_name,
                target.parent.as_ref(),
                &target.name,
                matches!(target.expected, Precondition::Matches(_)),
            ))
            .map_err(map_fs)
        })();
        if result.is_err() {
            let _ = block_on(target.parent.remove_child_file(&temporary_name));
        }
        result
    }
}

impl wit_read::HostFile for WorkspaceFiles {
    fn drop(&mut self, file: Resource<wit_read::File>) -> wasmtime::Result<()> {
        let _ = self.drop_file(Resource::new_own(file.rep()));
        Ok(())
    }
}

impl wit_read::Host for WorkspaceFiles {
    fn target(&mut self) -> Option<wit_read::AdmittedTarget> {
        self.admitted_target.clone().map(|target| wit_read::AdmittedTarget {
            path: wit_types::WorkspacePath {
                workspace_id: target.workspace_id,
                relative_path: target.relative_path,
            },
            shown: target.shown,
        })
    }
}

impl<T: Send> wit_read::HostFileWithStore<T> for WorkspaceFileData {
    fn metadata(
        accessor: &Accessor<T, Self>,
        file: Resource<wit_read::File>,
    ) -> impl Future<Output = Result<wit_read::Metadata, wit_types::WorkspaceError>> + Send {
        let prepared = with_files(accessor, |files| files.prepare_read(file.rep()));
        async move {
            let prepared = prepared.map_err(error_to_wit)?;
            let (prepared, metadata) = off_thread(prepared, async |prepared: &PreparedRead| {
                metadata_for_opened_async(prepared.file.as_ref()).await
            })
            .await?;
            if metadata.revision != prepared.revision {
                return Err(error_to_wit(WorkspaceFileError::Conflict));
            }
            with_files(accessor, |files| files.validate_read(&prepared)).map_err(error_to_wit)?;
            Ok(metadata_to_wit(metadata))
        }
    }

    fn read(
        accessor: &Accessor<T, Self>,
        file: Resource<wit_read::File>,
        offset: u64,
        max_bytes: u32,
    ) -> impl Future<Output = Result<Vec<u8>, wit_types::WorkspaceError>> + Send {
        let prepared = with_files(accessor, |files| {
            files
                .prepare_read(file.rep())
                .map(|read| (read, (max_bytes as usize).min(files.limits.read_bytes)))
        });
        async move {
            let (prepared, limit) = prepared.map_err(error_to_wit)?;
            let (prepared, bytes) = off_thread(prepared, async move |prepared: &PreparedRead| {
                let metadata = metadata_for_opened_async(prepared.file.as_ref()).await?;
                if metadata.revision != prepared.revision {
                    return Err(WorkspaceFileError::Conflict);
                }
                let bytes = prepared.file.read_range(offset, limit).await.map_err(map_fs_os)?;
                if bytes.len() > limit {
                    return Err(WorkspaceFileError::LimitExceeded);
                }
                let metadata = metadata_for_opened_async(prepared.file.as_ref()).await?;
                if metadata.revision != prepared.revision {
                    return Err(WorkspaceFileError::Conflict);
                }
                Ok(bytes)
            })
            .await?;
            with_files(accessor, |files| files.validate_read(&prepared)).map_err(error_to_wit)?;
            Ok(bytes)
        }
    }
}

impl<T: Send> wit_read::HostWithStore<T> for WorkspaceFileData {
    fn open(
        accessor: &Accessor<T, Self>,
        path: wit_types::WorkspacePath,
    ) -> impl Future<Output = Result<Resource<wit_read::File>, wit_types::WorkspaceError>> + Send {
        let prepared = with_files(accessor, |files| {
            files.prepare_open(path.workspace_id, path.relative_path)
        });
        async move {
            let prepared = prepared.map_err(error_to_wit)?;
            let (prepared, (file, metadata)) =
                off_thread(prepared, async |prepared: &PreparedOpen| prepared.open().await).await?;
            with_files(accessor, |files| {
                files
                    .finish_open(&prepared, file, metadata.revision)
                    .map(|file| Resource::new_own(file.rep()))
            })
            .map_err(error_to_wit)
        }
    }

    fn stat(
        accessor: &Accessor<T, Self>,
        path: wit_types::WorkspacePath,
    ) -> impl Future<Output = Result<wit_read::Metadata, wit_types::WorkspaceError>> + Send {
        let prepared = with_files(accessor, |files| {
            files.prepare_lookup(&path.workspace_id, &path.relative_path)
        });
        async move {
            let prepared = prepared.map_err(error_to_wit)?;
            let (prepared, metadata) =
                off_thread(prepared, async |prepared: &PreparedLookup| prepared.stat().await).await?;
            let metadata = with_files(accessor, |files| files.finish_lookup(&prepared, metadata));
            metadata.map(metadata_to_wit).map_err(error_to_wit)
        }
    }

    fn directory(
        accessor: &Accessor<T, Self>,
        path: wit_types::WorkspacePath,
        page: wit_types::PageRequest,
    ) -> impl Future<Output = Result<wit_read::DirectoryPage, wit_types::WorkspaceError>> + Send {
        let prepared = with_files(accessor, |files| {
            files.prepare_page(&path.workspace_id, &path.relative_path)
        });
        async move {
            let prepared = prepared.map_err(error_to_wit)?;
            let (prepared, listed) = off_thread(prepared, async move |prepared: &PreparedLookup| {
                prepared.page(page.cursor.as_deref(), page.max_entries).await
            })
            .await?;
            let listed = with_files(accessor, |files| files.finish_lookup(&prepared, listed));
            listed.map(directory_to_wit).map_err(error_to_wit)
        }
    }

    fn entries(
        accessor: &Accessor<T, Self>,
        path: wit_types::WorkspacePath,
        max_entries: u32,
    ) -> impl Future<Output = Result<wit_read::NamedEntries, wit_types::WorkspaceError>> + Send {
        let prepared = with_files(accessor, |files| {
            files.prepare_lookup(&path.workspace_id, &path.relative_path)
        });
        async move {
            let prepared = prepared.map_err(error_to_wit)?;
            let (prepared, named) = off_thread(prepared, async move |prepared: &PreparedLookup| {
                prepared.entries(max_entries).await
            })
            .await?;
            let named = with_files(accessor, |files| files.finish_lookup(&prepared, named));
            named.map(named_entries_to_wit).map_err(error_to_wit)
        }
    }
}

impl wit_mutate::HostStagedChange for WorkspaceFiles {
    fn preview(&mut self, staged: Resource<wit_mutate::StagedChange>) -> wit_mutate::Preview {
        WorkspaceFiles::preview(self, &Resource::new_borrow(staged.rep()))
            .map(preview_to_wit)
            .unwrap_or_else(|_| wit_mutate::Preview {
                affected: Vec::new(),
                diff: String::new(),
                truncated: true,
            })
    }

    fn abort(&mut self, staged: Resource<wit_mutate::StagedChange>) {
        self.abort_staged(&Resource::new_borrow(staged.rep()));
    }

    fn drop(&mut self, staged: Resource<wit_mutate::StagedChange>) -> wasmtime::Result<()> {
        let _ = self.drop_staged(Resource::new_own(staged.rep()));
        Ok(())
    }
}

impl wit_mutate::Host for WorkspaceFiles {}

impl<T: Send> wit_mutate::HostStagedChangeWithStore<T> for WorkspaceFileData {
    fn authorize(
        accessor: &Accessor<T, Self>,
        staged: Resource<wit_mutate::StagedChange>,
    ) -> Ready<Result<wit_mutate::Authorization, wit_types::WorkspaceError>> {
        ready(with_files(accessor, |files| {
            files
                .authorize(&Resource::new_borrow(staged.rep()))
                .map(|allowed| {
                    if allowed {
                        wit_mutate::Authorization::Allowed
                    } else {
                        wit_mutate::Authorization::Denied
                    }
                })
                .map_err(error_to_wit)
        }))
    }

    fn commit(
        accessor: &Accessor<T, Self>,
        staged: Resource<wit_mutate::StagedChange>,
    ) -> impl Future<Output = Result<(), wit_types::WorkspaceError>> + Send {
        // The change is settled here, before the walk, and is spent whether or
        // not this call is still waiting when the walk answers. The walk
        // rechecks the call's token before it changes the tree.
        let begun = with_files(accessor, |files| {
            files.begin_commit(&Resource::new_borrow(staged.rep()))
        });
        async move {
            let applied = begun.map_err(error_to_wit)?.walked().await;
            with_files(accessor, |files| files.finish_commit(applied)).map_err(error_to_wit)
        }
    }
}

impl<T: Send> wit_mutate::HostWithStore<T> for WorkspaceFileData {
    fn stage(
        accessor: &Accessor<T, Self>,
        change: wit_mutate::Change,
    ) -> impl Future<Output = Result<Resource<wit_mutate::StagedChange>, wit_types::WorkspaceError>> + Send {
        let pending = with_files(accessor, |files| {
            change_from_wit(change).and_then(|change| files.begin_stage(change))
        });
        async move {
            let walked = pending.map_err(error_to_wit)?.walked().await;
            with_files(accessor, |files| files.finish_stage(walked))
                .map(|staged| Resource::new_own(staged.rep()))
                .map_err(error_to_wit)
        }
    }
}

/// Every workspace id a change names.
fn change_workspaces(change: &WorkspaceChange) -> impl Iterator<Item = &str> {
    let (first, second) = match change {
        WorkspaceChange::Write { target, .. }
        | WorkspaceChange::Remove(target)
        | WorkspaceChange::CreateDirectory { target, .. } => (target, None),
        WorkspaceChange::Rename { source, destination }
        | WorkspaceChange::Copy {
            source, destination, ..
        } => (source, Some(destination)),
    };
    std::iter::once(first.workspace_id.as_str()).chain(second.map(|target| target.workspace_id.as_str()))
}

fn revision_to_wit(revision: WorkspaceRevision) -> wit_types::WorkspaceRevision {
    wit_types::WorkspaceRevision {
        identity: revision.identity_bytes().to_vec(),
        content: revision.content_bytes().to_vec(),
    }
}

fn metadata_to_wit(metadata: WorkspaceMetadata) -> wit_read::Metadata {
    wit_read::Metadata {
        kind: kind_to_wit(metadata.kind),
        len: metadata.len,
        modified_unix_millis: metadata.modified_unix_millis,
        revision: revision_to_wit(metadata.revision),
    }
}

fn named_entries_to_wit(named: NamedEntries) -> wit_read::NamedEntries {
    wit_read::NamedEntries {
        entries: named
            .entries
            .into_iter()
            .map(|entry| wit_read::NamedEntry {
                name: entry.name,
                kind: kind_to_wit(entry.kind),
            })
            .collect(),
        truncated: named.truncated,
    }
}

fn kind_to_wit(kind: FileKind) -> wit_read::EntryKind {
    match kind {
        FileKind::File => wit_read::EntryKind::File,
        FileKind::Directory => wit_read::EntryKind::Directory,
        FileKind::SymLink => wit_read::EntryKind::Symlink,
        FileKind::Other => wit_read::EntryKind::Other,
    }
}

fn directory_to_wit(page: DirectoryPage) -> wit_read::DirectoryPage {
    wit_read::DirectoryPage {
        entries: page
            .entries
            .into_iter()
            .map(|entry| wit_read::Entry {
                name: entry.name,
                metadata: metadata_to_wit(entry.metadata),
            })
            .collect(),
        next: page.next,
        truncated: page.truncated,
    }
}

fn target_from_wit(target: wit_mutate::Target) -> Result<MutationTarget, WorkspaceFileError> {
    let expected = match target.expected {
        wit_mutate::Precondition::Absent => Precondition::Absent,
        wit_mutate::Precondition::Matches(revision) => {
            Precondition::Matches(WorkspaceRevision::from_opaque(&revision.identity, &revision.content)?)
        }
    };
    Ok(MutationTarget {
        workspace_id: target.path.workspace_id,
        relative_path: named_as_reached(target.path.relative_path),
        expected,
    })
}

/// `relative`, with its `.` and `..` steps resolved, so a change names its
/// target the way its approval did: `pkg/../pkg/note.txt` is previewed and
/// held as `pkg/note.txt`. A path that does not resolve inside the workspace
/// is kept as given, to be refused where it is used.
fn named_as_reached(relative: String) -> String {
    relative_components(&relative).map_or(relative, |components| components.join("/"))
}

fn change_from_wit(change: wit_mutate::Change) -> Result<WorkspaceChange, WorkspaceFileError> {
    Ok(match change {
        wit_mutate::Change::Write(change) => WorkspaceChange::Write {
            target: target_from_wit(change.target)?,
            bytes: change.bytes,
        },
        wit_mutate::Change::Remove(target) => WorkspaceChange::Remove(target_from_wit(target)?),
        wit_mutate::Change::Rename(change) => WorkspaceChange::Rename {
            source: target_from_wit(change.source)?,
            destination: target_from_wit(change.destination)?,
        },
        wit_mutate::Change::Copy(change) => WorkspaceChange::Copy {
            source: target_from_wit(change.source)?,
            destination: target_from_wit(change.destination)?,
            permissions: match change.permissions {
                wit_mutate::PermissionPolicy::PreserveSource => CopyPermissions::PreserveSource,
                wit_mutate::PermissionPolicy::HostDefaults => CopyPermissions::HostDefaults,
            },
        },
        wit_mutate::Change::CreateDirectory(change) => WorkspaceChange::CreateDirectory {
            target: target_from_wit(change.target)?,
            parents: matches!(change.creation, wit_mutate::DirectoryCreation::Parents),
        },
    })
}

fn preview_to_wit(preview: MutationPreview) -> wit_mutate::Preview {
    wit_mutate::Preview {
        affected: preview
            .affected
            .into_iter()
            .map(|(workspace_id, relative_path)| wit_types::WorkspacePath {
                workspace_id,
                relative_path,
            })
            .collect(),
        diff: preview.diff,
        truncated: preview.truncated,
    }
}

/// Maps a host error to the `workspace-read`/`workspace-mutate` contract.
///
/// `PermissionDenied` is the host policy answer: the workspace id is not
/// admitted, or the root or held file was replaced under the call. The
/// operating system refusing a file the host did admit arrives as
/// [`WorkspaceFileError::OsPermissionDenied`] and is mapped to `Failed`, so a
/// guest can tell a refusal of authority from a refused syscall.
pub(crate) fn error_to_wit(error: WorkspaceFileError) -> wit_types::WorkspaceError {
    match error {
        WorkspaceFileError::PermissionDenied | WorkspaceFileError::Denied => {
            wit_types::WorkspaceError::PermissionDenied
        }
        WorkspaceFileError::OsPermissionDenied => wit_types::WorkspaceError::Failed,
        WorkspaceFileError::NotFound => wit_types::WorkspaceError::NotFound,
        WorkspaceFileError::WrongKind => wit_types::WorkspaceError::WrongKind,
        WorkspaceFileError::EscapedRoot => wit_types::WorkspaceError::EscapedRoot,
        WorkspaceFileError::Conflict
        | WorkspaceFileError::ChangedSinceApproval
        | WorkspaceFileError::InvalidResource => wit_types::WorkspaceError::Conflict,
        WorkspaceFileError::LimitExceeded => wit_types::WorkspaceError::LimitExceeded,
        WorkspaceFileError::AlreadyExists => wit_types::WorkspaceError::AlreadyExists,
        WorkspaceFileError::NotEmpty => wit_types::WorkspaceError::NotEmpty,
        WorkspaceFileError::Cancelled => wit_types::WorkspaceError::Cancelled,
        WorkspaceFileError::Failed => wit_types::WorkspaceError::Failed,
    }
}

/// `path` as the admitted workspace at `root` names it.
///
/// A model names a workspace file either relative to the workspace or by its
/// absolute path; both name the same file when the absolute path lies inside
/// the root. Anything else is returned unchanged, and an absolute path outside
/// the root is then refused as escaping it, as before.
pub(crate) fn relative_to_root(path: &str, root: &Path) -> String {
    let candidate = Path::new(path);
    if !candidate.is_absolute() {
        return path.to_owned();
    }
    // The root is usually admitted canonical already, so it is resolved only
    // when the path does not sit under it as named.
    let inside = |root: &Path| {
        candidate
            .strip_prefix(root)
            .ok()
            .and_then(Path::to_str)
            .map(str::to_owned)
    };
    inside(root)
        .or_else(|| inside(&fs::canonicalize(root).ok()?))
        .unwrap_or_else(|| path.to_owned())
}

/// The components of `path` below `root`, read as a model writes it: relative
/// to the root, or absolute and inside it. With no root, `path` must be
/// relative.
///
/// # Errors
///
/// Refuses a path that leaves the root, as [`relative_components`] does.
pub(crate) fn rooted_components(root: Option<&Path>, path: &str) -> Result<Vec<String>, WorkspaceFileError> {
    match root {
        Some(root) => relative_components(&relative_to_root(path, root)),
        None => relative_components(path),
    }
}

/// Splits a workspace-relative path into its components, resolving `.` and
/// `..` steps by name.
///
/// A `..` takes back the name before it, so `pkg/../pkg/note.txt` names
/// `pkg/note.txt`, as it does for a model writing it. The result is always
/// inside the workspace: a `..` with no name left to take back would leave
/// it, and is refused. Resolving by name is safe because the names that remain
/// are walked one directory handle at a time with links refused, so a `..`
/// never steps through a link it skipped.
///
/// # Errors
///
/// Refuses an absolute path and any `..` that would climb above the root.
pub fn relative_components(relative: &str) -> Result<Vec<String>, WorkspaceFileError> {
    let path = Path::new(relative);
    if path.is_absolute() {
        return Err(WorkspaceFileError::EscapedRoot);
    }
    let mut normalized = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(segment) => {
                normalized.push(segment.to_str().ok_or(WorkspaceFileError::Failed)?.to_owned())
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized.pop().is_none() {
                    return Err(WorkspaceFileError::EscapedRoot);
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(WorkspaceFileError::EscapedRoot);
            }
        }
    }
    Ok(normalized)
}

/// Metadata for `name` below `parent`, proven against the identity the
/// parent names it by.
async fn metadata_for_child_async(
    parent: &dyn Directory,
    name: &str,
    snapshot_limit: DirectoryEntryLimit,
) -> Result<WorkspaceMetadata, WorkspaceFileError> {
    let state = parent.child_state(name).await.map_err(map_fs)?;
    match state.identity.kind {
        FileKind::File => {
            let file = parent
                .open_read_only_regular(Path::new(name), FinalSymlinkPolicy::NoFollow)
                .await
                .map_err(map_fs)?;
            let metadata = metadata_for_opened_async(file.as_ref()).await?;
            (metadata.revision.identity == state.identity)
                .then_some(metadata)
                .ok_or(WorkspaceFileError::Conflict)
        }
        FileKind::Directory => match parent.open_child(name).await.map_err(map_fs)? {
            Child::Directory(directory) => {
                let metadata = complete_directory_snapshot_async(directory.as_ref(), snapshot_limit)
                    .await?
                    .metadata;
                (metadata.revision.identity == state.identity)
                    .then_some(metadata)
                    .ok_or(WorkspaceFileError::Conflict)
            }
            Child::SymLink => Err(WorkspaceFileError::Conflict),
        },
        kind => Ok(WorkspaceMetadata {
            kind,
            len: state.size,
            modified_unix_millis: None,
            revision: WorkspaceRevision {
                identity: state.identity,
                content: ContentHash::of(&[]),
            },
        }),
    }
}

/// Every child of `directory` and the revision they make, or a refusal when
/// it holds more than `limit`.
async fn complete_directory_snapshot_async(
    directory: &dyn Directory,
    limit: DirectoryEntryLimit,
) -> Result<CompleteDirectorySnapshot, WorkspaceFileError> {
    let identity = directory.identity().await.map_err(map_fs)?;
    let batch = directory.children_bounded(limit).await.map_err(map_fs)?;
    if batch.coverage() != DirectoryCoverage::Complete
        || batch.raw_entries() > limit.get()
        || batch.entries().len() > batch.raw_entries()
    {
        return Err(WorkspaceFileError::LimitExceeded);
    }
    let mut entries = batch.into_entries();
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    let mut hasher = ContentHasher::new();
    for entry in &entries {
        hasher.update(entry.name.as_bytes());
        hasher.update(&[0, kind_byte(entry.kind)]);
    }
    Ok(CompleteDirectorySnapshot {
        entries,
        metadata: WorkspaceMetadata {
            kind: FileKind::Directory,
            len: 0,
            modified_unix_millis: None,
            revision: WorkspaceRevision {
                identity,
                content: hasher.finish(),
            },
        },
    })
}

/// Runs `walk` over `prepared` on the runtime's blocking pool and hands both
/// back.
///
/// The read imports run on the one tool-roles thread, and a host directory
/// tree such as the native one makes its syscalls inline inside its async
/// fns. Walked here, a slow syscall holds a pool thread, not the thread every
/// other call in the read group shares. Host search moves its walk the same
/// way. Outside a runtime there is no other call to hold up, so the walk runs
/// where it is.
async fn off_thread<P, R>(
    prepared: P,
    walk: impl AsyncFnOnce(&P) -> Result<R, WorkspaceFileError> + Send + 'static,
) -> Result<(P, R), wit_types::WorkspaceError>
where
    P: Send + 'static,
    R: Send + 'static,
{
    // Dropping this future, as cancelling the guest call does, drops `abandon`;
    // the walk then stops at its next pending point and `prepared` goes with it.
    let (abandon, abandoned) = futures_channel::oneshot::channel::<()>();
    let run = move || {
        let answer = block_on(async {
            match futures_util::future::select(std::pin::pin!(walk(&prepared)), abandoned).await {
                futures_util::future::Either::Left((answer, _)) => answer,
                futures_util::future::Either::Right(_) => Err(WorkspaceFileError::Cancelled),
            }
        });
        answer.map(|answer| (prepared, answer))
    };
    let walked = match tokio::runtime::Handle::try_current() {
        Ok(runtime) => runtime
            .spawn_blocking(run)
            .await
            .unwrap_or(Err(WorkspaceFileError::Failed)),
        Err(_) => run(),
    };
    drop(abandon);
    walked.map_err(error_to_wit)
}

/// Runs `run` on the runtime's blocking pool and answers what it returns, or
/// `None` if the pool dropped it.
///
/// A host directory tree may block the thread that polls it (see
/// [`Directory`]), and the tool-roles worker serves every call in flight on
/// one thread. Admitting a call's workspace and staging or committing a
/// change walk the tree here, so a slow syscall holds a pool thread rather
/// than every other call. `run` is not abandoned when its caller stops
/// waiting: it finishes on the pool and its answer is dropped. Outside a
/// runtime there is no other call to hold up, so it runs where it is.
pub(crate) async fn on_blocking_pool<R: Send + 'static>(run: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        return runtime.spawn_blocking(run).await.ok();
    }
    Some(run())
}

/// Opens each of `names` in turn below `root`, refusing a link on the way.
async fn walk_directories(root: &dyn Directory, names: &[String]) -> Result<Box<dyn Directory>, WorkspaceFileError> {
    let mut directory = root.duplicate().await.map_err(map_fs)?;
    for name in names {
        directory = match directory.open_child(name).await.map_err(map_fs)? {
            Child::Directory(directory) => directory,
            Child::SymLink => return Err(WorkspaceFileError::EscapedRoot),
        };
    }
    Ok(directory)
}

fn metadata_for_opened(file: &dyn OpenedRegularFile) -> Result<WorkspaceMetadata, WorkspaceFileError> {
    block_on(metadata_for_opened_async(file))
}

async fn metadata_for_opened_async(file: &dyn OpenedRegularFile) -> Result<WorkspaceMetadata, WorkspaceFileError> {
    let state = file.state().await.map_err(map_fs)?;
    if state.identity.kind != FileKind::File {
        return Err(WorkspaceFileError::WrongKind);
    }
    let metadata = file.metadata().await.map_err(map_fs)?;
    if !metadata.is_file || metadata.len != state.size {
        return Err(WorkspaceFileError::Conflict);
    }
    let modified_unix_millis = metadata.modified.and_then(|time| {
        time.duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|value| u64::try_from(value.as_millis()).ok())
    });
    Ok(WorkspaceMetadata {
        kind: FileKind::File,
        len: state.size,
        modified_unix_millis,
        revision: WorkspaceRevision {
            identity: state.identity,
            content: opened_file_hash_async(file, state.size).await?,
        },
    })
}

async fn opened_file_hash_async(file: &dyn OpenedRegularFile, size: u64) -> Result<ContentHash, WorkspaceFileError> {
    let mut hasher = ContentHasher::new();
    let mut offset = 0_u64;
    while offset < size {
        let remaining = usize::try_from(size - offset).unwrap_or(usize::MAX);
        let bytes = file
            .read_range(offset, remaining.min(64 * 1024))
            .await
            .map_err(map_fs)?;
        if bytes.len() > remaining.min(64 * 1024) {
            return Err(WorkspaceFileError::LimitExceeded);
        }
        if bytes.is_empty() {
            break;
        }
        offset = offset.saturating_add(bytes.len() as u64);
        hasher.update(&bytes);
    }
    if offset != size {
        return Err(WorkspaceFileError::Conflict);
    }
    Ok(hasher.finish())
}

fn read_bounded(file: &dyn OpenedRegularFile, limit: usize) -> Result<Vec<u8>, WorkspaceFileError> {
    let state = block_on(file.state()).map_err(map_fs)?;
    let size = usize::try_from(state.size).map_err(|_| WorkspaceFileError::LimitExceeded)?;
    if size > limit {
        return Err(WorkspaceFileError::LimitExceeded);
    }
    let bytes = block_on(file.read_range(0, size)).map_err(map_fs)?;
    (bytes.len() == size)
        .then_some(bytes)
        .ok_or(WorkspaceFileError::Conflict)
}

const fn kind_byte(kind: FileKind) -> u8 {
    match kind {
        FileKind::File => 0,
        FileKind::Directory => 1,
        FileKind::SymLink => 2,
        FileKind::Other => 3,
    }
}

/// [`map_fs`] for an operating system answer on a file the host already
/// admitted: the OS refusing it is reported apart from host policy, which is
/// what [`WorkspaceFileError::PermissionDenied`] states.
pub(crate) fn map_fs_os(error: trogonai_harness_host::FsError) -> WorkspaceFileError {
    match error {
        trogonai_harness_host::FsError::PermissionDenied(_) => WorkspaceFileError::OsPermissionDenied,
        other => map_fs(other),
    }
}

pub(crate) fn map_fs(error: trogonai_harness_host::FsError) -> WorkspaceFileError {
    match error {
        trogonai_harness_host::FsError::NotFound(_) => WorkspaceFileError::NotFound,
        trogonai_harness_host::FsError::PermissionDenied(_) => WorkspaceFileError::PermissionDenied,
        trogonai_harness_host::FsError::WrongKind(_) | trogonai_harness_host::FsError::NotUtf8(_) => {
            WorkspaceFileError::WrongKind
        }
        trogonai_harness_host::FsError::AlreadyExists(_) => WorkspaceFileError::AlreadyExists,
        trogonai_harness_host::FsError::NotEmpty(_) => WorkspaceFileError::NotEmpty,
        // Out of descriptors is a host ceiling, not a broken file (#2561).
        trogonai_harness_host::FsError::OutOfDescriptors(_) => WorkspaceFileError::LimitExceeded,
        trogonai_harness_host::FsError::Unsupported | trogonai_harness_host::FsError::Other { .. } => {
            WorkspaceFileError::Failed
        }
    }
}

fn encode_cursor(workspace: &str, path: &str, revision: &WorkspaceRevision, offset: usize) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        workspace.len(),
        workspace,
        path.len(),
        path,
        cursor_revision(revision, offset)
    )
}

fn cursor_revision(revision: &WorkspaceRevision, offset: usize) -> String {
    format!("{}{offset}", revision_tag(revision))
}

/// The revision a cursor is bound to, ending in the separator before the offset.
///
/// It carries the whole encoded identity, birth time included, so a cursor
/// minted for one directory is refused by a later directory that the
/// filesystem gave the same inode number.
fn revision_tag(revision: &WorkspaceRevision) -> String {
    format!(
        "{}:{}:",
        trogonai_harness_types::hex::encode(&revision.identity_bytes()),
        revision.content
    )
}

fn decode_cursor(
    cursor: Option<&str>,
    workspace: &str,
    path: &str,
    revision: &WorkspaceRevision,
) -> Result<usize, WorkspaceFileError> {
    let Some(cursor) = cursor else {
        return Ok(0);
    };
    let prefix = format!("{}:{}:{}:{}:", workspace.len(), workspace, path.len(), path);
    let tail = cursor.strip_prefix(&prefix).ok_or(WorkspaceFileError::Conflict)?;
    tail.strip_prefix(&revision_tag(revision))
        .ok_or(WorkspaceFileError::Conflict)?
        .parse()
        .map_err(|_| WorkspaceFileError::Conflict)
}

fn preview_for(change: &WorkspaceChange, limit: usize) -> MutationPreview {
    let affected = match change {
        WorkspaceChange::Write { target, .. }
        | WorkspaceChange::Remove(target)
        | WorkspaceChange::CreateDirectory { target, .. } => {
            vec![(target.workspace_id.clone(), target.relative_path.clone())]
        }
        WorkspaceChange::Rename { source, destination }
        | WorkspaceChange::Copy {
            source, destination, ..
        } => vec![
            (source.workspace_id.clone(), source.relative_path.clone()),
            (destination.workspace_id.clone(), destination.relative_path.clone()),
        ],
    };
    let (kind, mut diff) = match change {
        WorkspaceChange::Write { target, bytes } => {
            let (kind, verb) = match &target.expected {
                Precondition::Absent => (MutationKind::Create, "create"),
                Precondition::Matches(_) => (MutationKind::Replace, "replace"),
            };
            (
                kind,
                format!(
                    "{verb} file with {} bytes, content {}",
                    bytes.len(),
                    ContentHash::of(bytes)
                ),
            )
        }
        WorkspaceChange::Remove(_) => (MutationKind::Remove, "remove entry".to_owned()),
        WorkspaceChange::Rename { .. } => (MutationKind::Rename, "rename entry".to_owned()),
        WorkspaceChange::Copy { permissions, .. } => (MutationKind::Copy, format!("copy file with {permissions:?}")),
        WorkspaceChange::CreateDirectory { parents, .. } => (
            MutationKind::CreateDirectory,
            format!("create directory; parents={parents}"),
        ),
    };
    let truncated = diff.len() > limit;
    if truncated {
        diff.truncate(limit);
    }
    MutationPreview {
        kind,
        affected,
        diff,
        truncated,
    }
}

fn map_io(error: std::io::Error) -> WorkspaceFileError {
    match error.kind() {
        std::io::ErrorKind::NotFound => WorkspaceFileError::NotFound,
        std::io::ErrorKind::PermissionDenied => WorkspaceFileError::PermissionDenied,
        std::io::ErrorKind::AlreadyExists => WorkspaceFileError::AlreadyExists,
        std::io::ErrorKind::DirectoryNotEmpty => WorkspaceFileError::NotEmpty,
        std::io::ErrorKind::IsADirectory | std::io::ErrorKind::NotADirectory => WorkspaceFileError::WrongKind,
        _ => WorkspaceFileError::Failed,
    }
}

#[cfg(test)]
mod path_tests;
