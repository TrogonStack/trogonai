use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;

pub(crate) struct WorkspaceShare<'a> {
    path: &'a Path,
    directory: File,
}

impl<'a> WorkspaceShare<'a> {
    pub(crate) fn open(path: &'a Path, expected: (u64, u64)) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workspace path must be absolute",
            ));
        }
        let directory = open_directory(path)?;
        fs2::FileExt::try_lock_shared(&directory)?;
        if identity(&directory)? != expected {
            return Err(changed_directory());
        }
        let share = Self { path, directory };
        share.verify_path()?;
        Ok(share)
    }

    pub(crate) fn path(&self) -> &Path {
        self.path
    }

    pub(crate) fn verify_path(&self) -> io::Result<()> {
        if identity(&open_directory(self.path)?)? != identity(&self.directory)? {
            return Err(changed_directory());
        }
        Ok(())
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
        .open(path)
}

fn identity(directory: &File) -> io::Result<(u64, u64)> {
    let metadata = directory.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

fn changed_directory() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "workspace directory identity changed")
}

#[cfg(test)]
mod tests;
