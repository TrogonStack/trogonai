//! Committing a prepared mutation, or leaving the filesystem as it was found.
//!
//! Nothing here decides whether the change was allowed. That was settled before
//! the mutation was prepared, and an apply that finds the ground moved rejects
//! rather than re-deciding.

use trogonai_harness_contracts::mutation::{PolicyEvaluatedFileTargets, Preimage, TraversalState};
use trogonai_harness_host::{
    CancelToken, Child, Clock, Directory, DirectoryTree, Entropy, FilePermissions, FsError, StagedFile,
};
use trogonai_harness_types::{ContentHash, FileIdentity, FileKind, ToolCall, UnixMillis};

use crate::mutation::{FileExecutionAuthorization, PreparedFileMutation};
use crate::mutation_apply::{
    ApplyRejection, ApplyRejectionReason, ApplyResult, ChangeTrackerHandoff, CommittedFileHandoff,
    CreatedParentResidue, ParentCleanupResidueReason,
};
use crate::mutation_change::MAX_CONTENT_BYTES;

mod constants;
use constants::{STAGE_CHUNK_BYTES, STAGE_PREFIX};

/// A prepared mutation may commit once, and this one already did.
///
/// Not a rejection: a rejection is an answer about the filesystem that a caller
/// reports, and this is a caller having asked for something it was already given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the prepared mutation was already committed")]
pub struct AlreadyCommittedError;
/// Former name of [`AlreadyCommittedError`].
pub type AlreadyCommitted = AlreadyCommittedError;

/// The host seams an apply reaches through.
///
/// Bundled because no caller chooses these separately: they are what one
/// filesystem, one clock and one turn are, and an apply that took them apart
/// could be handed a clock from one host and directories from another.
pub struct ApplyEnvironment<'h> {
    /// Directory handles, which is what lets a name mean one entry across a walk.
    pub directories: &'h dyn DirectoryTree,
    /// Where the staged name's unguessable half comes from.
    pub entropy: &'h dyn Entropy,
    /// What stamps the commit.
    pub clock: &'h dyn Clock,
    /// Whether the turn that asked for this is still waiting for it.
    pub cancel: &'h CancelToken,
}

/// Applies a prepared mutation.
///
/// # Errors
///
/// Returns [`AlreadyCommittedError`] when the prepared mutation's one commit was
/// already taken, by this call or by another one racing it. Everything the
/// filesystem can say is an [`ApplyResult`] rather than an error, because a
/// caller reports a rejection to the model the same way it reports a commit.
pub async fn apply(
    env: &ApplyEnvironment<'_>,
    call: &ToolCall,
    authorization: &FileExecutionAuthorization<'_>,
) -> Result<ApplyResult, AlreadyCommittedError> {
    apply_observed(env, call, authorization, &Unobserved).await
}

/// Revalidates an equality disclosure without staging or replacing a file.
///
/// # Errors
///
/// Returns the rejection to report when the call, traversal, content, or active
/// turn no longer matches the prepared no-op. A readable file need not be
/// writable because equality disclosure leaves its contents untouched.
pub async fn validate_noop(
    env: &ApplyEnvironment<'_>,
    call: &ToolCall,
    prepared: &PreparedFileMutation<'_>,
) -> Result<(), ApplyRejectionReason> {
    if !prepared.is_noop() || !binding_valid(call, prepared) {
        return Err(ApplyRejectionReason::BindingMismatch);
    }
    if env.cancel.is_cancelled() {
        return Err(ApplyRejectionReason::Cancelled);
    }
    let policy = prepared.policy_targets();
    let realized = policy
        .traversal_directories()
        .iter()
        .map(|entry| match entry.state {
            TraversalState::Existing(identity) => Ok(identity),
            TraversalState::Create { .. } => Err(ApplyRejectionReason::TraversalChanged),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let parent = revalidate_traversal(env.directories, policy, &realized)
        .await
        .map_err(|failure| match failure {
            WalkFailure::Changed => ApplyRejectionReason::TraversalChanged,
            WalkFailure::IoFailure => ApplyRejectionReason::IoFailure,
        })?;
    let components = &policy.anchor().relative_components;
    let target_name = policy.component(components[components.len() - 1]);
    let result = match validate_preimage(parent.as_ref(), target_name, prepared, None, None, PreimageAccess::Read).await
    {
        PreimageValidation::Valid(_) => Ok(()),
        PreimageValidation::Stale => Err(ApplyRejectionReason::StalePreimage),
        PreimageValidation::IoFailure => Err(ApplyRejectionReason::IoFailure),
    };
    if env.cancel.is_cancelled() {
        return Err(ApplyRejectionReason::Cancelled);
    }
    result
}

/// The whole of [`apply`], with somewhere for a test to interleave a change.
async fn apply_observed(
    env: &ApplyEnvironment<'_>,
    call: &ToolCall,
    authorization: &FileExecutionAuthorization<'_>,
    observer: &dyn ApplyObserver,
) -> Result<ApplyResult, AlreadyCommittedError> {
    let Some(prepared) = authorization.prepared() else {
        return Ok(rejected(ApplyRejectionReason::BindingMismatch));
    };
    if !binding_valid(call, prepared) {
        return Ok(rejected(ApplyRejectionReason::BindingMismatch));
    }
    if prepared.commit().is_taken() {
        return Err(AlreadyCommittedError);
    }
    if env.cancel.is_cancelled() {
        return Ok(rejected(ApplyRejectionReason::Cancelled));
    }

    let mut staging = Staging::new(prepared.policy_targets());
    match stage_and_rename(&mut staging, env, call, prepared, observer).await {
        Ok(committed_at) => Ok(ApplyResult::Committed(Box::new(handoff(prepared, committed_at)))),
        Err(StageFailure::Rejected(reason)) => {
            let residue = staging.clean_up(env.directories).await;
            Ok(ApplyResult::Rejected(ApplyRejection::new(reason).with_residue(residue)))
        }
        Err(StageFailure::LostTheClaim) => {
            staging.clean_up(env.directories).await;
            Err(AlreadyCommittedError)
        }
    }
}

/// Why the staging sequence stopped.
enum StageFailure {
    /// The apply has an answer, and it is not a commit.
    Rejected(ApplyRejectionReason),
    /// Something else took the one commit this mutation was good for.
    LostTheClaim,
}

/// Writes the new content beside the target and moves it into place.
///
/// What makes the last window narrow rather than absent is the rename happening through the
/// same handle the final checks were asked of: the platform will not freeze a directory's
/// names, so a mover that wins the gap between the last check and the rename still wins.
#[expect(
    clippy::expect_used,
    reason = "realizing the traversal opens the parent; the staged name was recorded above"
)]
async fn stage_and_rename<'p>(
    staging: &mut Staging<'p>,
    env: &ApplyEnvironment<'_>,
    call: &ToolCall,
    prepared: &PreparedFileMutation<'_>,
    observer: &dyn ApplyObserver,
) -> Result<UnixMillis, StageFailure> {
    staging
        .realize_traversal(env.directories)
        .await
        .map_err(StageFailure::Rejected)?;

    let Staging {
        policy,
        parent,
        temp,
        realized,
        ..
    } = &mut *staging;
    let policy: &'p PolicyEvaluatedFileTargets = policy;
    let parent: &dyn Directory = parent.as_deref().expect("realizing the traversal opens the parent");
    let components = &policy.anchor().relative_components;
    let target_name = policy.component(components[components.len() - 1]);

    let destination_permissions =
        match validate_preimage(parent, target_name, prepared, None, None, PreimageAccess::Write).await {
            PreimageValidation::Valid(permissions) => permissions,
            PreimageValidation::Stale => {
                return Err(StageFailure::Rejected(ApplyRejectionReason::StalePreimage));
            }
            PreimageValidation::IoFailure => {
                return Err(StageFailure::Rejected(ApplyRejectionReason::IoFailure));
            }
        };

    let temp_name = staged_name(env.entropy);
    let mut stage = parent
        .create_child_file(
            &temp_name,
            destination_permissions.unwrap_or(FilePermissions::DEFAULT_FILE),
        )
        .await
        .map_err(|_| StageFailure::Rejected(ApplyRejectionReason::IoFailure))?;

    let opened = stage
        .state()
        .await
        .map_err(|_| StageFailure::Rejected(ApplyRejectionReason::IoFailure))?;
    if opened.identity.kind != FileKind::File || opened.names != 1 {
        return Err(StageFailure::Rejected(ApplyRejectionReason::StagedSourceChanged));
    }
    *temp = Some(StagedName {
        name: temp_name.clone(),
        identity: opened.identity,
    });

    // The host creates through the umask, so the bits asked for are set again
    // once the file exists and the name is this call's alone.
    if let Some(permissions) = destination_permissions {
        stage
            .set_permissions(permissions)
            .await
            .map_err(|_| StageFailure::Rejected(ApplyRejectionReason::IoFailure))?;
    }

    write_staged_content(stage.as_mut(), prepared.after_content(), env.cancel, observer)
        .await
        .map_err(|failure| {
            StageFailure::Rejected(match failure {
                StagedWriteFailure::Cancelled => ApplyRejectionReason::Cancelled,
                StagedWriteFailure::IoFailure => ApplyRejectionReason::IoFailure,
            })
        })?;
    stage
        .sync()
        .await
        .map_err(|_| StageFailure::Rejected(ApplyRejectionReason::IoFailure))?;
    cancelled_check(env.cancel)?;

    observer.after_stage(parent, &temp_name).await;
    if !binding_valid(call, prepared) {
        return Err(StageFailure::Rejected(ApplyRejectionReason::BindingMismatch));
    }
    cancelled_check(env.cancel)?;

    match validate_preimage(
        parent,
        target_name,
        prepared,
        destination_permissions,
        Some(observer),
        PreimageAccess::Write,
    )
    .await
    {
        PreimageValidation::Valid(_) => {}
        PreimageValidation::Stale => {
            return Err(StageFailure::Rejected(ApplyRejectionReason::StalePreimage));
        }
        PreimageValidation::IoFailure => {
            return Err(StageFailure::Rejected(ApplyRejectionReason::IoFailure));
        }
    }

    let staged_identity = temp.as_ref().expect("the staged name was recorded above").identity;
    staged_source_result(
        validate_staged_source(
            parent,
            &temp_name,
            stage.as_ref(),
            staged_identity,
            prepared.after_content(),
        )
        .await,
    )?;
    cancelled_check(env.cancel)?;

    let commit_parent = revalidate_traversal(env.directories, policy, realized)
        .await
        .map_err(|failure| {
            StageFailure::Rejected(match failure {
                WalkFailure::Changed => ApplyRejectionReason::TraversalChanged,
                WalkFailure::IoFailure => ApplyRejectionReason::IoFailure,
            })
        })?;

    match validate_target_entry(commit_parent.as_ref(), target_name, policy.items()[0].expected_identity).await {
        EntryValidation::Valid => {}
        EntryValidation::Changed => {
            return Err(StageFailure::Rejected(ApplyRejectionReason::StalePreimage));
        }
        EntryValidation::IoFailure => {
            return Err(StageFailure::Rejected(ApplyRejectionReason::IoFailure));
        }
    }
    staged_source_result(
        validate_staged_source_identity(
            commit_parent.as_ref(),
            &temp_name,
            stage.as_ref(),
            staged_identity,
            prepared.after_content().len(),
        )
        .await,
    )?;
    cancelled_check(env.cancel)?;
    observer.after_final_validation().await;

    if !prepared.commit().take() {
        return Err(StageFailure::LostTheClaim);
    }
    commit_parent
        .rename_child(&temp_name, target_name)
        .await
        .map_err(|_| StageFailure::Rejected(ApplyRejectionReason::IoFailure))?;
    *temp = None;

    Ok(UnixMillis::from_system_time(env.clock.now()).unwrap_or_else(|| UnixMillis::new(0)))
}

/// Everything an apply made that it may have to unmake.
struct Staging<'p> {
    policy: &'p PolicyEvaluatedFileTargets,
    created: Vec<CreatedParentRecord>,
    realized: Vec<FileIdentity>,
    parent: Option<Box<dyn Directory>>,
    temp: Option<StagedName>,
}

/// The staged file, and which entry that name was when it was created.
struct StagedName {
    name: String,
    identity: FileIdentity,
}

/// A directory this apply created on the way in.
struct CreatedParentRecord {
    component_index: usize,
    path_end: usize,
    permission_target_index: usize,
    identity: FileIdentity,
}

impl<'p> Staging<'p> {
    fn new(policy: &'p PolicyEvaluatedFileTargets) -> Self {
        Self {
            policy,
            created: Vec::new(),
            realized: Vec::new(),
            parent: None,
            temp: None,
        }
    }

    /// Walks to the target's directory, creating the ones the proof authorized.
    async fn realize_traversal(&mut self, tree: &dyn DirectoryTree) -> Result<(), ApplyRejectionReason> {
        let policy = self.policy;
        let mut current = open_anchor(tree, policy).await.map_err(realize_reason)?;

        for entry in policy.traversal_directories() {
            let component = policy.component(policy.anchor().relative_components[entry.component_index]);
            match entry.state {
                TraversalState::Existing(expected) => {
                    let next = match current.open_child(component).await {
                        Ok(Child::Directory(next)) => next,
                        Ok(Child::SymLink) => {
                            return Err(ApplyRejectionReason::TraversalChanged);
                        }
                        Err(error) => return Err(realize_reason(walk_failure(&error))),
                    };
                    let actual = next.identity().await.map_err(|_| ApplyRejectionReason::IoFailure)?;
                    if actual != expected {
                        return Err(ApplyRejectionReason::TraversalChanged);
                    }
                    self.realized.push(actual);
                    current = next;
                }
                TraversalState::Create {
                    permission_target_index,
                } => {
                    current
                        .create_child_dir(component)
                        .await
                        .map_err(|error| realize_reason(walk_failure(&error)))?;
                    let next = match current.open_child(component).await {
                        Ok(Child::Directory(next)) => next,
                        _ => {
                            let _ = current.remove_child_dir(component).await;
                            return Err(ApplyRejectionReason::IoFailure);
                        }
                    };
                    let Ok(actual) = next.identity().await else {
                        drop(next);
                        let _ = current.remove_child_dir(component).await;
                        return Err(ApplyRejectionReason::IoFailure);
                    };
                    self.realized.push(actual);
                    self.created.push(CreatedParentRecord {
                        component_index: entry.component_index,
                        path_end: entry.path_end,
                        permission_target_index,
                        identity: actual,
                    });
                    current = next;
                }
            }
        }

        self.parent = Some(current);
        Ok(())
    }

    /// Removes the staged file and the directories this apply made for it.
    ///
    /// Every removal proves first that what is about to go is what this call
    /// put there, because an apply that lost a race would otherwise finish by
    /// deleting whoever won it.
    async fn clean_up(&mut self, tree: &dyn DirectoryTree) -> Vec<CreatedParentResidue> {
        let removed = match (self.parent.as_deref(), self.temp.as_ref()) {
            (Some(parent), Some(staged)) => remove_staged(parent, staged).await,
            _ => false,
        };
        if removed {
            self.temp = None;
        }
        self.parent = None;

        let mut residue = Vec::new();
        for created in self.created.iter().rev() {
            if let Some(left) = cleanup_created_parent(tree, self.policy, &self.realized, created).await {
                residue.push(left);
            }
        }
        residue
    }
}

/// Deletes the staged file, if it is still the file that was staged.
async fn remove_staged(parent: &dyn Directory, staged: &StagedName) -> bool {
    let Some(observed) = observed_file_identity(parent, &staged.name).await else {
        return false;
    };
    if observed != staged.identity {
        return false;
    }
    parent.remove_child_file(&staged.name).await.is_ok()
}

/// Takes back one directory this apply created, or says why it could not.
async fn cleanup_created_parent(
    tree: &dyn DirectoryTree,
    policy: &PolicyEvaluatedFileTargets,
    realized: &[FileIdentity],
    created: &CreatedParentRecord,
) -> Option<CreatedParentResidue> {
    let Ok(mut current) = open_anchor(tree, policy).await else {
        return Some(residue(created, None, ParentCleanupResidueReason::IdentityChanged));
    };

    let above = &policy.traversal_directories()[..created.component_index];
    for (entry, expected) in above.iter().zip(realized) {
        let component = policy.component(policy.anchor().relative_components[entry.component_index]);
        let Ok(Child::Directory(next)) = current.open_child(component).await else {
            return Some(residue(created, None, ParentCleanupResidueReason::IdentityChanged));
        };
        match next.identity().await {
            Ok(actual) if actual == *expected => current = next,
            _ => {
                return Some(residue(created, None, ParentCleanupResidueReason::IdentityChanged));
            }
        }
    }

    let component = policy.component(policy.anchor().relative_components[created.component_index]);
    let child = match current.open_child(component).await {
        Ok(Child::Directory(child)) => child,
        Err(FsError::NotFound(_)) => return None,
        _ => {
            return Some(residue(created, None, ParentCleanupResidueReason::IdentityChanged));
        }
    };
    let Ok(observed) = child.identity().await else {
        return Some(residue(created, None, ParentCleanupResidueReason::IdentityChanged));
    };
    drop(child);
    if observed != created.identity {
        return Some(residue(
            created,
            Some(observed),
            ParentCleanupResidueReason::IdentityChanged,
        ));
    }

    match current.remove_child_dir(component).await {
        Ok(()) => None,
        Err(FsError::NotEmpty(_)) => Some(residue(created, Some(observed), ParentCleanupResidueReason::NotEmpty)),
        Err(_) => Some(residue(
            created,
            Some(observed),
            ParentCleanupResidueReason::RemoveFailed,
        )),
    }
}

fn residue(
    created: &CreatedParentRecord,
    observed_identity: Option<FileIdentity>,
    reason: ParentCleanupResidueReason,
) -> CreatedParentResidue {
    CreatedParentResidue {
        component_index: created.component_index,
        path_end: created.path_end,
        permission_target_index: created.permission_target_index,
        observed_identity,
        reason,
    }
}

/// Why a walk stopped.
enum WalkFailure {
    /// The path is no longer the path the proof describes.
    Changed,
    /// The host could not answer.
    IoFailure,
}

fn walk_failure(error: &FsError) -> WalkFailure {
    if path_state_changed(error) {
        WalkFailure::Changed
    } else {
        WalkFailure::IoFailure
    }
}

const fn realize_reason(failure: WalkFailure) -> ApplyRejectionReason {
    match failure {
        WalkFailure::Changed => ApplyRejectionReason::TraversalChanged,
        WalkFailure::IoFailure => ApplyRejectionReason::IoFailure,
    }
}

/// Whether the host is describing a path that moved rather than a host failure.
///
/// Three of them are one answer from these handles: a name that is a directory where a file was
/// expected, or the other way round, is [`FsError::WrongKind`], and a link is reported as a
/// link rather than followed, so it is caught where the walk asks for a directory.
fn path_state_changed(error: &FsError) -> bool {
    matches!(
        error,
        FsError::NotFound(_) | FsError::WrongKind(_) | FsError::AlreadyExists(_)
    )
}

/// Re-opens the anchor one component at a time, following no link.
///
/// Descending by handle is the walk the proof was built by.
async fn open_anchor(
    tree: &dyn DirectoryTree,
    policy: &PolicyEvaluatedFileTargets,
) -> Result<Box<dyn Directory>, WalkFailure> {
    let mut dir = tree.root().await.map_err(|error| walk_failure(&error))?;
    for name in policy.anchor_path().split('/').filter(|name| !name.is_empty()) {
        dir = match dir.open_child(name).await.map_err(|error| walk_failure(&error))? {
            Child::Directory(next) => next,
            Child::SymLink => return Err(WalkFailure::Changed),
        };
    }
    let identity = dir.identity().await.map_err(|_| WalkFailure::IoFailure)?;
    if identity != policy.anchor().identity {
        return Err(WalkFailure::Changed);
    }
    Ok(dir)
}

/// Walks the traversal again, against what the first walk found rather than
/// against what the proof said, so a directory created here is checked too.
async fn revalidate_traversal(
    tree: &dyn DirectoryTree,
    policy: &PolicyEvaluatedFileTargets,
    realized: &[FileIdentity],
) -> Result<Box<dyn Directory>, WalkFailure> {
    let mut current = open_anchor(tree, policy).await?;
    for (entry, expected) in policy.traversal_directories().iter().zip(realized) {
        let component = policy.component(policy.anchor().relative_components[entry.component_index]);
        let next = match current
            .open_child(component)
            .await
            .map_err(|error| walk_failure(&error))?
        {
            Child::Directory(next) => next,
            Child::SymLink => return Err(WalkFailure::Changed),
        };
        if next.identity().await.map_err(|_| WalkFailure::IoFailure)? != *expected {
            return Err(WalkFailure::Changed);
        }
        current = next;
    }
    Ok(current)
}

/// What the target turned out to be when it was looked at again.
enum PreimageValidation {
    /// It is what it was, carrying the bits it carries.
    Valid(Option<FilePermissions>),
    /// It is not what it was.
    Stale,
    /// The host could not answer.
    IoFailure,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreimageAccess {
    Read,
    Write,
}

/// Proves the target is still the entry the change was worked out against.
///
/// Called twice: once before anything is written, and once after, with the bits
/// the first call read. The second call is what makes a file that was replaced
/// while the staged copy was being written a rejection rather than a silent
/// overwrite of somebody else's work.
async fn validate_preimage(
    parent: &dyn Directory,
    target_name: &str,
    prepared: &PreparedFileMutation<'_>,
    expected_permissions: Option<FilePermissions>,
    observer: Option<&dyn ApplyObserver>,
    access: PreimageAccess,
) -> PreimageValidation {
    let (content, content_hash) = match prepared.preimage() {
        Preimage::Absent => {
            return match parent.child_state(target_name).await {
                Err(FsError::NotFound(_)) => PreimageValidation::Valid(None),
                Err(error) if path_state_changed(&error) => PreimageValidation::Stale,
                Err(_) => PreimageValidation::IoFailure,
                Ok(_) => PreimageValidation::Stale,
            };
        }
        Preimage::Present { content, content_hash } => (*content, content_hash),
    };

    let state = match parent.child_state(target_name).await {
        Ok(state) => state,
        Err(error) => {
            return if path_state_changed(&error) {
                PreimageValidation::Stale
            } else {
                PreimageValidation::IoFailure
            };
        }
    };
    if state.identity.kind != FileKind::File || state.size != content.len() as u64 {
        return PreimageValidation::Stale;
    }
    let Some(expected_identity) = prepared.policy_targets().items()[0].expected_identity else {
        return PreimageValidation::Stale;
    };
    if state.identity != expected_identity {
        return PreimageValidation::Stale;
    }
    // A destination nobody may write to is the host refusing rather than the
    // file having changed, because retrying the same call would fail the same way.
    if access == PreimageAccess::Write && !state.permissions.is_writable() {
        return PreimageValidation::IoFailure;
    }
    if let Some(permissions) = expected_permissions
        && state.permissions != permissions
    {
        return PreimageValidation::Stale;
    }

    let bytes = match parent.read_child_prefix(target_name, content.len() + 1).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return if path_state_changed(&error) {
                PreimageValidation::Stale
            } else {
                PreimageValidation::IoFailure
            };
        }
    };
    if ContentHash::of(&bytes) != *content_hash {
        return PreimageValidation::Stale;
    }
    if let Some(observer) = observer {
        observer.after_final_preimage_read(parent, target_name).await;
    }

    match validate_target_entry(parent, target_name, Some(state.identity)).await {
        EntryValidation::Valid => PreimageValidation::Valid(Some(state.permissions)),
        EntryValidation::Changed => PreimageValidation::Stale,
        EntryValidation::IoFailure => PreimageValidation::IoFailure,
    }
}

/// What a name turned out to be.
enum EntryValidation {
    /// What the caller expected, including expecting nothing.
    Valid,
    /// Something else, or something where nothing was expected.
    Changed,
    /// The host could not answer.
    IoFailure,
}

/// Asks whether a name is the entry it is supposed to be, or is supposed to be
/// nothing and is.
async fn validate_target_entry(
    parent: &dyn Directory,
    name: &str,
    expected_identity: Option<FileIdentity>,
) -> EntryValidation {
    let state = match parent.child_state(name).await {
        Ok(state) => state,
        Err(FsError::NotFound(_)) if expected_identity.is_none() => return EntryValidation::Valid,
        Err(error) => {
            return if path_state_changed(&error) {
                EntryValidation::Changed
            } else {
                EntryValidation::IoFailure
            };
        }
    };
    let Some(expected_identity) = expected_identity else {
        return EntryValidation::Changed;
    };
    if state.identity.kind != FileKind::File {
        return EntryValidation::Changed;
    }
    if state.identity == expected_identity {
        EntryValidation::Valid
    } else {
        EntryValidation::Changed
    }
}

/// What the staged file turned out to be.
enum StagedValidation {
    /// The file this apply created, holding what this apply wrote.
    Valid,
    /// Something else, or something else's content.
    Changed,
    /// The host could not answer.
    IoFailure,
}

fn staged_source_result(validation: StagedValidation) -> Result<(), StageFailure> {
    match validation {
        StagedValidation::Valid => Ok(()),
        StagedValidation::Changed => Err(StageFailure::Rejected(ApplyRejectionReason::StagedSourceChanged)),
        StagedValidation::IoFailure => Err(StageFailure::Rejected(ApplyRejectionReason::IoFailure)),
    }
}

/// Proves the staged file is this apply's, and holds what this apply wrote.
///
/// Here the content is already in hand and bounded by the same preparation limit, so the bytes
/// are compared directly.
async fn validate_staged_source(
    parent: &dyn Directory,
    temp_name: &str,
    stage: &dyn StagedFile,
    expected_identity: FileIdentity,
    expected_content: &str,
) -> StagedValidation {
    match validate_staged_source_identity(parent, temp_name, stage, expected_identity, expected_content.len()).await {
        StagedValidation::Valid => {}
        other => return other,
    }
    let Ok(bytes) = stage.read_all().await else {
        return StagedValidation::IoFailure;
    };
    if bytes == expected_content.as_bytes() {
        StagedValidation::Valid
    } else {
        StagedValidation::Changed
    }
}

/// Proves the handle and the name still reach one file, and that it is this
/// apply's file.
///
/// A second name on the staged file is what says somebody else found it, which
/// is why the count is checked rather than only the entry's number.
async fn validate_staged_source_identity(
    parent: &dyn Directory,
    temp_name: &str,
    stage: &dyn StagedFile,
    expected_identity: FileIdentity,
    expected_size: usize,
) -> StagedValidation {
    let Ok(state) = stage.state().await else {
        return StagedValidation::IoFailure;
    };
    if state.identity.kind != FileKind::File || state.names != 1 || state.size != expected_size as u64 {
        return StagedValidation::Changed;
    }
    if state.identity != expected_identity {
        return StagedValidation::Changed;
    }
    match observed_file_identity(parent, temp_name).await {
        Some(named) if named == expected_identity => StagedValidation::Valid,
        _ => StagedValidation::Changed,
    }
}

/// The entry a name reaches, when that is one file nobody else has a name for.
async fn observed_file_identity(parent: &dyn Directory, name: &str) -> Option<FileIdentity> {
    let state = parent.child_state(name).await.ok()?;
    (state.identity.kind == FileKind::File && state.names == 1).then_some(state.identity)
}

/// Why writing the staged content stopped.
enum StagedWriteFailure {
    /// The turn ended.
    Cancelled,
    /// The host refused.
    IoFailure,
}

/// Writes the new content, in pieces, watching for the turn ending between them.
async fn write_staged_content(
    stage: &mut dyn StagedFile,
    content: &str,
    cancel: &CancelToken,
    observer: &dyn ApplyObserver,
) -> Result<(), StagedWriteFailure> {
    let bytes = content.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        if cancel.is_cancelled() {
            return Err(StagedWriteFailure::Cancelled);
        }
        let end = (offset + STAGE_CHUNK_BYTES).min(bytes.len());
        stage
            .write_all(&bytes[offset..end])
            .await
            .map_err(|_| StagedWriteFailure::IoFailure)?;
        offset = end;
        observer.after_write_chunk(offset).await;
    }
    if cancel.is_cancelled() {
        return Err(StagedWriteFailure::Cancelled);
    }
    Ok(())
}

fn cancelled_check(cancel: &CancelToken) -> Result<(), StageFailure> {
    if cancel.is_cancelled() {
        Err(StageFailure::Rejected(ApplyRejectionReason::Cancelled))
    } else {
        Ok(())
    }
}

/// Whether the call being applied is the call that was prepared.
fn binding_valid(call: &ToolCall, prepared: &PreparedFileMutation<'_>) -> bool {
    if !prepared.binding().matches(call.id.as_str(), &call.arguments_json) {
        return false;
    }
    if call.name.as_str() != prepared.tool_name() {
        return false;
    }
    if prepared.after_content().len() > MAX_CONTENT_BYTES {
        return false;
    }
    match prepared.preimage() {
        Preimage::Absent => true,
        Preimage::Present { content, content_hash } => {
            content.len() <= MAX_CONTENT_BYTES && ContentHash::of(content.as_bytes()) == *content_hash
        }
    }
}

/// The name the new content is written under before it is given the real one.
fn staged_name(entropy: &dyn Entropy) -> String {
    let mut bytes = [0_u8; 16];
    entropy.fill(&mut bytes);
    let mut name = String::with_capacity(STAGE_PREFIX.len() + bytes.len() * 2);
    name.push_str(STAGE_PREFIX);
    name.push_str(&trogonai_harness_types::hex::encode(&bytes));
    name
}

/// What everyone who has to hear about a commit is told.
fn handoff(prepared: &PreparedFileMutation<'_>, committed_at: UnixMillis) -> CommittedFileHandoff {
    CommittedFileHandoff::new(
        prepared.preview().clone(),
        ChangeTrackerHandoff {
            operation: prepared.operation(),
            raw_path: prepared.target_path().to_owned(),
            previous_content: match prepared.preimage() {
                Preimage::Absent => None,
                Preimage::Present { content, .. } => Some((*content).to_owned()),
            },
            committed_content: ContentHash::of(prepared.after_content().as_bytes()),
            committed_at,
        },
    )
}

fn rejected(reason: ApplyRejectionReason) -> ApplyResult {
    ApplyResult::Rejected(ApplyRejection::new(reason))
}

/// Somewhere to interleave a change with an apply that is already running.
///
/// Here the four are one trait whose methods do nothing, so the shipped apply passes a value
/// with no behavior rather than four null pointers.
#[async_trait::async_trait]
trait ApplyObserver: Send + Sync {
    /// After each piece of the new content reaches the host.
    async fn after_write_chunk(&self, _written: usize) {}

    /// After the staged file is written and made durable.
    async fn after_stage(&self, _parent: &dyn Directory, _staged_name: &str) {}

    /// After the target's content is read back for the last time.
    async fn after_final_preimage_read(&self, _parent: &dyn Directory, _target_name: &str) {}

    /// After every check has passed and before the commit is claimed.
    async fn after_final_validation(&self) {}
}

/// The observer a real apply runs under.
struct Unobserved;

impl ApplyObserver for Unobserved {}

#[cfg(test)]
mod tests;
