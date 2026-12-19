//! A supervisor may reserve one marker path in a private, per-instance directory.
use std::{
    fs::{self, File},
    io::{ErrorKind, Write},
    path::PathBuf,
};

use anyhow::{Result, ensure};

const READY: &[u8] = b"ready\n";

pub(super) fn clear_stale(path: Option<PathBuf>) -> Result<Option<PathBuf>> {
    let Some(path) = path else { return Ok(None) };
    ensure!(path.is_absolute(), "Scheduler readiness path must be absolute");
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                meta.is_file() && (meta.len() == 0 || (meta.len() == READY.len() as u64 && fs::read(&path)? == READY)),
                "unexpected Scheduler readiness file"
            );
            fs::remove_file(&path)?;
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Some(path))
}

pub(super) struct Marker {
    path: PathBuf,
    _lock: File,
}

impl Marker {
    pub(super) fn publish(path: PathBuf) -> Result<Self> {
        let mut file = File::create_new(&path)?;
        file.try_lock()?;
        file.write_all(READY)?;
        Ok(Self { path, _lock: file })
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.path) {
            tracing::error!(%error, "could not clear Scheduler readiness");
        }
    }
}
