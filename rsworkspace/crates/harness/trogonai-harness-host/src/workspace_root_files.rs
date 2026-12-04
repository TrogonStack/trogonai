//! Lexical workspace root for tool-target resolution.
//!
//! A Wasm guest does not read project files itself. Host tools do that, and
//! the host context service reads instruction files. Path resolution still has
//! to name the workspace location a tool call is about, so later instruction
//! selection can ask the host about that directory. The workspace root is a
//! directory. A path under it canonicalizes to itself so a tool can name it,
//! and metadata is only answered for the root.
//!
//! Reading, listing, and identifying entries are refused as unsupported rather
//! than answered as absent. A caller that cannot tell an empty directory from
//! one it was not allowed to read, such as skill discovery, must be told which
//! of the two it got, or it reports an inventory it never took as complete.

use std::path::{Path, PathBuf};

use crate::fs::{FileSystem, FsError, Metadata};
use async_trait::async_trait;
use trogonai_harness_types::FileIdentity;

/// A workspace root that exists as a directory and contains nothing else.
#[derive(Debug, Clone)]
pub struct WorkspaceRootFiles {
    root: PathBuf,
}

impl WorkspaceRootFiles {
    /// The workspace rooted at `root`.
    #[must_use]
    pub const fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

#[async_trait]
impl FileSystem for WorkspaceRootFiles {
    async fn read(&self, _path: &Path) -> Result<Vec<u8>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn write(&self, _path: &Path, _contents: &[u8]) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        if path == self.root {
            return Ok(Metadata {
                is_dir: true,
                is_file: false,
                len: 0,
                modified: None,
            });
        }
        Err(FsError::NotFound(path.to_path_buf()))
    }

    async fn read_dir(&self, _path: &Path) -> Result<Vec<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove_dir(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn create_dir_all(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn rename(&self, _from: &Path, _to: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        if path == self.root || path.starts_with(&self.root) {
            return Ok(path.to_path_buf());
        }
        Err(FsError::NotFound(path.to_path_buf()))
    }

    async fn read_link(&self, _path: &Path) -> Result<Option<PathBuf>, FsError> {
        Ok(None)
    }

    async fn entry_identity(&self, _path: &Path) -> Result<FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }
}
