use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
const NOFOLLOW: libc::c_int = libc::O_NOFOLLOW_ANY;
#[cfg(not(target_os = "macos"))]
const NOFOLLOW: libc::c_int = libc::O_NOFOLLOW;

pub(crate) struct WorkspaceDirectory {
    path: PathBuf,
    directory: File,
}

impl WorkspaceDirectory {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | NOFOLLOW)
            .open(path)?;
        Ok(Self {
            path: path.to_owned(),
            directory,
        })
    }

    pub(crate) fn lock_child(&self, path: &Path) -> io::Result<Self> {
        let name = path
            .file_name()
            .filter(|_| path.parent() == Some(self.path()))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "workspace must be a child of its granted parent",
                )
            })?;
        let name = CString::new(name.as_bytes())?;
        // Open relative to the pinned parent rather than following a fresh lookup of that parent.
        let fd = unsafe {
            libc::openat(
                self.directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // openat returned a new descriptor, which this File owns.
        let directory = unsafe { File::from_raw_fd(fd) };
        fs2::FileExt::try_lock_shared(&directory)?;
        self.verify_path()?;
        let opened = Self {
            path: path.to_owned(),
            directory,
        };
        opened.verify_path()?;
        Ok(opened)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn identity(&self) -> io::Result<(u64, u64)> {
        let metadata = self.directory.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }

    fn verify_path(&self) -> io::Result<()> {
        if Self::open(self.path())?.identity()? != self.identity()? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "workspace directory identity changed",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
