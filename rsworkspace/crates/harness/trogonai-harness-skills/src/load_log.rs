//! The skill files a run loaded, kept for its provenance record.

use std::sync::{Arc, Mutex, PoisonError};

use crate::invocation::LoadedSkillFile;

/// Every distinct skill file a run's loads read, in the order first read.
///
/// One log is shared by every skill tool a launch composed and by the run that
/// reports it, the same way [`crate::SharedSymlinkAuthorities`] is, so a load
/// through any of them lands in the one record. A file read again unchanged is
/// recorded once; a file that changed between reads is recorded at each
/// revision, because that change is what the record exists to show.
#[derive(Debug, Clone, Default)]
pub struct SkillLoadLog {
    loaded: Arc<Mutex<Vec<LoadedSkillFile>>>,
}

impl SkillLoadLog {
    /// Records one file a load read.
    pub fn record(&self, file: &LoadedSkillFile) {
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if !loaded.contains(file) {
            loaded.push(file.clone());
        }
    }

    /// The files recorded so far.
    #[must_use]
    pub fn loaded(&self) -> Vec<LoadedSkillFile> {
        self.loaded.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[cfg(test)]
mod tests;
