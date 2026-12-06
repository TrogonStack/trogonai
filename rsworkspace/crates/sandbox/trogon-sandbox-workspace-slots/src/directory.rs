use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, ErrorKind},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::SlotError;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub(crate) struct DirectoryIdentity {
    device: u64,
    inode: u64,
}

impl DirectoryIdentity {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

pub(crate) fn create_private(path: &Path) -> Result<(), SlotError> {
    DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

pub(crate) fn ensure_private(path: &Path) -> Result<(), SlotError> {
    match create_private(path) {
        Ok(()) => Ok(()),
        Err(SlotError::Io(error)) if error.kind() == ErrorKind::AlreadyExists => {
            PrivateDirectory::open(path)?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(crate) struct PrivateDirectory {
    path: PathBuf,
    file: File,
    identity: DirectoryIdentity,
}

impl PrivateDirectory {
    pub(crate) fn open(path: &Path) -> Result<Self, SlotError> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        let metadata = file.metadata()?;
        if !private_owner(&metadata) {
            return Err(SlotError::UntrustedPath(path.to_path_buf()));
        }
        let directory = Self {
            path: path.to_path_buf(),
            file,
            identity: DirectoryIdentity::from_metadata(&metadata),
        };
        directory.check_identity()?;
        Ok(directory)
    }

    pub(crate) fn try_lock(&self) -> Result<(), SlotError> {
        nonblocking_lock(&self.file)?;
        self.check_identity()
    }

    pub(crate) fn check_identity(&self) -> Result<(), SlotError> {
        let metadata = fs::symlink_metadata(&self.path)?;
        if !metadata.is_dir() || DirectoryIdentity::from_metadata(&metadata) != self.identity {
            return Err(SlotError::DirectoryChanged(self.path.clone()));
        }
        Ok(())
    }

    pub(crate) fn identity(&self) -> DirectoryIdentity {
        self.identity
    }

    pub(crate) fn require(&self, expected: DirectoryIdentity) -> Result<(), SlotError> {
        if self.identity != expected {
            return Err(SlotError::DirectoryChanged(self.path.clone()));
        }
        Ok(())
    }

    pub(crate) fn sync(&self) -> Result<(), SlotError> {
        self.file.sync_all()?;
        Ok(())
    }

    pub(crate) fn clear(&self) -> Result<(), SlotError> {
        self.check_identity()?;
        for entry in self.path.read_dir()? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        self.sync()
    }
}

pub(crate) fn private_owner(metadata: &fs::Metadata) -> bool {
    let owner = unsafe { libc::geteuid() };
    metadata.uid() == owner && metadata.mode() & 0o077 == 0
}

pub(crate) fn open_lock(path: &Path) -> Result<File, SlotError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || !private_owner(&metadata) {
        return Err(SlotError::UntrustedPath(path.to_path_buf()));
    }
    Ok(file)
}

/// A child forked by another thread holds a copy of every open descriptor until it execs, so a
/// lock that was just released can still look held for that instant. Only a conflict that
/// outlasts this grace period means a real holder.
const LOCK_GRACE: Duration = Duration::from_millis(500);
const LOCK_RETRY: Duration = Duration::from_millis(5);

pub(crate) fn nonblocking_lock(file: &File) -> Result<(), SlotError> {
    let deadline = Instant::now() + LOCK_GRACE;
    loop {
        match FileExt::try_lock_exclusive(file) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(SlotError::Busy);
                }
                thread::sleep(LOCK_RETRY);
            }
            Err(error) => return Err(error.into()),
        }
    }
}
