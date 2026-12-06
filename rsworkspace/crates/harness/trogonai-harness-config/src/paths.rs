//! Where a run looks for the files that configure it.

use std::path::{Path, PathBuf};

use trogonai_harness_host::{Environment, FileSystem, FsError, HomeDirectory, profile_home, selected_profile};
use trogonai_harness_types::Profile;

mod constants;
pub use constants::WORKSPACE_SETTINGS_FILE;

/// Why a set of paths could not be worked out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathsError {
    /// The workspace root was empty, so nothing can be resolved against it.
    #[error("the workspace root is empty")]
    InvalidWorkspaceRoot,
    /// The explicit profile root is unsafe.
    #[error(transparent)]
    InvalidProfile(#[from] trogonai_harness_host::InvalidProfileRootError),
}

/// The files and directories one run reads its configuration out of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPaths {
    /// The person's home directory, when the machine names one.
    home: Option<PathBuf>,
    /// Their profile under it, which is what actually holds the files.
    profile: Option<Profile>,
    /// The workspace this run is for.
    workspace_root: PathBuf,
}

impl ConfigPaths {
    /// The paths for a workspace, with the home directory the environment names.
    ///
    /// A machine that names no home is not an error: a run in a container with
    /// no `HOME` still has a workspace, and workspace settings are still read.
    ///
    /// # Errors
    ///
    /// [`PathsError::InvalidWorkspaceRoot`] when the workspace root is empty.
    pub fn discover(environment: &dyn Environment, workspace_root: impl AsRef<Path>) -> Result<Self, PathsError> {
        let home = profile_home(environment).map(HomeDirectory::into_path_buf);
        let profile = selected_profile(environment)?;
        Self::build_selected(home, profile, workspace_root.as_ref())
    }

    /// The paths for a workspace under a stated home directory.
    ///
    /// # Errors
    ///
    /// [`PathsError::InvalidWorkspaceRoot`] when the workspace root is empty.
    pub fn in_home(home: impl AsRef<Path>, workspace_root: impl AsRef<Path>) -> Result<Self, PathsError> {
        Self::build(Some(home.as_ref().to_path_buf()), workspace_root.as_ref())
    }

    /// The paths for a workspace on a machine with no home directory.
    ///
    /// # Errors
    ///
    /// [`PathsError::InvalidWorkspaceRoot`] when the workspace root is empty.
    pub fn without_home(workspace_root: impl AsRef<Path>) -> Result<Self, PathsError> {
        Self::build(None, workspace_root.as_ref())
    }

    /// Uses an explicitly selected profile while retaining the actual home separately.
    ///
    /// # Errors
    /// Returns an error when the workspace root is empty.
    pub fn with_profile(
        real_home: Option<PathBuf>,
        profile: Profile,
        workspace_root: impl AsRef<Path>,
    ) -> Result<Self, PathsError> {
        Self::build_selected(real_home, Some(profile), workspace_root.as_ref())
    }

    fn build(home: Option<PathBuf>, workspace_root: &Path) -> Result<Self, PathsError> {
        let profile = home.as_ref().map(Profile::in_home);
        Self::build_selected(home, profile, workspace_root)
    }

    fn build_selected(
        home: Option<PathBuf>,
        profile: Option<Profile>,
        workspace_root: &Path,
    ) -> Result<Self, PathsError> {
        if workspace_root.as_os_str().is_empty() {
            return Err(PathsError::InvalidWorkspaceRoot);
        }
        Ok(Self {
            profile,
            home,
            workspace_root: normalize_workspace_root(workspace_root).to_path_buf(),
        })
    }

    /// The home directory these paths were worked out from.
    #[must_use]
    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    /// The profile under that home directory.
    #[must_use]
    pub const fn profile(&self) -> Option<&Profile> {
        self.profile.as_ref()
    }

    /// The workspace this run is for.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// The workspace's own settings file, whether or not it is there.
    #[must_use]
    pub fn workspace_settings(&self) -> PathBuf {
        self.workspace_root.join(WORKSPACE_SETTINGS_FILE)
    }

    /// The settings file belonging to the person, when there is a home.
    #[must_use]
    pub fn user_settings(&self) -> Option<PathBuf> {
        self.profile.as_ref().map(Profile::settings)
    }

    /// The profile directory itself, when there is a home.
    #[must_use]
    pub fn profile_dir(&self) -> Option<&Path> {
        self.profile.as_ref().map(Profile::root)
    }

    /// Where saved sessions go, when there is a home.
    #[must_use]
    pub fn sessions_dir(&self) -> Option<PathBuf> {
        self.profile.as_ref().map(Profile::sessions_dir)
    }

    /// Makes the directories a run will write into.
    ///
    /// A machine with no home has nothing to make and succeeds, because the
    /// alternative is refusing to start a session that was never going to save
    /// one. The sessions directory is inside the profile directory, so making
    /// it makes both; both are asked for anyway, so that a profile directory
    /// exists even on a host whose sessions directory is somewhere else.
    ///
    /// # Errors
    ///
    /// [`FsError`] when a directory cannot be made, including when something
    /// that is not a directory is already using the name.
    pub async fn ensure_state_layout(&self, files: &dyn FileSystem) -> Result<(), FsError> {
        let Some(profile) = self.profile.as_ref() else {
            return Ok(());
        };
        files.create_dir_all(profile.root()).await?;
        files.create_dir_all(&profile.sessions_dir()).await
    }
}

/// The settings file belonging to whoever the environment says is running.
///
/// Separate from [`ConfigPaths`] because the callers that ask this have no
/// workspace: `trogonai-agent config` naming the file it is about to edit is not a session.
#[must_use]
pub fn user_settings_path(environment: &dyn Environment) -> Option<PathBuf> {
    selected_profile(environment)
        .ok()
        .flatten()
        .map(|profile| profile.settings())
}

/// A workspace root written with trailing separators names the same directory.
///
/// The root directory keeps its one separator, because trimming that one would
/// leave nothing. A path that is not valid UTF-8 is left exactly as it came,
/// since a separator cannot be trimmed off bytes that were never read.
fn normalize_workspace_root(root: &Path) -> &Path {
    let Some(text) = root.to_str() else {
        return root;
    };
    let trimmed = text.trim_end_matches('/');
    if trimmed.is_empty() {
        return Path::new("/");
    }
    Path::new(trimmed)
}

#[cfg(test)]
mod tests;
