//! The directory every workspace-scoped path is judged against.

use std::fmt;
use std::path::{Path, PathBuf};

use trogonai_harness_types::path;

/// Why a directory cannot serve as a workspace root.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceRootError {
    /// No root was configured.
    #[error("no workspace root is available")]
    Unavailable,
    /// A relative root cannot bound anything, because what it bounds depends on
    /// the process working directory at the moment of the check.
    #[error("workspace root is not absolute: {0}")]
    NotAbsolute(PathBuf),
}

/// An absolute, normalized directory that bounds workspace-scoped paths.
///
/// Existence is deliberately not checked here. A root that is deleted after
/// construction would make the check a lie either way, so the filesystem
/// question is asked where it is used rather than cached in the type.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkspaceRoot(PathBuf);

impl WorkspaceRoot {
    /// The root every path is inside, used when resolving a directory that is not
    /// there and so has no workspace of its own to be bounded by.
    #[must_use]
    pub fn filesystem_root() -> Self {
        #[expect(
            clippy::expect_used,
            reason = "the harness runs on Unix and wasm32, where `/` is absolute and already normalized"
        )]
        Self::new(Path::new("/")).expect("the filesystem root is absolute")
    }

    /// Validates and normalizes a root.
    ///
    /// Normalization keeps equivalent workspace roots under one identity.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceRootError`] when the path is empty or relative.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, WorkspaceRootError> {
        let path = path.into();
        if path.as_os_str().is_empty() {
            return Err(WorkspaceRootError::Unavailable);
        }
        if !path::is_absolute(&path) {
            return Err(WorkspaceRootError::NotAbsolute(path));
        }
        Ok(Self(path::normalize(&path)))
    }

    /// The root as a path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// The root as a path, consuming the wrapper.
    #[must_use]
    pub fn into_path(self) -> PathBuf {
        self.0
    }

    /// Whether `candidate` is the root or sits beneath it.
    ///
    /// The candidate must already be resolved. Handing this a path the disk has
    /// not spoken for compares two names, which is not the question.
    #[must_use]
    pub fn contains(&self, candidate: &Path) -> bool {
        path::path_inside(&self.0, candidate)
    }

    /// Anchors a relative path on the root and normalizes the result.
    ///
    /// An absolute argument replaces the root outright, so the answer still has
    /// to go through [`WorkspaceRoot::contains`] before it is trusted.
    #[must_use]
    pub fn join(&self, relative: impl AsRef<Path>) -> PathBuf {
        path::resolve_against(&self.0, relative.as_ref())
    }

    /// `absolute` expressed relative to the root, or unchanged when it is outside.
    ///
    /// Mirrors `workspaceRelativePath`, which falls back to the absolute path
    /// rather than emitting a chain of `..` out of the workspace.
    #[must_use]
    pub fn relativize<'a>(&self, absolute: &'a Path) -> &'a Path {
        if !self.contains(absolute) {
            return absolute;
        }
        absolute.strip_prefix(&self.0).unwrap_or(absolute)
    }
}

impl fmt::Display for WorkspaceRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.display())
    }
}

#[cfg(test)]
mod tests;
