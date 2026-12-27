use std::fs::{self, DirBuilder, File, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use trogon_sandbox_contract::DispatchAttemptId;

use crate::constants::{GONE_CHECK_INTERVAL, GONE_LIMIT, HOST_STATE_DIR, LEASES_DIR};
use crate::lease_dirs_error::LeaseDirsError;

/// One folder for each lease of this worker, named after its attempt.
///
/// A host locks the `state` folder inside for as long as it lives, and the kernel drops that lock with the process.
/// A folder is removed only by whoever can take the lock, so a folder that is gone proves that its host is.
#[derive(Debug, Clone)]
pub(crate) struct LeaseDirs(PathBuf);

impl LeaseDirs {
    /// `state_dir` is the worker's own folder, which the ledger's lock keeps to one worker.
    pub(crate) fn open(state_dir: &Path) -> Result<Self, LeaseDirsError> {
        let folder = state_dir.join(LEASES_DIR);
        make_private(&folder)?;
        // The hosts get this path from another working folder.
        Ok(Self(fs::canonicalize(folder)?))
    }

    /// Makes the folder of a new lease and returns the one its host gets.
    pub(crate) fn create(&self, attempt: &DispatchAttemptId) -> Result<PathBuf, LeaseDirsError> {
        let folder = self.0.join(attempt.as_str());
        DirBuilder::new().mode(0o700).create(&folder)?;
        let state = folder.join(HOST_STATE_DIR);
        DirBuilder::new().mode(0o700).create(&state)?;
        Ok(state)
    }

    /// Removes the folder of a lease once its host is gone. A folder that does not exist is no error.
    pub(crate) async fn remove(&self, attempt: &DispatchAttemptId) -> Result<(), LeaseDirsError> {
        self.remove_folder(self.0.join(attempt.as_str())).await
    }

    /// Removes the folders of leases the ledger does not know.
    pub(crate) async fn remove_others(&self, known: &[DispatchAttemptId]) -> Result<(), LeaseDirsError> {
        for entry in fs::read_dir(&self.0)? {
            let entry = entry?;
            let name = entry.file_name();
            if !known.iter().any(|attempt| name == attempt.as_str()) {
                self.remove_folder(entry.path()).await?;
            }
        }
        Ok(())
    }

    async fn remove_folder(&self, folder: PathBuf) -> Result<(), LeaseDirsError> {
        tokio::task::spawn_blocking(move || {
            wait_until_unlocked(&folder.join(HOST_STATE_DIR))?;
            match fs::remove_dir_all(&folder) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            }
        })
        .await?
    }
}

fn wait_until_unlocked(state: &Path) -> Result<(), LeaseDirsError> {
    let folder = match File::open(state) {
        Ok(folder) => folder,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let end = Instant::now() + GONE_LIMIT;
    loop {
        match folder.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if Instant::now() < end => std::thread::sleep(GONE_CHECK_INTERVAL),
            Err(TryLockError::WouldBlock) => return Err(LeaseDirsError::HostRuns),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

fn make_private(folder: &Path) -> Result<(), LeaseDirsError> {
    match DirBuilder::new().recursive(true).mode(0o700).create(folder) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => {}
    }
    let found = fs::symlink_metadata(folder)?;
    if !found.is_dir() || found.permissions().mode() & 0o077 != 0 {
        return Err(LeaseDirsError::NotPrivate);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
