//! The trace log file.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use trogonai_harness_host::TraceSink;
use trogonai_harness_host::trace::LogRotation;

/// A trace destination that appends to a file, one line per call.
///
/// Together with [`LogRotation`] this is `debug_trace.appendLineToFile`, `ensureParentDir`, `makeAbsolutePath` and `rotateIfTooLarge`. That is reproduced, not fixed, because a log truncated mid-session loses the lines a person is reading it for.
///
/// Each line is appended under an exclusive lock on the file, so two processes
/// tracing to the same log interleave whole lines rather than fragments.
#[derive(Debug)]
pub struct FileTraceSink {
    path: PathBuf,
}

impl FileTraceSink {
    /// Opens the log at `path`, creating the directories above it and starting
    /// it over if it has outgrown `rotation`.
    ///
    /// # Errors
    ///
    /// Returns the platform's error when the directories cannot be created or
    /// the log cannot be opened. Failing here rather than at the first line is
    /// deliberate: a caller can still fall back to another destination, whereas
    /// [`TraceSink::write_line`] has nowhere to report to.
    pub fn open(path: impl Into<PathBuf>, rotation: LogRotation) -> io::Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let existing = fs::metadata(&path).map(|metadata| metadata.len()).ok();
        let start_over = existing.is_some_and(|size| rotation.should_rotate(size));
        fs::OpenOptions::new().create(true).append(true).open(&path)?;
        if start_over {
            fs::File::create(&path)?;
        }
        Ok(Self { path })
    }

    /// # Errors
    ///
    /// As [`FileTraceSink::open`].
    pub fn create(path: impl Into<PathBuf>) -> io::Result<Self> {
        Self::open(path, LogRotation::default())
    }

    /// The log this sink writes to.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn append(&self, line: &str) -> io::Result<()> {
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
        file.lock()?;
        file.write_all(line.as_bytes())
    }
}

impl TraceSink for FileTraceSink {
    fn write_line(&self, line: &str) {
        let _ = self.append(line);
    }
}

#[cfg(test)]
mod tests;
