use std::fs::File;
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
use rustix::fs::{Mode, OFlags, open};

use crate::ArtifactError;

#[cfg(all(test, any(target_os = "linux", target_vendor = "apple")))]
mod tests;

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
fn open_artifact(path: &Path) -> std::io::Result<File> {
    // A named pipe can block during open, before its file type is known.
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(open(path, flags, Mode::empty())?.into())
}

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
fn open_artifact(path: &Path) -> std::io::Result<File> {
    File::open(path)
}

pub fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, ArtifactError> {
    read_file(open_artifact(path)?, path, limit)
}

pub(crate) fn read_private(path: &Path, limit: u64) -> Result<Vec<u8>, ArtifactError> {
    let file = open_artifact(path)?;
    #[cfg(unix)]
    {
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(ArtifactError::Artifact(path.into()));
        }
    }
    read_file(file, path, limit)
}

fn read_file(f: File, path: &Path, limit: u64) -> Result<Vec<u8>, ArtifactError> {
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(ArtifactError::Artifact(path.into()));
    }
    let mut bytes = Vec::new();
    f.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(ArtifactError::Artifact(path.into()));
    }
    Ok(bytes)
}
