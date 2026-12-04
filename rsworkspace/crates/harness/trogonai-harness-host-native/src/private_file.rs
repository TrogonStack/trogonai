//! Writing an owner-only file with the platform's own permission bits.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use async_trait::async_trait;
use trogonai_harness_host::private_file::{PrivateFileError, PrivateFiles};

mod constants;
use constants::PRIVATE_FILE_MODE;

/// Writes private files through the platform's own filesystem.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativePrivateFiles;

impl NativePrivateFiles {
    /// A private-file writer that reaches the platform directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl PrivateFiles for NativePrivateFiles {
    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), PrivateFileError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(PRIVATE_FILE_MODE)
            .open(path)
            .map_err(|error| PrivateFileError::Failed(error.to_string()))?;
        file.write_all(bytes)
            .map_err(|error| PrivateFileError::Failed(error.to_string()))?;
        file.sync_all()
            .map_err(|error| PrivateFileError::Failed(error.to_string()))
    }

    async fn create_exclusive(&self, path: &Path, bytes: &[u8]) -> Result<(), PrivateFileError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE_FILE_MODE)
            .open(path)
            .map_err(|error| PrivateFileError::Failed(error.to_string()))?;
        let written = file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| PrivateFileError::Failed(error.to_string()));
        if written.is_err() {
            let _ = std::fs::remove_file(path);
        }
        written
    }
}

#[cfg(test)]
mod tests;
