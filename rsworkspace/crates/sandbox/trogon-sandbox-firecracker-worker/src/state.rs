use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use crate::error::ProviderError;

/// An exclusive claim on a directory this worker alone may write, held for the worker's life.
pub(crate) struct DirectoryLock {
    _file: File,
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        if let Err(error) = fs2::FileExt::unlock(&self._file) {
            tracing::warn!(%error, "releasing a worker directory lock failed");
        }
    }
}

impl DirectoryLock {
    pub(crate) async fn acquire(dir: &Path) -> Result<Self, ProviderError> {
        let fail = |error| ProviderError::Launch(format!("locking worker directory {}: {error}", dir.display()));
        tokio::fs::create_dir_all(dir).await.map_err(fail)?;
        let directory = tokio::fs::canonicalize(dir).await.map_err(fail)?;
        let name = directory
            .file_name()
            .ok_or_else(|| ProviderError::Launch("a worker directory cannot be a filesystem root".into()))?;
        let mut lock_name = OsString::from(".");
        lock_name.push(name);
        lock_name.push(".sandbox-fc.lock");
        let lock_path = directory
            .parent()
            .ok_or_else(|| ProviderError::Launch("a worker directory cannot be a filesystem root".into()))?
            .join(lock_name);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(lock_path)
            .map_err(fail)?;
        fs2::FileExt::try_lock_exclusive(&file).map_err(|error| {
            ProviderError::Launch(format!(
                "worker directory {} is already owned or cannot be locked: {error}",
                directory.display()
            ))
        })?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests;
