//! Running a workspace directory command from end to end.

use std::sync::Arc;

use trogonai_harness_host::{Environment, FileSystem};
use trogonai_harness_workspace::{
    AccessError, Action, CommandOutcome, CommittedDirectories, CommittedError, DirectoryIdentities, FailurePhase,
    Mutation, Reconciliation, WorkspaceAccess, WorkspaceRoot, WorkspaceRootError, committed_access, reconcile,
    removed_path,
};

use crate::loader::SettingsLoader;
use crate::paths::ConfigPaths;
use crate::settings_patch::{DurablePath, InvalidFieldError, WorkspaceDirectoryMutation, WorkspaceDirectoryPatch};
use crate::settings_store::{CommitOutcome, Store, StoreError};

/// Why a workspace directory command did not run.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// The directory named is not one a session can be given.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The workspace this run is in is not a directory a session can be given.
    #[error(transparent)]
    Root(#[from] WorkspaceRootError),
    /// The change does not fit in a settings file.
    #[error(transparent)]
    Field(#[from] InvalidFieldError),
    /// Nothing this session reaches is named by what was asked to be removed.
    #[error("no additional directory of this session is named by that")]
    UnknownDirectory,
    /// The settings file could not be changed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The settings file could not be read back after the change.
    #[error(transparent)]
    Committed(#[from] CommittedError),
}

/// A command that did not run, and how far it got.
///
/// The phase is carried with the failure rather than written into a pointer
/// the caller passes in, because a caller that reads the phase after an error
/// it did not check is a caller reporting the wrong one.
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct CommandFailureError {
    /// How far the command got.
    pub phase: FailurePhase,
    /// What stopped it.
    #[source]
    pub error: CommandError,
}

/// The former name of [`CommandFailureError`].
pub type CommandFailure = CommandFailureError;

impl CommandFailureError {
    /// A failure at this phase.
    fn at(phase: FailurePhase, error: impl Into<CommandError>) -> Self {
        Self {
            phase,
            error: error.into(),
        }
    }
}

/// Changing which directories a workspace reaches.
pub struct WorkspaceDirectories<'a> {
    /// Which files this run reads.
    paths: &'a ConfigPaths,
    /// Where directories are resolved and the workspace file is read.
    files: Arc<dyn FileSystem>,
}

impl<'a> WorkspaceDirectories<'a> {
    /// Commands against the workspace these paths name.
    #[must_use]
    pub fn new(paths: &'a ConfigPaths, files: Arc<dyn FileSystem>) -> Self {
        Self { paths, files }
    }

    /// Runs one command, and reports what it changed.
    ///
    /// # Errors
    ///
    /// [`CommandFailureError`], carrying how far the command got. A commit the
    /// store could not confirm is not a failure: it comes back as
    /// [`CommandOutcome::Indeterminate`] holding whichever of the two saved
    /// states the file turned out to be left in.
    pub async fn execute(
        &self,
        environment: &dyn Environment,
        store: &mut Store,
        current: &WorkspaceAccess,
        action: &Action,
    ) -> Result<CommandOutcome, CommandFailureError> {
        let primary = WorkspaceRoot::new(self.paths.workspace_root())
            .map_err(|error| CommandFailureError::at(FailurePhase::Stage, error))?;
        let identities = DirectoryIdentities::new(Arc::clone(&self.files));

        let staging = self.stage(&identities, &primary, current, action).await?;
        let runtime = staging.access.as_ref().unwrap_or(current);
        let staged = staging.access.as_ref();
        let mutation = build_mutation(&primary, current, runtime, staging.patch, action)
            .map_err(|error| CommandFailureError::at(FailurePhase::Stage, error))?;

        let outcome = match store.apply_workspace_directory_patch(mutation).await {
            Ok(outcome) => outcome,
            Err(StoreError::CommitIndeterminate) => {
                let Some(intended) = staged else {
                    return Ok(CommandOutcome::Indeterminate(Reconciliation::Unconfirmed));
                };
                let committed = self.committed(environment, store).await;
                return Ok(CommandOutcome::Indeterminate(reconcile(current, intended, &committed)));
            }
            Err(error) => return Err(CommandFailureError::at(FailurePhase::Commit, error)),
        };

        let committed = self.committed(environment, store).await;
        let access = committed_access(&identities, &primary, runtime, &committed)
            .await
            .map_err(|error| CommandFailureError::at(FailurePhase::Reconcile, error))?;

        let mutation = Mutation::new(
            action.clone(),
            matches!(outcome, CommitOutcome::Committed(_)),
            !current.same_directories(&access),
        )
        .with_launch_flag_can_restore(current.command_line_source_removed(&access));

        Ok(CommandOutcome::Applied { access, mutation })
    }

    /// The session this command would leave behind, and the change it writes.
    ///
    /// The directory written down is the one resolved here, not one read back out of the staged
    /// session, because there may not be a staged session to read it from.
    async fn stage(
        &self,
        identities: &DirectoryIdentities,
        primary: &WorkspaceRoot,
        current: &WorkspaceAccess,
        action: &Action,
    ) -> Result<Staging, CommandFailureError> {
        match action {
            Action::Add(path) => {
                let identity = identities
                    .canonical_directory(primary, path)
                    .await
                    .map_err(staging_failure)?;
                let access = match current.with_saved(identities, primary, identity.as_path()).await {
                    Ok(access) => Some(access),
                    Err(AccessError::TooManyDirectories) => None,
                    Err(error) => return Err(staging_failure(error)),
                };
                let patch =
                    WorkspaceDirectoryPatch::Add(DurablePath::new(identity.into_path()).map_err(staging_failure)?);
                Ok(Staging { access, patch })
            }
            Action::Remove(path) => {
                let access = current
                    .without(identities, primary, path)
                    .await
                    .map_err(staging_failure)?;
                let removed =
                    removed_path(current, &access).ok_or_else(|| staging_failure(CommandError::UnknownDirectory))?;
                let patch = WorkspaceDirectoryPatch::Remove(DurablePath::new(removed).map_err(staging_failure)?);
                Ok(Staging {
                    access: Some(access),
                    patch,
                })
            }
            Action::Clear => Ok(Staging {
                access: Some(current.cleared()),
                patch: WorkspaceDirectoryPatch::Clear,
            }),
        }
    }

    /// What the settings file says about saved directories right now.
    async fn committed(&self, environment: &dyn Environment, store: &Store) -> CommittedDirectories {
        SettingsLoader::new(self.paths, Arc::clone(&self.files))
            .reading_profile(store)
            .detailed(environment)
            .await
            .expect("settings load succeeds for directory commit")
            .committed_directories()
    }
}

/// A failure while working out what a command would do.
fn staging_failure(error: impl Into<CommandError>) -> CommandFailureError {
    CommandFailureError::at(FailurePhase::Stage, error)
}

/// What a staged command would do.
struct Staging {
    /// The session the command would leave behind, when it can have one.
    access: Option<WorkspaceAccess>,
    /// The change the settings file is asked for.
    patch: WorkspaceDirectoryPatch,
}

/// The change this command asks the settings file for.
fn build_mutation(
    primary: &WorkspaceRoot,
    current: &WorkspaceAccess,
    runtime: &WorkspaceAccess,
    patch: WorkspaceDirectoryPatch,
    action: &Action,
) -> Result<WorkspaceDirectoryMutation, CommandError> {
    let command_line = match action {
        Action::Add(_) => runtime
            .command_line_directories()
            .into_iter()
            .map(DurablePath::new)
            .collect::<Result<Vec<_>, _>>()?,
        Action::Remove(_) | Action::Clear => Vec::new(),
    };

    Ok(
        WorkspaceDirectoryMutation::new(DurablePath::new(primary.as_path())?, patch)
            .with_observed_sources(current.saved_sources().to_vec())?
            .with_command_line_directories(command_line)?,
    )
}

#[cfg(test)]
mod tests;
