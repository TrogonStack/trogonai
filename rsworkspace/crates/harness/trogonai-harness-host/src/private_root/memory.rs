//! A [`PrivateRoots`] seam over directories a test already holds in memory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{PrivateRoots, PrivateStateError};
use crate::private_state::{HostFailureError, PrivateDirHandle};

/// A fixed table of absolute paths to the roots a test wants opened at them.
#[derive(Default)]
pub struct MemoryPrivateRoots {
    roots: BTreeMap<PathBuf, Arc<dyn PrivateDirHandle>>,
}

impl std::fmt::Debug for MemoryPrivateRoots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryPrivateRoots")
            .field("paths", &self.roots.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl MemoryPrivateRoots {
    /// A root table with nothing in it.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `dir` as the root a test wants found at `path`.
    #[must_use]
    pub fn with_root(mut self, path: impl Into<PathBuf>, dir: Arc<dyn PrivateDirHandle>) -> Self {
        self.roots.insert(path.into(), dir);
        self
    }
}

impl PrivateRoots for MemoryPrivateRoots {
    fn open_dir(&self, path: &Path) -> Result<Arc<dyn PrivateDirHandle>, PrivateStateError> {
        if !path.is_absolute() {
            return Err(PrivateStateError::NotAbsolute(path.to_path_buf()));
        }
        self.roots
            .get(path)
            .cloned()
            .ok_or(PrivateStateError::Host(HostFailureError::NotFound))
    }
}

#[cfg(test)]
mod tests;
