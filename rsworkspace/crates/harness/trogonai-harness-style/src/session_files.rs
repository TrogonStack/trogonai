//! The files a style keeps beside one session's own records.

mod constants;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use constants::{TRANSCRIPT_FILE, TRANSCRIPT_LOG_FILE};

/// Where one session's transcript and its call log live.
///
/// Both sit in the session's own directory, so they belong to the session
/// rather than to the workspace the agent works in, and their paths stay the
/// same for the life of the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFiles {
    transcript: PathBuf,
    log: PathBuf,
}

impl SessionFiles {
    /// The files kept inside `directory`, the session's own directory.
    #[must_use]
    pub fn in_directory(directory: &Path) -> Self {
        Self {
            transcript: directory.join(TRANSCRIPT_FILE),
            log: directory.join(TRANSCRIPT_LOG_FILE),
        }
    }

    /// The conversation so far, as JSON.
    #[must_use]
    pub fn transcript(&self) -> &Path {
        &self.transcript
    }

    /// One line per model call.
    #[must_use]
    pub fn log(&self) -> &Path {
        &self.log
    }
}
