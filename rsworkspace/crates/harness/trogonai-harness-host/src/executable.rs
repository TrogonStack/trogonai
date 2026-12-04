//! Where the running program's own executable is.

use std::path::{Path, PathBuf};

mod constants;
use constants::DELETED_MARKER;

/// Why the running executable could not be located.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExecutablePathError {
    /// The host cannot say where the running program came from.
    #[error("the running executable's path is not available")]
    NotFound,
    /// The path is longer than the host is able to report.
    #[error("the running executable's path is longer than the host can report")]
    TooLong,
}

/// Where this program is running from.
pub trait RunningExecutable: Send + Sync {
    /// The path the platform reports, verbatim.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutablePathError`] when the platform will not say, or says
    /// something the host cannot hold.
    fn reported_path(&self) -> Result<PathBuf, ExecutablePathError>;

    /// Where this program is, with the marker Linux leaves behind after the
    /// file has been replaced removed.
    ///
    /// Provided rather than left to each host because an upgrade is the thing
    /// that makes the marker appear: the runtime writes over its own binary, and a host
    /// that reported the marked path would send the next upgrade to a name
    /// nothing is filed under.
    ///
    /// # Errors
    ///
    /// Returns whatever [`RunningExecutable::reported_path`] returned.
    fn path(&self) -> Result<PathBuf, ExecutablePathError> {
        let reported = self.reported_path()?;
        if cfg!(target_os = "linux") {
            return Ok(without_deleted_marker(&reported));
        }
        Ok(reported)
    }
}

/// `path` without the marker Linux appends once the file behind it is gone.
#[must_use]
pub fn without_deleted_marker(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    match text.strip_suffix(DELETED_MARKER) {
        Some(rest) => PathBuf::from(rest),
        None => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests;
