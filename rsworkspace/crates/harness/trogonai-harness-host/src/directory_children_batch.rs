//! Raw acquisition coverage for names and kinds from held directories.

use crate::{ChildEntry, DirectoryCoverage};

/// Addressable child names retained under a raw directory acquisition limit.
///
/// Opaque names spend the raw allowance while remaining outside the text
/// projection. The raw count therefore cannot be inferred from the entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryChildrenBatch {
    entries: Vec<ChildEntry>,
    raw_retained: usize,
    coverage: DirectoryCoverage,
}

impl DirectoryChildrenBatch {
    /// Records projected entries and retained raw names, excluding lookahead.
    #[must_use]
    pub const fn new(entries: Vec<ChildEntry>, raw_retained: usize, coverage: DirectoryCoverage) -> Self {
        Self {
            entries,
            raw_retained,
            coverage,
        }
    }

    /// The retained names addressable by text callers.
    #[must_use]
    pub fn entries(&self) -> &[ChildEntry] {
        &self.entries
    }

    /// Releases the projected entries to the caller.
    #[must_use]
    pub fn into_entries(self) -> Vec<ChildEntry> {
        self.entries
    }

    /// Raw names retained, including opaque names and excluding lookahead.
    #[must_use]
    pub const fn raw_entries(&self) -> usize {
        self.raw_retained
    }

    /// Whether the held directory's acquisition reached its end.
    #[must_use]
    pub const fn coverage(&self) -> DirectoryCoverage {
        self.coverage
    }
}

#[cfg(test)]
#[path = "directory_children_batch_tests.rs"]
mod tests;
