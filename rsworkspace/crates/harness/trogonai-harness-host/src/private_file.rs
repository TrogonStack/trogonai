//! Writing one file only its owner can read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;

/// Why a private file could not be written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrivateFileError {
    /// This host cannot create a file with restricted permissions.
    #[error("this host cannot write an owner-only file")]
    Unsupported,
    /// The file could not be created, written or synced.
    #[error("the private file could not be written: {0}")]
    Failed(String),
}

/// Something that can write a file only its own account can read.
#[async_trait]
pub trait PrivateFiles: Send + Sync {
    /// Creates or truncates `path`, mode `0600`, writes `bytes`, and syncs.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateFileError::Unsupported`] on a host with no notion of
    /// owner-only files, and [`PrivateFileError::Failed`] when this host has
    /// one and still could not write this file.
    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), PrivateFileError>;

    /// Creates `path`, mode `0600`, only if it does not already exist, writes
    /// `bytes`, and syncs; if the write or the sync fails, best-effort
    /// deletes the file this call just created.
    ///
    /// That is a different guarantee from [`PrivateFiles::write`]: this one refuses to clobber
    /// a file that is already there, which `write` always does.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateFileError::Unsupported`] on a host with no notion of
    /// owner-only files. The default implementation always returns that,
    /// since a host with nothing to restrict has nothing to create
    /// exclusively either; a host that implements [`PrivateFiles::write`]
    /// overrides this too. Returns [`PrivateFileError::Failed`] when `path`
    /// already exists, or when this host has one and still could not create,
    /// write or sync this file.
    async fn create_exclusive(&self, _path: &Path, _bytes: &[u8]) -> Result<(), PrivateFileError> {
        Err(PrivateFileError::Unsupported)
    }
}

/// A private-file seam for hosts with nothing to restrict.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPrivateFiles;

#[async_trait]
impl PrivateFiles for NoPrivateFiles {
    async fn write(&self, _path: &Path, _bytes: &[u8]) -> Result<(), PrivateFileError> {
        Err(PrivateFileError::Unsupported)
    }
}

/// A private-file seam that keeps every write in memory, for tests.
///
/// Every accepted write replaces whatever was there before, matching the one
/// behavior `PrivateFiles::write` has: `truncate` is always `true`.
#[derive(Debug, Default)]
pub struct MemoryPrivateFiles {
    written: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
}

impl MemoryPrivateFiles {
    /// A private-file seam with nothing written to it yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What was last written to `path`, if anything was.
    #[must_use]
    pub fn written(&self, path: &Path) -> Option<Vec<u8>> {
        self.written
            .lock()
            .expect("private file store poisoned")
            .get(path)
            .cloned()
    }
}

#[async_trait]
impl PrivateFiles for MemoryPrivateFiles {
    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), PrivateFileError> {
        self.written
            .lock()
            .expect("private file store poisoned")
            .insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    async fn create_exclusive(&self, path: &Path, bytes: &[u8]) -> Result<(), PrivateFileError> {
        let mut written = self.written.lock().expect("private file store poisoned");
        if written.contains_key(path) {
            return Err(PrivateFileError::Failed(format!("{} already exists", path.display())));
        }
        written.insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_memory_private_file_store_reports_back_what_was_written() {
        let store = MemoryPrivateFiles::new();
        let path = Path::new("/var/lib/trogonai/backend.config");
        assert_eq!(None, store.written(path));

        futures_executor::block_on(store.write(path, b"first")).expect("writes");
        assert_eq!(Some(b"first".to_vec()), store.written(path));

        futures_executor::block_on(store.write(path, b"second")).expect("writes");
        assert_eq!(Some(b"second".to_vec()), store.written(path));
    }

    #[test]
    fn a_host_with_nothing_to_restrict_says_so_rather_than_failing_obscurely() {
        let written =
            futures_executor::block_on(NoPrivateFiles.write(Path::new("/tmp/trogonai-backend.config"), b"{}"));
        assert_eq!(written.err(), Some(PrivateFileError::Unsupported));
    }

    #[test]
    fn a_host_with_nothing_to_restrict_refuses_an_exclusive_create_too() {
        let created = futures_executor::block_on(
            NoPrivateFiles.create_exclusive(Path::new("/tmp/trogonai-backend.config"), b"{}"),
        );
        assert_eq!(created.err(), Some(PrivateFileError::Unsupported));
    }

    #[test]
    fn an_exclusive_create_succeeds_only_when_nothing_is_there_yet() {
        let store = MemoryPrivateFiles::new();
        let path = Path::new("/run/trogonai/bootstrap");

        futures_executor::block_on(store.create_exclusive(path, b"first")).expect("nothing was there yet");
        assert_eq!(Some(b"first".to_vec()), store.written(path));

        let second = futures_executor::block_on(store.create_exclusive(path, b"second"));
        assert!(second.is_err(), "a file already at that path is not clobbered");
        assert_eq!(Some(b"first".to_vec()), store.written(path));
    }
}
