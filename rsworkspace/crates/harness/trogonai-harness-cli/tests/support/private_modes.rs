//! Fixture helpers that set permissions explicitly.
//!
//! The CLI refuses a profile directory or a settings file that group or others
//! can write. A plain `std::fs::create_dir_all` or `std::fs::write` takes its
//! mode from the process umask, so a fixture built with them is owner-only
//! under `022` and group-writable under `002`, the default on stock Ubuntu.
//! These helpers state the mode instead of inheriting it.
#![allow(dead_code)]

use std::io;
use std::path::Path;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

/// Creates `path` and any missing parents as owner-only directories, whatever
/// the umask is.
pub fn create_private_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    #[cfg(unix)]
    {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

/// Writes `contents` to `path` as an owner-only file, whatever the umask is.
pub fn write_private(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let path = path.as_ref();
    std::fs::write(path, contents)?;
    #[cfg(unix)]
    {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}
