//! Directory acquisition coverage, separate from presentation limits.

use std::num::NonZeroUsize;
use std::path::PathBuf;

/// The maximum raw children retained by one directory acquisition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectoryEntryLimit(NonZeroUsize);

impl DirectoryEntryLimit {
    /// Establishes a nonempty retention budget.
    #[must_use]
    pub const fn new(limit: NonZeroUsize) -> Self {
        Self(limit)
    }

    /// The maximum retained child count.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0.get()
    }
}

/// Whether acquisition reached the end of a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryCoverage {
    /// Every immediate child was acquired.
    Complete,
    /// Additional immediate children were observed and omitted.
    Limited,
}

/// Immediate children retained under a raw acquisition limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryBatch {
    entries: Vec<PathBuf>,
    coverage: DirectoryCoverage,
}

impl DirectoryBatch {
    /// Records acquired children and whether more remained.
    #[must_use]
    pub const fn new(entries: Vec<PathBuf>, coverage: DirectoryCoverage) -> Self {
        Self { entries, coverage }
    }

    /// The retained immediate-child paths.
    #[must_use]
    pub fn entries(&self) -> &[PathBuf] {
        &self.entries
    }

    /// Releases the retained immediate-child paths to the caller.
    #[must_use]
    pub fn into_entries(self) -> Vec<PathBuf> {
        self.entries
    }

    /// Whether the acquisition reached the directory's end.
    #[must_use]
    pub const fn coverage(&self) -> DirectoryCoverage {
        self.coverage
    }
}

#[cfg(test)]
#[path = "directory_batch_tests.rs"]
mod tests;
