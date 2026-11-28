//! Where the running program's own executable is.

use std::path::{Path, PathBuf};

/// The marker Linux leaves on `/proc/self/exe` once the file behind it is gone.
const DELETED_MARKER: &str = " (deleted)";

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
mod tests {
    use super::*;

    struct Reported(PathBuf);

    impl RunningExecutable for Reported {
        fn reported_path(&self) -> Result<PathBuf, ExecutablePathError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn a_binary_that_has_already_been_replaced_still_names_the_file_it_replaced() {
        assert_eq!(
            without_deleted_marker(Path::new("/usr/local/bin/trogonai (deleted)")),
            Path::new("/usr/local/bin/trogonai")
        );
    }

    #[test]
    fn a_path_carrying_no_marker_is_left_exactly_as_it_was_reported() {
        assert_eq!(
            without_deleted_marker(Path::new("/usr/local/bin/trogonai")),
            Path::new("/usr/local/bin/trogonai")
        );
        assert_eq!(
            Reported(PathBuf::from("/usr/local/bin/trogonai"))
                .path()
                .expect("a reported path"),
            Path::new("/usr/local/bin/trogonai")
        );
    }
}
