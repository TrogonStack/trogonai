//! A [`PrivateRoots`] seam over directories a test already holds in memory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{PrivateRoots, PrivateStateError};
use crate::private_state::{HostFailure, PrivateDirHandle};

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
            .ok_or(PrivateStateError::Host(HostFailure::NotFound))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::private_state::memory::MemoryPrivateDir;

    #[test]
    fn a_path_nothing_was_registered_under_is_not_found() {
        let roots = MemoryPrivateRoots::new();

        let error = roots
            .open_dir(Path::new("/Users/fake"))
            .err()
            .expect("nothing was registered at this path");

        assert_eq!(error, PrivateStateError::Host(HostFailure::NotFound));
    }

    #[test]
    fn a_relative_path_is_refused_before_the_table_is_consulted() {
        let roots = MemoryPrivateRoots::new();

        let error = roots
            .open_dir(Path::new("relative"))
            .err()
            .expect("only an absolute path names a root");

        assert_eq!(error, PrivateStateError::NotAbsolute(PathBuf::from("relative")));
    }

    #[test]
    fn a_registered_path_opens_the_root_it_was_given() {
        let home = MemoryPrivateDir::new();
        home.put_file("marker", &b"here"[..], crate::private_state::Mode::PRIVATE_FILE);
        let roots = MemoryPrivateRoots::new().with_root("/Users/fake", Arc::clone(&home) as Arc<dyn PrivateDirHandle>);

        let opened = roots
            .open_dir(Path::new("/Users/fake"))
            .expect("the root registered at this path");

        assert_eq!(
            futures_executor::block_on(opened.stat())
                .expect("the root's own stat")
                .kind,
            crate::private_state::FileKind::Directory,
        );
    }
}
