//! The path an index is built from.

use crate::file_index::{Candidate, CandidateKind};

/// One path the workspace offered, held for as long as the index is built.
///
/// The index borrows the strings it is built from, and discovery hands back
/// owned ones, so this is what sits between them. It also carries the shape the
/// picker will show: the path relative to the primary root when it came from
/// there, and the absolute path when it came from anywhere else, because a bare
/// relative path from a second root would name a different file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedPath {
    path: String,
    kind: CandidateKind,
}

impl IndexedPath {
    pub(crate) fn new(path: String, kind: CandidateKind) -> Self {
        Self { path, kind }
    }

    /// The path as the picker will show it.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether it names a file or a directory.
    #[must_use]
    pub const fn kind(&self) -> CandidateKind {
        self.kind
    }

    /// The candidate the index would take, if it would take it.
    #[must_use]
    pub fn as_candidate(&self) -> Option<Candidate<'_>> {
        Candidate::new(&self.path, self.kind)
    }
}
