//! What comes back from applying a file mutation.
//!
//! Only the outcome types are here. The apply that produces them lives in
//! `mutation_commit`.

use trogonai_harness_contracts::mutation::MutationOperation;
use trogonai_harness_text::FileChangePreview;
use trogonai_harness_types::{ContentHash, FileIdentity, ToolLifecycleId, UnixMillis};
use trogonai_harness_workspace::{ChangeTracker, FileChange, Preimage};

/// Why a directory created on the way in could not be removed again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParentCleanupResidueReason {
    /// Something else is in it now.
    NotEmpty,
    /// It is no longer the directory that was created.
    IdentityChanged,
    /// The removal itself failed.
    RemoveFailed,
}

impl ParentCleanupResidueReason {
    /// The word a trace or a report names this reason with.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotEmpty => "not_empty",
            Self::IdentityChanged => "identity_changed",
            Self::RemoveFailed => "remove_failed",
        }
    }
}

/// A directory this call created and then could not clean up.
///
/// It is named by where it sits in the path rather than by its own text, because
/// the path it belongs to is on the rejection beside it and a second copy could
/// disagree with the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedParentResidue {
    /// Which component of the target path this directory is.
    pub component_index: usize,
    /// Where that component ends in the target path.
    pub path_end: usize,
    /// Which permission target authorized creating it.
    pub permission_target_index: usize,
    /// What is there now, when that could be read at all.
    pub observed_identity: Option<FileIdentity>,
    /// Why it is still there.
    pub reason: ParentCleanupResidueReason,
}

/// Why an apply did not commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApplyRejectionReason {
    /// The call is not the one the mutation was prepared for.
    BindingMismatch,
    /// The file changed since it was read.
    StalePreimage,
    /// The turn ended first.
    Cancelled,
    /// A directory on the way in is no longer the one that was proved.
    TraversalChanged,
    /// The staged content changed under the apply.
    StagedSourceChanged,
    /// The filesystem refused.
    IoFailure,
}

impl ApplyRejectionReason {
    /// The word a trace names this reason with.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BindingMismatch => "binding_mismatch",
            Self::StalePreimage => "stale_preimage",
            Self::Cancelled => "cancelled",
            Self::TraversalChanged => "traversal_changed",
            Self::StagedSourceChanged => "staged_source_changed",
            Self::IoFailure => "io_failure",
        }
    }
}

/// An apply that did not commit, and what it left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyRejection {
    /// Why it did not commit.
    pub reason: ApplyRejectionReason,
    /// Directories created on the way in that are still there.
    pub created_parent_residue: Vec<CreatedParentResidue>,
}

impl ApplyRejection {
    /// A rejection that left nothing behind.
    #[must_use]
    pub const fn new(reason: ApplyRejectionReason) -> Self {
        Self {
            reason,
            created_parent_residue: Vec::new(),
        }
    }

    /// The same rejection, naming what it could not clean up.
    #[must_use]
    pub fn with_residue(mut self, residue: Vec<CreatedParentResidue>) -> Self {
        self.created_parent_residue = residue;
        self
    }
}

/// What a committed change tells the tracker that keeps the session's history.
///
/// The path is the canonical one the mutation was approved against, so the
/// tracker's history says which entry on disk changed rather than which
/// spelling of it a call happened to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeTrackerHandoff {
    /// Which mutation tool committed it.
    pub operation: MutationOperation,
    /// The canonical path of the entry that changed.
    pub raw_path: String,
    /// What was there before, when the file already existed.
    pub previous_content: Option<String>,
    /// The digest of the bytes this mutation wrote.
    ///
    /// Carried rather than read back at publication, because a later mutation in the same
    /// program, or a save in between, may already have changed the file by then.
    pub committed_content: ContentHash,
    /// When it committed.
    pub committed_at: UnixMillis,
}

impl ChangeTrackerHandoff {
    /// Records this committed change, with what it left behind, on `tracker`.
    pub fn record_change(&self, tracker: &mut ChangeTracker) {
        let path = std::path::PathBuf::from(&self.raw_path);
        let previous = match &self.previous_content {
            Some(content) => Preimage::Contents(content.as_bytes().to_vec()),
            None => Preimage::Absent,
        };
        let change = match self.operation {
            MutationOperation::Write => FileChange::Written { path, previous },
            MutationOperation::Edit => FileChange::Edited { path, previous },
        };
        let millis = u64::try_from(self.committed_at.as_millis().max(0)).unwrap_or(0);
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_millis(millis);
        tracker.record_committed(at, change, self.committed_content);
    }
}

/// The whole of a committed file, for a surface that shows more than a preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullViewSnapshot {
    /// The file as it is now.
    pub after_content: String,
    /// The call that wrote it.
    pub lifecycle_id: ToolLifecycleId,
}

/// A change that committed, handed to everyone who has to hear about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedFileHandoff {
    /// The change, in the few rows a prompt has room for.
    pub preview: FileChangePreview<String>,
    /// What the session's history is told.
    pub tracker: ChangeTrackerHandoff,
    full_view: Option<FullViewSnapshot>,
}

impl CommittedFileHandoff {
    /// A commit that a surface has not asked to see in full.
    #[must_use]
    pub const fn new(preview: FileChangePreview<String>, tracker: ChangeTrackerHandoff) -> Self {
        Self {
            preview,
            tracker,
            full_view: None,
        }
    }

    /// The whole file, once a surface has asked for it.
    #[must_use]
    pub const fn full_view(&self) -> Option<&FullViewSnapshot> {
        self.full_view.as_ref()
    }

    /// Records the whole file against the call that wrote it.
    pub fn attach_full_view(&mut self, after_content: impl Into<String>, lifecycle_id: ToolLifecycleId) {
        self.full_view = Some(FullViewSnapshot {
            after_content: after_content.into(),
            lifecycle_id,
        });
    }
}

/// What applying a prepared mutation answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyResult {
    /// It did not commit.
    Rejected(ApplyRejection),
    /// It committed.
    Committed(Box<CommittedFileHandoff>),
}

impl ApplyResult {
    /// The change, when there was one.
    #[must_use]
    pub fn committed(&self) -> Option<&CommittedFileHandoff> {
        match self {
            Self::Rejected(_) => None,
            Self::Committed(handoff) => Some(handoff),
        }
    }

    /// Why it did not commit, when it did not.
    #[must_use]
    pub const fn rejection(&self) -> Option<&ApplyRejection> {
        match self {
            Self::Rejected(rejection) => Some(rejection),
            Self::Committed(_) => None,
        }
    }
}

#[cfg(test)]
mod tests;
