//! What a file mutation would touch, proved before anything is written.
//!
//! The split into two steps is the whole point. Preparation is policy-neutral
//! and does the I/O: it resolves the path through open directory handles and
//! records which directory each component turned out to be. Evaluation reads the
//! user's rules against the paths that walk produced and touches nothing. A
//! decision made about a path and a write aimed at a path are two different
//! things unless something carries the identities between them, and that
//! something is the proof.

use std::path::Path;
use std::sync::Arc;

use trogonai_harness_contracts::mutation::{
    FileTargetDisposition, MAX_FILE_TARGET_PROOF_BYTES, MutationInput, MutationOperation, PermissionTargetKind,
    PolicyEvaluatedFileTargets, ResolutionFailure, ResolvedFileMutationTargets, ResolvedPermissionTarget,
    TraversalAnchor, TraversalDirectory, TraversalScope, TraversalState, proof_charge,
};
use trogonai_harness_contracts::{DenyingRule, RuleDecision};
use trogonai_harness_host::{Child, Directory, DirectoryTree, FsError};
use trogonai_harness_types::{FileIdentity, ToolName};
use trogonai_harness_workspace::{
    BoundedResolveError, BoundedResolver, BoundedTarget, ResolveError, ResolveMode, WorkspaceRoot,
};

use crate::grant::SessionGrants;
use crate::rule::{PermissionRule, PermissionRuleSet};

/// Resolves a mutation call into a proof of what it would touch.
///
/// Holds the directory tree rather than a filesystem, because every step of the
/// walk has to happen through a handle already opened: a path looked up again
/// between the check and the write is a path that can have changed underneath.
pub struct FileTargetPreparer {
    tree: Arc<dyn DirectoryTree>,
    prepared: Option<Arc<dyn PreparedMutationTargets>>,
    resolver: BoundedResolver,
}

/// Read-only target projection retained by a host-owned mutation resource.
///
/// Hosts still require their retained one-call resource to publish the change.
pub trait PreparedMutationTargets: Send + Sync {
    /// Returns the proof captured for exactly this workspace and decoded input.
    fn resolve(
        &self,
        root: &WorkspaceRoot,
        input: &MutationInput,
    ) -> Result<ResolvedFileMutationTargets, ResolutionFailure>;
}

impl FileTargetPreparer {
    /// Builds a preparer with no home directory, so `~` cannot be expanded.
    #[must_use]
    pub fn new(tree: Arc<dyn DirectoryTree>) -> Self {
        Self {
            resolver: BoundedResolver::new(Arc::clone(&tree)),
            tree,
            prepared: None,
        }
    }

    /// Uses retained host projections without exposing a guest directory tree.
    #[must_use]
    pub fn with_prepared_targets(mut self, source: Arc<dyn PreparedMutationTargets>) -> Self {
        self.prepared = Some(source);
        self
    }

    /// Supplies the directory `~` expands to.
    #[must_use]
    pub fn with_home(mut self, home: impl Into<std::path::PathBuf>) -> Self {
        self.resolver = self.resolver.with_home(home);
        self
    }

    /// Resolves a call and records what reaching its target would touch.
    ///
    /// # Errors
    ///
    /// Returns [`ResolutionFailure`] naming what stopped the walk. Every arm is
    /// something the model can act on, which is why they stay distinct rather
    /// than collapsing into one refusal.
    pub async fn prepare(
        &self,
        root: &WorkspaceRoot,
        input: &MutationInput,
    ) -> Result<ResolvedFileMutationTargets, ResolutionFailure> {
        if let Some(source) = &self.prepared {
            return source.resolve(root, input);
        }
        let mode = match input.operation() {
            MutationOperation::Write => ResolveMode::Create,
            MutationOperation::Edit => ResolveMode::Existing,
        };
        let target = self
            .resolver
            .resolve(root, input.path(), mode)
            .await
            .map_err(resolution_failure)?;

        let component_count = target.relative_components().len();
        if component_count == 0 {
            return Err(ResolutionFailure::InvalidPath);
        }

        // Charged before the walk, not after, so an oversized proof is refused
        // for being oversized rather than for whatever the walk would have hit
        // first.
        let charge = proof_charge(
            target.canonical_path().len(),
            component_count,
            component_count - 1,
            component_count.max(2),
        )
        .ok_or(ResolutionFailure::ProofTooLarge)?;
        if charge > MAX_FILE_TARGET_PROOF_BYTES {
            return Err(ResolutionFailure::ProofTooLarge);
        }

        let walk = self.walk(&target, mode).await?;
        let (traversal, items) = assemble(&target, &walk);
        let anchor = TraversalAnchor {
            scope: if target.anchor_is_external() {
                TraversalScope::External
            } else {
                TraversalScope::Workspace
            },
            path_end: target.anchor_path_end(),
            identity: walk.anchor_identity,
            relative_components: target.relative_components().to_vec(),
        };
        ResolvedFileMutationTargets::new(target.into_canonical_path(), anchor, traversal, items)
            .map_err(ResolutionFailure::from)
    }

    /// Resolves a call and settles it against the user's rules in one step.
    ///
    /// # Errors
    ///
    /// Returns [`ResolutionFailure`] when the path cannot be resolved at all.
    /// A path the rules refuse is not an error: it comes back as
    /// [`FileTargetPolicy::Denied`], which names which target was refused.
    pub async fn evaluate(
        &self,
        root: &WorkspaceRoot,
        input: &MutationInput,
        rules: &PermissionRuleSet,
        session_grants: &SessionGrants,
        local_grants: &SessionGrants,
    ) -> Result<FileTargetPolicy, ResolutionFailure> {
        let prepared = self.prepare(root, input).await?;
        Ok(evaluate_prepared(
            root,
            input.operation(),
            prepared,
            rules,
            session_grants,
            local_grants,
        ))
    }

    /// Whether a proof still describes where this call resolves to.
    ///
    /// A proof reaches preparation from wherever the caller kept it, and nothing about a proof
    /// says which call it was built for. Resolving the call again and comparing the answer is
    /// what stops a proof for one path from authorizing a write to another.
    ///
    /// Only the canonical path and the component tiling are compared. The
    /// identities are not: they are what the walk before the write is for, and a
    /// directory replaced since the proof was built is that walk's refusal to
    /// give rather than this one's.
    ///
    /// # Errors
    ///
    /// Returns [`ResolutionFailure::FilesystemUnavailable`] when the host could
    /// not answer at all. Every other way of failing to resolve is an answer:
    /// the call does not lead where the proof says, so it does not match.
    pub async fn proof_matches(
        &self,
        root: &WorkspaceRoot,
        input: &MutationInput,
        targets: &PolicyEvaluatedFileTargets,
    ) -> Result<bool, ResolutionFailure> {
        if let Some(source) = &self.prepared {
            return match source.resolve(root, input) {
                Ok(current) => Ok(current.canonical_target_path() == targets.canonical_target_path()
                    && current.anchor().path_end == targets.anchor().path_end
                    && current.anchor().relative_components == targets.anchor().relative_components),
                Err(ResolutionFailure::FilesystemUnavailable) => Err(ResolutionFailure::FilesystemUnavailable),
                Err(_) => Ok(false),
            };
        }
        let mode = match input.operation() {
            MutationOperation::Write => ResolveMode::Create,
            MutationOperation::Edit => ResolveMode::Existing,
        };
        let target = match self.resolver.resolve(root, input.path(), mode).await {
            Ok(target) => target,
            Err(error) => {
                return match resolution_failure(error) {
                    ResolutionFailure::FilesystemUnavailable => Err(ResolutionFailure::FilesystemUnavailable),
                    _ => Ok(false),
                };
            }
        };
        Ok(target.canonical_path() == targets.canonical_target_path()
            && target.anchor_path_end() == targets.anchor().path_end
            && target.relative_components() == targets.anchor().relative_components)
    }

    async fn walk(&self, target: &BoundedTarget, mode: ResolveMode) -> Result<Walk, ResolutionFailure> {
        let mut dir = self.open_anchor(target.anchor_path()).await?;
        let anchor_identity = dir.identity().await.map_err(fs_failure)?;
        if !anchor_identity.is_directory() {
            return Err(ResolutionFailure::NotDirectory);
        }

        let components = target.relative_components();
        let (last, leading) = components
            .split_last()
            .expect("a resolved target has at least one component");
        let mut directories = Vec::with_capacity(leading.len());
        let mut missing_parent_seen = false;

        for span in leading {
            if missing_parent_seen {
                directories.push(WalkedDirectory::Missing);
                continue;
            }
            match dir.open_child(target.component(*span)).await {
                Ok(Child::Directory(next)) => {
                    let identity = next.identity().await.map_err(fs_failure)?;
                    if !identity.is_directory() {
                        return Err(ResolutionFailure::NotDirectory);
                    }
                    directories.push(WalkedDirectory::Existing(identity));
                    dir = next;
                }
                Ok(Child::SymLink) => return Err(ResolutionFailure::NotDirectory),
                Err(FsError::NotFound(_)) if mode == ResolveMode::Create => {
                    missing_parent_seen = true;
                    directories.push(WalkedDirectory::Missing);
                }
                Err(FsError::NotFound(_)) => return Err(ResolutionFailure::NotFound),
                Err(other) => return Err(fs_failure(other)),
            }
        }

        let target_identity = if missing_parent_seen {
            None
        } else {
            match dir.child_identity(target.component(*last)).await {
                Ok(identity) => Some(identity),
                Err(FsError::NotFound(_)) if mode == ResolveMode::Create => None,
                Err(FsError::NotFound(_)) => return Err(ResolutionFailure::NotFound),
                Err(other) => return Err(fs_failure(other)),
            }
        };

        Ok(Walk {
            anchor_identity,
            target_identity,
            directories,
        })
    }

    /// Re-opens the anchor one component at a time.
    ///
    /// Descending by handle refuses a component that has become a link since the resolver
    /// walked it, and reports that as the path having changed, which is what it is.
    async fn open_anchor(&self, path: &str) -> Result<Box<dyn Directory>, ResolutionFailure> {
        let mut dir = self.tree.root().await.map_err(fs_failure)?;
        for name in path.split('/').filter(|name| !name.is_empty()) {
            dir = match dir.open_child(name).await.map_err(fs_failure)? {
                Child::Directory(next) => next,
                Child::SymLink => return Err(ResolutionFailure::StateChanged),
            };
        }
        Ok(dir)
    }
}

/// What the rules made of a prepared proof.
///
/// Here it is the variant, so acting on the targets means having matched on whether the user
/// still has to be asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileTargetPolicy {
    /// A rule refuses this target. The index is the first refused one.
    Denied {
        /// Which permission target the rule refused.
        target_index: usize,
        /// The rule that refused it.
        rule: Option<DenyingRule>,
    },
    /// Every target is already settled.
    Allowed(PolicyEvaluatedFileTargets),
    /// Nothing is refused, but at least one target still needs an answer.
    ApprovalRequired(PolicyEvaluatedFileTargets),
}

impl FileTargetPolicy {
    /// The proof, unless a rule refused one of its targets.
    #[must_use]
    pub const fn targets(&self) -> Option<&PolicyEvaluatedFileTargets> {
        match self {
            Self::Denied { .. } => None,
            Self::Allowed(targets) | Self::ApprovalRequired(targets) => Some(targets),
        }
    }

    /// Whether the user still has to be asked.
    #[must_use]
    pub const fn prompt_required(&self) -> bool {
        matches!(self, Self::ApprovalRequired(_))
    }
}

/// Settles a prepared proof against the user's rules.
///
/// Reads no filesystem: everything it judges is already in the proof, which is
/// what makes the answer describe the same directories the write will use.
#[must_use]
pub fn evaluate_prepared(
    root: &WorkspaceRoot,
    operation: MutationOperation,
    prepared: ResolvedFileMutationTargets,
    rules: &PermissionRuleSet,
    session_grants: &SessionGrants,
    local_grants: &SessionGrants,
) -> FileTargetPolicy {
    let tool = tool_name(operation);
    let mut answers = Vec::with_capacity(prepared.items().len());
    let mut first_denied = None;

    for (index, item) in prepared.items().iter().enumerate() {
        let path = prepared.permission_path(item);
        let matched = path_rule(rules, root, &tool, path);
        let rule = matched.map_or(RuleDecision::None, PermissionRule::decision);
        let granted = session_grants.allows(&tool, path) || local_grants.allows(&tool, path);
        if rule == RuleDecision::Deny && first_denied.is_none() {
            first_denied = Some((index, matched.map(PermissionRule::denying)));
        }
        answers.push((rule, granted));
    }

    if let Some((target_index, rule)) = first_denied {
        return FileTargetPolicy::Denied { target_index, rule };
    }

    let prompt_required = answers
        .iter()
        .any(|(rule, granted)| !granted && matches!(rule, RuleDecision::Ask | RuleDecision::None));
    let targets = prepared.with_policy(|index, _| answers[index]);
    if prompt_required {
        FileTargetPolicy::ApprovalRequired(targets)
    } else {
        FileTargetPolicy::Allowed(targets)
    }
}

/// Admits a prepared proof without consulting any rule.
///
/// This is what yolo mode uses. It reads no rules on purpose, so a mode that
/// asks nothing cannot be made to ask something by a rule set it was told to
/// ignore.
#[must_use]
pub fn authorize_prepared(prepared: ResolvedFileMutationTargets) -> PolicyEvaluatedFileTargets {
    prepared.with_policy(|_, _| (RuleDecision::Allow, false))
}

/// One directory between the anchor and the target, as the walk found it.
enum WalkedDirectory {
    Existing(FileIdentity),
    Missing,
}

/// What the walk learned about the path.
struct Walk {
    anchor_identity: FileIdentity,
    target_identity: Option<FileIdentity>,
    directories: Vec<WalkedDirectory>,
}

/// Turns the walk into the traversal and the permission targets it authorizes.
///
/// The entry comes first and its parent second, then every directory that would
/// have to be created, deepest first. That order is what the prompt reads, and
/// it is also what lets the parent share index 1 with the deepest creation when
/// they are the same directory.
fn assemble(target: &BoundedTarget, walk: &Walk) -> (Vec<TraversalDirectory>, Vec<ResolvedPermissionTarget>) {
    let components = target.relative_components();
    let mut items = vec![ResolvedPermissionTarget {
        kind: PermissionTargetKind::Target,
        disposition: FileTargetDisposition::TargetEntry,
        path_end: target.canonical_path().len(),
        expected_identity: walk.target_identity,
    }];

    // Index 1 is the default because the deepest directory that has to be
    // created is the target's own parent, which is always target 1. Every
    // shallower one is renumbered below.
    let mut states: Vec<TraversalState> = walk
        .directories
        .iter()
        .map(|entry| match entry {
            WalkedDirectory::Existing(identity) => TraversalState::Existing(*identity),
            WalkedDirectory::Missing => TraversalState::Create {
                permission_target_index: 1,
            },
        })
        .collect();

    match walk.directories.split_last() {
        None => items.push(ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end: target.anchor_path_end(),
            expected_identity: Some(walk.anchor_identity),
        }),
        Some((last, leading)) => {
            let last_index = leading.len();
            items.push(parent_target(last, components[last_index].end));
            for index in (0..last_index).rev() {
                if matches!(walk.directories[index], WalkedDirectory::Missing) {
                    states[index] = TraversalState::Create {
                        permission_target_index: items.len(),
                    };
                    items.push(ResolvedPermissionTarget {
                        kind: PermissionTargetKind::Parent,
                        disposition: FileTargetDisposition::CreateParent,
                        path_end: components[index].end,
                        expected_identity: None,
                    });
                }
            }
        }
    }

    let traversal = states
        .into_iter()
        .enumerate()
        .map(|(index, state)| TraversalDirectory {
            component_index: index,
            path_end: components[index].end,
            state,
        })
        .collect();
    (traversal, items)
}

fn parent_target(directory: &WalkedDirectory, path_end: usize) -> ResolvedPermissionTarget {
    match directory {
        WalkedDirectory::Existing(identity) => ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end,
            expected_identity: Some(*identity),
        },
        WalkedDirectory::Missing => ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::CreateParent,
            path_end,
            expected_identity: None,
        },
    }
}

/// What the rules say about one target path.
///
/// A path inside the workspace is matched as a workspace-relative pattern and
/// one outside it as an absolute path, because that is how the two are written
/// in a rule file. The workspace root itself matches as `.`, which is the only
/// spelling a relative pattern has for it.
/// What the stored rules say about one tool touching one path.
#[must_use]
pub fn path_rule_decision(
    rules: &PermissionRuleSet,
    root: &WorkspaceRoot,
    tool: &ToolName,
    target_path: &str,
) -> RuleDecision {
    path_rule(rules, root, tool, target_path).map_or(RuleDecision::None, PermissionRule::decision)
}

/// The stored rule that decides `tool` writing `target_path`, so a refusal can name it.
fn path_rule<'rules>(
    rules: &'rules PermissionRuleSet,
    root: &WorkspaceRoot,
    tool: &ToolName,
    target_path: &str,
) -> Option<&'rules PermissionRule> {
    let relative = root.relativize(Path::new(target_path));
    let pattern = match relative.to_str() {
        Some("") => ".",
        Some(pattern) => pattern,
        None => target_path,
    };
    rules.rule_for_tool(tool, pattern)
}

fn tool_name(operation: MutationOperation) -> ToolName {
    let raw = match operation {
        MutationOperation::Write => "write_file",
        MutationOperation::Edit => "edit_file",
    };
    ToolName::new(raw).expect("a static tool name")
}

/// The refusal a host error becomes.
fn fs_failure(error: FsError) -> ResolutionFailure {
    match error {
        FsError::NotFound(_) => ResolutionFailure::NotFound,
        FsError::PermissionDenied(_) => ResolutionFailure::AccessDenied,
        FsError::WrongKind(_) => ResolutionFailure::NotDirectory,
        FsError::NotUtf8(_)
        | FsError::AlreadyExists(_)
        | FsError::NotEmpty(_)
        | FsError::OutOfDescriptors(_)
        | FsError::Other { .. }
        | FsError::Unsupported => ResolutionFailure::FilesystemUnavailable,
    }
}

fn resolution_failure(error: BoundedResolveError) -> ResolutionFailure {
    match error {
        BoundedResolveError::TooManyPathComponents(_) => ResolutionFailure::TooManyComponents,
        BoundedResolveError::SymLinkLoop => ResolutionFailure::SymlinkLoop,
        BoundedResolveError::Path(ResolveError::Empty | ResolveError::InvalidPath { .. }) => {
            ResolutionFailure::InvalidPath
        }
        BoundedResolveError::Path(ResolveError::HomeNotSet) => ResolutionFailure::HomeNotSet,
        BoundedResolveError::Path(ResolveError::PathOutsideWorkspace(_)) => ResolutionFailure::OutsideWorkspace,
        BoundedResolveError::Path(ResolveError::Fs(error)) => fs_failure(error),
    }
}

#[cfg(test)]
mod tests;
