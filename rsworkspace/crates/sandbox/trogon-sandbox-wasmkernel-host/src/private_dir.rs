use std::fs::{self, DirBuilder, File, TryLockError};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};

use rustix::fs::Mode;
use rustix::process::{geteuid, umask};

use crate::private_dir_error::PrivateDirError;

/// A folder of this account that no other account can write to. The kernel's compiled code is loaded from such a
/// folder and run, and saved states hold a guest's memory.
#[derive(Debug, Clone)]
pub(crate) struct PrivateDir(PathBuf);

impl PrivateDir {
    /// Makes the folder when it is missing. Its parent must exist.
    pub(crate) fn open(path: &Path) -> Result<Self, PrivateDirError> {
        let io = |source| PrivateDirError::Io {
            path: path.to_path_buf(),
            source,
        };
        if let Err(e) = DirBuilder::new().mode(0o700).create(path)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(io(e));
        }
        let found = fs::symlink_metadata(path).map_err(io)?;
        if !found.is_dir() {
            return Err(PrivateDirError::NotADirectory(path.to_path_buf()));
        }
        if found.uid() != geteuid().as_raw() || found.mode() & 0o022 != 0 {
            return Err(PrivateDirError::Shared(path.to_path_buf()));
        }
        fs::canonicalize(path).map(Self).map_err(io)
    }

    /// Keeps other hosts out while the returned file is open. The kernel drops the lock when this process ends however
    /// it ends, so whoever can take it knows that no host uses the folder any more.
    pub(crate) fn lock(&self) -> Result<File, PrivateDirError> {
        let io = |source| PrivateDirError::Io {
            path: self.0.clone(),
            source,
        };
        let folder = File::open(&self.0).map_err(io)?;
        match folder.try_lock() {
            Ok(()) => Ok(folder),
            Err(TryLockError::WouldBlock) => Err(PrivateDirError::InUse(self.0.clone())),
            Err(TryLockError::Error(e)) => Err(io(e)),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

/// wasmkernel writes snapshots with the default mode, and they hold a guest's memory.
pub(crate) fn deny_others_new_files() {
    umask(Mode::RWXG | Mode::RWXO);
}

#[cfg(test)]
mod tests;
