use std::path::{Path, PathBuf};

use async_trait::async_trait;
use trogonai_harness_host::{
    DirectoryBatch, DirectoryEntryLimit, FileReadLimit, FileSystem, FsError, Metadata,
};
use trogonai_harness_host_native::NativeFileSystem;
use trogonai_harness_types::FileIdentity;

pub(crate) struct ReadOnlyFiles {
    root: PathBuf,
    inner: NativeFileSystem,
}

impl ReadOnlyFiles {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            inner: NativeFileSystem::new(),
        }
    }

    fn checked(&self, path: &Path) -> Result<PathBuf, FsError> {
        let canonical = std::fs::canonicalize(path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => FsError::NotFound(path.to_path_buf()),
            std::io::ErrorKind::PermissionDenied => FsError::PermissionDenied(path.to_path_buf()),
            _ => FsError::Other {
                path: path.to_path_buf(),
                message: error.to_string(),
            },
        })?;
        if !canonical.starts_with(&self.root) {
            return Err(FsError::PermissionDenied(path.to_path_buf()));
        }
        Ok(canonical)
    }

    fn checked_entry(&self, path: &Path) -> Result<PathBuf, FsError> {
        if path == self.root {
            return Ok(self.root.clone());
        }
        let parent = path
            .parent()
            .ok_or_else(|| FsError::PermissionDenied(path.to_path_buf()))?;
        let name = path
            .file_name()
            .ok_or_else(|| FsError::PermissionDenied(path.to_path_buf()))?;
        Ok(self.checked(parent)?.join(name))
    }
}

#[async_trait]
impl FileSystem for ReadOnlyFiles {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.inner.read(&self.checked(path)?).await
    }
    async fn read_prefix(&self, path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        self.inner.read_prefix(&self.checked(path)?, limit).await
    }
    async fn read_prefix_bounded(
        &self,
        path: &Path,
        limit: FileReadLimit,
    ) -> Result<Vec<u8>, FsError> {
        self.inner
            .read_prefix_bounded(&self.checked(path)?, limit)
            .await
    }
    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        self.inner
            .read_range(&self.checked(path)?, offset, len)
            .await
    }
    async fn read_range_bounded(
        &self,
        path: &Path,
        offset: u64,
        limit: FileReadLimit,
    ) -> Result<Vec<u8>, FsError> {
        self.inner
            .read_range_bounded(&self.checked(path)?, offset, limit)
            .await
    }
    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.inner.metadata(&self.checked(path)?).await
    }
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.inner.read_dir(&self.checked(path)?).await
    }
    async fn read_dir_bounded(
        &self,
        path: &Path,
        limit: DirectoryEntryLimit,
    ) -> Result<DirectoryBatch, FsError> {
        self.inner
            .read_dir_bounded(&self.checked(path)?, limit)
            .await
    }
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.checked(path)
    }
    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.inner.read_link(&self.checked_entry(path)?).await
    }
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.inner.entry_identity(&self.checked_entry(path)?).await
    }
    async fn write(&self, path: &Path, _contents: &[u8]) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn append(&self, path: &Path, _contents: &[u8]) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn rename(&self, from: &Path, _to: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(from.to_path_buf()))
    }
    async fn copy_permissions(&self, from: &Path, _to: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(from.to_path_buf()))
    }
}
