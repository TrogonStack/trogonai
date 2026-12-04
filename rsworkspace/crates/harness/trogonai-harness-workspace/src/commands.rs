//! What a workspace command was asked to do, and what doing it changed.

use std::path::{Path, PathBuf};

use crate::access::{AccessError, DirectoryIdentities, WorkspaceAccess};
use crate::root::WorkspaceRoot;

/// What a workspace command was asked to do.
///
/// Here they are the one value they describe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Reach one more directory.
    Add(PathBuf),
    /// Stop reaching one.
    Remove(PathBuf),
    /// Stop reaching any of them.
    Clear,
}

impl Action {
    /// The verb this action is reported as.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Add(_) => "add",
            Self::Remove(_) => "remove",
            Self::Clear => "clear",
        }
    }

    /// The directory this action names, if it names one.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Add(path) | Self::Remove(path) => Some(path),
            Self::Clear => None,
        }
    }
}

/// What a workspace command changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mutation {
    /// What was asked for.
    action: Action,
    /// Whether saved configuration now says something different.
    saved_changed: bool,
    /// Whether this run now reaches something different.
    runtime_changed: bool,
    /// Whether the next launch could undo this on its own.
    launch_flag_can_restore: bool,
}

impl Mutation {
    /// What this action changed.
    #[must_use]
    pub const fn new(action: Action, saved_changed: bool, runtime_changed: bool) -> Self {
        Self {
            action,
            saved_changed,
            runtime_changed,
            launch_flag_can_restore: false,
        }
    }

    /// That a removed directory was named on the command line, so repeating the
    /// same launch would bring it back.
    #[must_use]
    pub const fn with_launch_flag_can_restore(mut self, can_restore: bool) -> Self {
        self.launch_flag_can_restore = can_restore;
        self
    }

    /// What was asked for.
    #[must_use]
    pub const fn action(&self) -> &Action {
        &self.action
    }

    /// Whether saved configuration now says something different.
    #[must_use]
    pub const fn saved_changed(&self) -> bool {
        self.saved_changed
    }

    /// Whether this run now reaches something different.
    #[must_use]
    pub const fn runtime_changed(&self) -> bool {
        self.runtime_changed
    }

    /// Whether the next launch could undo this on its own.
    #[must_use]
    pub const fn launch_flag_can_restore(&self) -> bool {
        self.launch_flag_can_restore
    }

    /// Whether anything changed at all.
    #[must_use]
    pub const fn changed(&self) -> bool {
        self.saved_changed || self.runtime_changed
    }
}

/// How far a workspace command got before it failed.
///
/// The three phases fail differently and only the last one is ambiguous:
/// staging failed before anything was written, committing failed with the
/// saved state possibly changed, and reconciling failed after the change was
/// made but before the runtime could confirm what the file now holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailurePhase {
    /// Working out what the session would reach afterwards.
    Stage,
    /// Writing that to the settings file.
    Commit,
    /// Reading back what the settings file now holds.
    Reconcile,
}

/// What the settings file turned out to hold, after a commit the runtime could not
/// confirm.
///
/// A commit that returns indeterminate has either happened or not, and the runtime
/// cannot ask the write again. So it reads the file and takes the answer only
/// if the file holds one of the two states it knows: what was intended, or
/// what was there before. Anything else is somebody or something else writing
/// the same file, and adopting it would mean this session reaching directories
/// nobody asked it to reach.
#[derive(Debug, Clone)]
pub enum Reconciliation {
    /// The change went through.
    Intended(WorkspaceAccess),
    /// The change did not.
    Previous(WorkspaceAccess),
    /// The file holds neither, so this session changes nothing.
    Unconfirmed,
}

/// What running a workspace command did.
#[derive(Debug, Clone)]
pub enum CommandOutcome {
    /// The command ran, and this is what the session reaches now.
    Applied {
        /// What the session reaches now.
        access: WorkspaceAccess,
        /// What changed.
        mutation: Mutation,
    },
    /// The commit could not be confirmed.
    Indeterminate(Reconciliation),
}

/// The directories a settings file saved, once they have been resolved.
///
/// The two lists are the same directories twice: what the runtime reaches, and the
/// spelling each was configured under. They are kept together because a
/// spelling with nothing behind it names nothing, and something reached whose
/// spelling was lost cannot be removed again by the person who added it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedDirectories {
    /// What each configured directory resolved to.
    pub identities: Vec<PathBuf>,
    /// The spelling each was configured under.
    pub sources: Vec<PathBuf>,
}

/// What a settings file turned out to say about the directories it saved.
///
/// A file that saved nothing and a file that saved nothing usable are not the
/// same answer: the first is somebody who never added a directory, and the
/// second is somebody whose settings the runtime will not act on until they are fixed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommittedDirectories {
    /// The file names directories this session cannot be given.
    Unusable,
    /// The file saved these, and nothing else.
    Saved(SavedDirectories),
}

impl CommittedDirectories {
    /// The directories saved, or none when the file cannot be acted on.
    #[must_use]
    fn saved(&self) -> Option<&SavedDirectories> {
        match self {
            Self::Unusable => None,
            Self::Saved(directories) => Some(directories),
        }
    }
}

/// The settings a command committed cannot be read back.
#[derive(Debug, thiserror::Error)]
pub enum CommittedError {
    /// The settings file names directories this session cannot be given.
    #[error("the saved additional directories are not directories a session can be given")]
    Unusable,
    /// A saved directory could not be resolved.
    #[error(transparent)]
    Access(#[from] AccessError),
}

/// What the session reaches once a command's change is on disk.
///
/// The saved directories are read back out of the file rather than assumed
/// from what was staged, because the file is what the next launch will read
/// and a commit that landed differently than intended has to be noticed here
/// rather than a week later. The command line's directories are carried over
/// from the staged session, since they were never in the file to be read back.
///
/// # Errors
///
/// [`CommittedError`] when the file names directories a session cannot be
/// given, or when one of them cannot be resolved.
pub async fn committed_access(
    identities: &DirectoryIdentities,
    primary: &WorkspaceRoot,
    staged: &WorkspaceAccess,
    committed: &CommittedDirectories,
) -> Result<WorkspaceAccess, CommittedError> {
    let saved = committed.saved().ok_or(CommittedError::Unusable)?;
    let command_line: Vec<PathBuf> = staged
        .command_line_directories()
        .into_iter()
        .map(Path::to_path_buf)
        .collect();

    Ok(WorkspaceAccess::load(
        identities,
        primary,
        &saved.sources,
        &command_line,
        staged.saved_is_suppressed(),
    )
    .await?)
}

/// Which saved state the settings file holds, after a commit the runtime cannot confirm.
///
/// A file the runtime will not act on is not evidence either way, so a session that
/// finds one changes nothing rather than guessing which of the two states it
/// was left in.
#[must_use]
pub fn reconcile(
    current: &WorkspaceAccess,
    intended: &WorkspaceAccess,
    committed: &CommittedDirectories,
) -> Reconciliation {
    let Some(saved) = committed.saved() else {
        return Reconciliation::Unconfirmed;
    };
    classify_durable_state(current, intended, &saved.identities)
}

/// Which of the two saved states the settings file turned out to hold.
///
/// `durable` is what the file holds now. It is compared against the saved
/// directories of each candidate rather than against the whole session,
/// because the command line's directories were never in the file and a session
/// launched with one would otherwise never match anything.
#[must_use]
pub fn classify_durable_state(
    current: &WorkspaceAccess,
    intended: &WorkspaceAccess,
    durable: &[PathBuf],
) -> Reconciliation {
    if saved_directories_are(intended, durable) {
        return Reconciliation::Intended(intended.clone());
    }
    if saved_directories_are(current, durable) {
        return Reconciliation::Previous(current.clone());
    }
    Reconciliation::Unconfirmed
}

/// Whether a session's saved directories are exactly these, in this order.
fn saved_directories_are(access: &WorkspaceAccess, durable: &[PathBuf]) -> bool {
    let saved = access.saved_directories();
    saved.len() == durable.len() && saved.iter().zip(durable).all(|(left, right)| *left == right.as_path())
}

/// The directory a staged removal takes away.
///
/// A removal is asked for by whatever the person typed, which may be a link, a
/// relative path, or a spelling that no longer resolves. What was actually
/// dropped is only knowable by comparing the two sessions, and that is the
/// spelling the settings file has to be told to remove.
#[must_use]
pub fn removed_path<'a>(current: &'a WorkspaceAccess, staged: &WorkspaceAccess) -> Option<&'a Path> {
    current
        .directories()
        .iter()
        .map(|entry| entry.path())
        .find(|path| !staged.directories().iter().any(|candidate| candidate.path() == *path))
}

/// Why a workspace command was refused, in the words a person is shown.
///
/// That error is the one raised when the arguments were never a workspace command at all, which
/// is not a workspace failure and cannot reach this type here: a caller that could not parse
/// its arguments has a parse error, not a refusal.
///
/// The copy lives in one place because the same refusal is shown three ways:
/// on a terminal, in a JSON line a script reads, and in a session notice. A
/// person who is told a directory is already the primary root in one of them
/// and told "workspace update failed" in another cannot tell whether they hit
/// the same wall twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceRefusal {
    /// The input is not a shape a directory can be named with.
    InvalidPath,
    /// Nothing exists at the path.
    PathNotFound,
    /// Something is there and it is not a directory.
    NotDirectory,
    /// The path names a directory the session does not carry.
    UnknownAdditionalDirectory,
    /// The path names the primary root, which is in scope already.
    PrimaryDirectory,
    /// The scope is full.
    TooManyDirectories,
    /// There is no home directory to keep saved settings under.
    HomeNotSet,
    /// The settings the change would be saved to cannot be reached.
    SettingsStoreUnavailable,
    /// The directory the runtime keeps its own state in cannot be trusted.
    SettingsPathUnsafe,
    /// Something else went wrong, with nothing to say a person can act on.
    Unexplained,
}

impl WorkspaceRefusal {
    /// What a person is told.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::InvalidPath => "path is invalid",
            Self::PathNotFound => "directory does not exist",
            Self::NotDirectory => "path is not a directory",
            Self::UnknownAdditionalDirectory => "directory is not configured as an additional workspace",
            Self::PrimaryDirectory => "the primary workspace cannot be added or removed",
            Self::TooManyDirectories => "additional directory limit reached",
            Self::HomeNotSet => "HOME is not set",
            Self::SettingsStoreUnavailable => "settings are unavailable",
            Self::SettingsPathUnsafe => "settings path is unsafe",
            Self::Unexplained => "workspace update failed",
        }
    }
}

impl std::fmt::Display for WorkspaceRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

impl From<&AccessError> for WorkspaceRefusal {
    fn from(error: &AccessError) -> Self {
        match error {
            AccessError::InvalidPath { .. } => Self::InvalidPath,
            AccessError::PathNotFound(_) => Self::PathNotFound,
            AccessError::NotDirectory(_) => Self::NotDirectory,
            AccessError::UnknownAdditionalDirectory(_) => Self::UnknownAdditionalDirectory,
            AccessError::PrimaryDirectory(_) => Self::PrimaryDirectory,
            AccessError::TooManyDirectories => Self::TooManyDirectories,
            AccessError::Root(_) | AccessError::Fs(_) => Self::Unexplained,
        }
    }
}

impl From<&CommittedError> for WorkspaceRefusal {
    fn from(error: &CommittedError) -> Self {
        match error {
            CommittedError::Unusable => Self::Unexplained,
            CommittedError::Access(access) => Self::from(access),
        }
    }
}

#[cfg(test)]
mod tests;
