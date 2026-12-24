//! Logging helpers that only report on configuration and never change it.
use std::path::Path;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Warns when a key file is readable by other users. Advisory only: it never
/// affects whether the key loads.
#[cfg(unix)]
pub(crate) fn warn_if_key_shared(path: &Path) {
    if let Ok(metadata) = std::fs::metadata(path)
        && metadata.permissions().mode() & 0o077 != 0
    {
        tracing::warn!(path = %path.display(), "checkpoint key is readable by other users; restrict it to mode 0600");
    }
}

#[cfg(not(unix))]
pub(crate) fn warn_if_key_shared(_path: &Path) {}
