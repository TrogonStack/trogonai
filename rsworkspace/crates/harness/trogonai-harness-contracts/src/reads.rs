//! What the session has read, and how completely.
//!
//! Lives beside the mutation contract because that is what it is for: a
//! record here is what a later overwrite is checked against, and the tool that
//! writes it and the dispatch that carries it are in different crates.
//!
//! A tool that overwrites a file needs to know the model read the file it is
//! about to replace, and read all of it. Reading half a file and writing a whole
//! one deletes the half nobody looked at, so this records both the digest of
//! what was on disk and how much of it reached the model.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use trogonai_harness_types::{ContentHash, ReadCoverage};

/// What a file looked like the last time the session read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRecord {
    /// When the host said it was last modified, if the host tracks that.
    pub modified: Option<SystemTime>,
    /// The digest of what was read.
    pub content_hash: ContentHash,
    /// How much of the file the digest and the model view covered.
    pub coverage: ReadCoverage,
}

/// The files this session has read.
///
/// Scoped to a session: a file read in one conversation says nothing about what
/// the model in another one has seen.
#[derive(Debug, Default)]
pub struct ReadTracker {
    entries: HashMap<PathBuf, ReadRecord>,
}

impl ReadTracker {
    /// A tracker that has seen nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a read, replacing whatever the session knew about the path.
    ///
    /// The newest read is the only one that matters, because it is the one the
    /// model is working from.
    pub fn record(&mut self, path: impl Into<PathBuf>, record: ReadRecord) {
        self.entries.insert(path.into(), record);
    }

    /// What the session knows about a path, if it read it.
    #[must_use]
    pub fn lookup(&self, path: impl AsRef<Path>) -> Option<&ReadRecord> {
        self.entries.get(path.as_ref())
    }

    /// How many distinct files the session has read.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the session has read nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests;
