//! The file changes a session can take back.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use trogonai_harness_host::{FileSystem, FsError};

mod constants;
pub use constants::{MAX_CAPTURED_BYTES, MAX_TRACKED_CHANGES};

/// What was at a path before a change touched it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preimage {
    /// Nothing was there.
    Absent,
    /// These bytes were.
    Contents(Vec<u8>),
    /// Something was there and it was not read, so it cannot be put back.
    ///
    Uncaptured,
}

impl Preimage {
    /// Reads the whole file, or says why it could not be held.
    ///
    /// Never fails: a change that happened is worth recording even when what it
    /// replaced could not be read, and the record says so.
    pub async fn capture(files: &dyn FileSystem, path: &Path) -> Self {
        match files.metadata(path).await {
            Err(FsError::NotFound(_)) => return Self::Absent,
            Err(_) => return Self::Uncaptured,
            Ok(metadata) if metadata.is_dir || metadata.len >= MAX_CAPTURED_BYTES => {
                return Self::Uncaptured;
            }
            Ok(_) => {}
        }
        match files.read(path).await {
            Ok(bytes) => Self::Contents(bytes),
            Err(FsError::NotFound(_)) => Self::Absent,
            Err(_) => Self::Uncaptured,
        }
    }

    /// The bytes, when they were read.
    #[must_use]
    pub fn contents(&self) -> Option<&[u8]> {
        match self {
            Self::Contents(bytes) => Some(bytes),
            Self::Absent | Self::Uncaptured => None,
        }
    }
}

/// One change to one file, with what it replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    /// The whole file was written over.
    Written {
        /// The file written.
        path: PathBuf,
        /// What it held first.
        previous: Preimage,
    },
    /// Part of the file was rewritten.
    ///
    /// Undone exactly like [`FileChange::Written`]. The two are kept apart
    /// because the record is also what a session shows the user, and "edited"
    /// and "written over" are not the same sentence.
    Edited {
        /// The file edited.
        path: PathBuf,
        /// What it held first.
        previous: Preimage,
    },
    /// The file was removed.
    Deleted {
        /// The file removed.
        path: PathBuf,
        /// What it held.
        previous: Preimage,
    },
    /// The file moved.
    ///
    /// Both names are required.
    Renamed {
        /// The name it had.
        from: PathBuf,
        /// The name it has now.
        to: PathBuf,
        /// What the new name held before the move, when it held anything.
        overwritten: Preimage,
    },
}

impl FileChange {
    /// The file the change is about, by the name it answers to now.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Written { path, .. } | Self::Edited { path, .. } | Self::Deleted { path, .. } => path,
            Self::Renamed { to, .. } => to,
        }
    }
}

/// A change, and when it was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedChange {
    at: SystemTime,
    change: FileChange,
}

impl RecordedChange {
    /// Pairs a change with the moment it happened.
    #[must_use]
    pub const fn new(at: SystemTime, change: FileChange) -> Self {
        Self { at, change }
    }

    /// When it happened.
    #[must_use]
    pub const fn at(&self) -> SystemTime {
        self.at
    }

    /// What happened.
    #[must_use]
    pub const fn change(&self) -> &FileChange {
        &self.change
    }
}

/// What undoing a change left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undone {
    /// The file at this path holds what it held before.
    Restored(PathBuf),
    /// The file at this path is gone again, because it was not there before.
    Removed(PathBuf),
    /// Nothing was left to undo.
    Nothing,
}

/// Why a change could not be taken back.
#[derive(Debug, thiserror::Error)]
pub enum UndoError {
    /// What was there was never read, so there is nothing to put back.
    #[error("{0} cannot be put back: its previous contents were never captured")]
    NotCaptured(PathBuf),
    /// The host refused.
    #[error(transparent)]
    Host(#[from] FsError),
}

/// The changes a session can still take back, newest last.
#[derive(Debug, Default)]
pub struct ChangeTracker {
    stack: Vec<RecordedChange>,
}

impl ChangeTracker {
    /// A tracker with nothing to undo.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a change, forgetting the oldest once the stack is full.
    pub fn record(&mut self, at: SystemTime, change: FileChange) {
        if self.stack.len() >= MAX_TRACKED_CHANGES {
            self.stack.remove(0);
        }
        self.stack.push(RecordedChange::new(at, change));
    }

    /// Forgets every change without undoing any of them.
    pub fn clear(&mut self) {
        self.stack.clear();
    }

    /// The changes still on the stack, oldest first.
    #[must_use]
    pub fn changes(&self) -> &[RecordedChange] {
        &self.stack
    }

    /// How many changes can still be taken back.
    #[must_use]
    pub fn len(&self) -> usize {
        self.stack.len()
    }

    /// Whether there is nothing left to undo.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    /// Takes back the most recent change, making the directory a restored file sat in again
    /// if it has been removed.
    ///
    /// The change leaves the stack whether or not the host cooperates, so a failing undo is
    /// never retried into the same failure.
    ///
    /// # Errors
    ///
    /// [`UndoError::NotCaptured`] when the file's previous contents were never read, and
    /// [`UndoError::Host`] when the host refuses.
    pub async fn undo_last(&mut self, files: &dyn FileSystem) -> Result<Undone, UndoError> {
        let Some(recorded) = self.stack.pop() else {
            return Ok(Undone::Nothing);
        };
        match recorded.change {
            FileChange::Written { path, previous } | FileChange::Edited { path, previous } => match previous {
                Preimage::Contents(bytes) => {
                    restore_parent(files, &path).await?;
                    files.write(&path, &bytes).await?;
                    Ok(Undone::Restored(path))
                }
                Preimage::Absent => match files.remove(&path).await {
                    Ok(()) | Err(FsError::NotFound(_)) => Ok(Undone::Removed(path)),
                    Err(error) => Err(error.into()),
                },
                Preimage::Uncaptured => Err(UndoError::NotCaptured(path)),
            },
            FileChange::Deleted { path, previous } => match previous {
                Preimage::Contents(bytes) => {
                    restore_parent(files, &path).await?;
                    files.write(&path, &bytes).await?;
                    Ok(Undone::Restored(path))
                }
                Preimage::Absent => Ok(Undone::Nothing),
                Preimage::Uncaptured => Err(UndoError::NotCaptured(path)),
            },
            FileChange::Renamed { from, to, overwritten } => {
                restore_parent(files, &from).await?;
                files.rename(&to, &from).await?;
                match overwritten {
                    Preimage::Contents(bytes) => {
                        files.write(&to, &bytes).await?;
                        Ok(Undone::Restored(from))
                    }
                    Preimage::Absent => Ok(Undone::Restored(from)),
                    Preimage::Uncaptured => Err(UndoError::NotCaptured(to)),
                }
            }
        }
    }
}

async fn restore_parent(files: &dyn FileSystem, path: &Path) -> Result<(), FsError> {
    match path.parent() {
        Some(parent) => files.create_dir_all(parent).await,
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
