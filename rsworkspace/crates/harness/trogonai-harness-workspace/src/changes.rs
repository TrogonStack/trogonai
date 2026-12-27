//! The file changes a session can take back.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use trogonai_harness_host::{FileSystem, FsError};
use trogonai_harness_types::{ContentHash, FileBirth, FileIdentity, FileKind};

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

/// What a moved entry is recognised by, so an undo never moves another in its place.
///
/// Both halves are needed. Only the identity follows a directory, a link or a file edited in
/// place, and only the contents follow a file that was replaced and then put back, as undoing a
/// later edit or delete does. The default has neither, and recognises nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MovedEntry {
    identity: Option<FileIdentity>,
    contents: Option<ContentHash>,
}

impl MovedEntry {
    /// Reads what will tell the entry at this path from any other.
    ///
    /// Never fails: an entry that could not be read is one no undo will recognise.
    pub async fn capture(files: &dyn FileSystem, path: &Path) -> Self {
        let identity = files.entry_identity(path).await.ok();
        Self {
            identity,
            contents: digest(files, path, identity).await,
        }
    }

    /// Whether the entry is what this path holds now.
    async fn is_at(&self, files: &dyn FileSystem, path: &Path) -> bool {
        let identity = files.entry_identity(path).await.ok();
        if let Some(recorded) = self.identity
            && identity == Some(recorded)
            // A host that reports no birth may have given the inode to a later file.
            && (recorded.birth != FileBirth::Unreported || self.contents.is_none())
        {
            return true;
        }
        self.contents.is_some() && self.contents == digest(files, path, identity).await
    }
}

/// The digest of a regular file small enough to be held for an undo.
async fn digest(files: &dyn FileSystem, path: &Path, identity: Option<FileIdentity>) -> Option<ContentHash> {
    if identity.is_some_and(|identity| identity.kind != FileKind::File) {
        return None;
    }
    Preimage::capture(files, path).await.contents().map(ContentHash::of)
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
        /// The entry that moved.
        moved: MovedEntry,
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

/// What a path held after a change was recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EntryState {
    /// Nothing was there.
    Absent,
    /// A regular file held these bytes.
    Contents(ContentHash),
    /// Something that is not a readable file was there, such as a link that names nothing.
    Occupied,
    /// The entry could not be read, so its later contents cannot be checked.
    Unobserved,
}

impl EntryState {
    async fn observe(files: &dyn FileSystem, path: &Path) -> Self {
        let state = match Preimage::capture(files, path).await {
            Preimage::Absent => Self::Absent,
            Preimage::Contents(bytes) => Self::Contents(ContentHash::of(&bytes)),
            Preimage::Uncaptured => Self::Unobserved,
        };
        if state == Self::Absent {
            return Self::unless_linked(files, path).await;
        }
        state
    }

    /// Nothing, unless a link is there.
    ///
    /// Reading follows links, so a link that names nothing reads as nothing at all, yet it is an
    /// entry that an undo would write through or move over.
    async fn unless_linked(files: &dyn FileSystem, path: &Path) -> Self {
        match files.read_link(path).await {
            Ok(None) => Self::Absent,
            Ok(Some(_)) => Self::Occupied,
            Err(_) => Self::Unobserved,
        }
    }

    /// Whether `path` still holds this state, or why that cannot be said.
    async fn check(&self, files: &dyn FileSystem, path: &Path) -> Result<(), UndoError> {
        // Nothing recorded to compare with, so a later change cannot be ruled out.
        if matches!(self, Self::Occupied | Self::Unobserved) {
            return Err(UndoError::Unverified(path.to_path_buf()));
        }
        if Self::observe(files, path).await == *self {
            Ok(())
        } else {
            Err(UndoError::ChangedSince(path.to_path_buf()))
        }
    }
}

/// The path and state a change should have left behind before it can be undone.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedAfter {
    path: PathBuf,
    state: EntryState,
    extra: Option<(PathBuf, EntryState)>,
}

impl ObservedAfter {
    /// Whether every path still holds what the change left there, or why it cannot be undone.
    async fn check(&self, files: &dyn FileSystem) -> Result<(), UndoError> {
        self.state.check(files, &self.path).await?;
        match &self.extra {
            Some((path, state)) => state.check(files, path).await,
            None => Ok(()),
        }
    }
}

/// A change, and when it was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedChange {
    at: SystemTime,
    change: FileChange,
    after: Option<ObservedAfter>,
}

impl RecordedChange {
    /// Pairs a change with the moment it happened.
    #[must_use]
    pub const fn new(at: SystemTime, change: FileChange) -> Self {
        Self {
            at,
            change,
            after: None,
        }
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
    /// Something else is where the moved entry was, and it was left alone.
    #[error("{0} no longer holds the entry that was moved there, so it was not moved back")]
    Replaced(PathBuf),
    /// The file changed again after the change was recorded, and it was left alone.
    #[error("{0} changed since the change was recorded, so it was left alone")]
    ChangedSince(PathBuf),
    /// What the change left at this path was never read, so a later change cannot be ruled out
    /// and it was left alone.
    #[error("{0} could not be checked against what the change left there, so it was left alone")]
    Unverified(PathBuf),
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
        self.push(RecordedChange::new(at, change));
    }

    /// Records a change and what it left behind, so a later edit is never overwritten.
    ///
    /// For a rename the observed path is the old name, which the move leaves empty.
    pub async fn record_observed(&mut self, at: SystemTime, change: FileChange, files: &dyn FileSystem) {
        let path = match &change {
            FileChange::Renamed { from, .. } => from.clone(),
            _ => change.path().to_path_buf(),
        };
        let state = EntryState::observe(files, &path).await;
        // A rename's destination is validated by `MovedEntry::is_at` in
        // `take_back`.  Observing its bytes here would compare the post-move
        // entry with a content snapshot that can differ for hosts which
        // preserve identity across the move, and would reject every unchanged
        // rename before that identity check runs.
        let extra = None;
        self.push(RecordedChange {
            at,
            change,
            after: Some(ObservedAfter { path, state, extra }),
        });
    }

    /// Records a write or edit whose committed bytes are known.
    ///
    /// The digest is what the change itself wrote, not what the path holds by the time it is
    /// recorded, so a later write to the same path, or a save in between, is never taken as
    /// what this change left behind.
    pub fn record_committed(&mut self, at: SystemTime, change: FileChange, committed: ContentHash) {
        let path = change.path().to_path_buf();
        self.push(RecordedChange {
            at,
            change,
            after: Some(ObservedAfter {
                path,
                state: EntryState::Contents(committed),
                extra: None,
            }),
        });
    }

    fn push(&mut self, recorded: RecordedChange) {
        if self.stack.len() >= MAX_TRACKED_CHANGES {
            self.stack.remove(0);
        }
        self.stack.push(recorded);
    }

    /// Forgets every change without undoing any of them.
    pub fn clear(&mut self) {
        self.stack.clear();
    }

    /// Forgets the most recent change without taking it back.
    ///
    /// A caller that found the change can never be undone safely uses this to
    /// get past it instead of letting it block every older change.
    pub fn discard_last(&mut self) -> Option<RecordedChange> {
        self.stack.pop()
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
    /// The change leaves the stack once it is fully taken back, or when its previous contents
    /// were never read and no later attempt could do better. After any other failure it stays,
    /// and the next call carries on from what is still left to restore.
    ///
    /// # Errors
    ///
    /// [`UndoError::NotCaptured`] when the file's previous contents were never read,
    /// [`UndoError::Replaced`] when a moved entry is no longer what its new name holds,
    /// [`UndoError::ChangedSince`] when the path changed again after the record was made,
    /// [`UndoError::Unverified`] when what the change left there was never read, and
    /// [`UndoError::Host`] when the host refuses.
    pub async fn undo_last(&mut self, files: &dyn FileSystem) -> Result<Undone, UndoError> {
        let Some(recorded) = self.stack.last_mut() else {
            return Ok(Undone::Nothing);
        };
        if let Some(after) = &recorded.after {
            after.check(files).await?;
        }
        let undone = take_back(files, &mut recorded.change, &mut recorded.after).await;
        if matches!(undone, Ok(_) | Err(UndoError::NotCaptured(_))) {
            self.stack.pop();
        }
        undone
    }
}

/// Takes one change back, leaving `change` describing whatever could not be.
async fn take_back(
    files: &dyn FileSystem,
    change: &mut FileChange,
    after: &mut Option<ObservedAfter>,
) -> Result<Undone, UndoError> {
    match change {
        FileChange::Written { path, previous } | FileChange::Edited { path, previous } => {
            put_back(files, path, previous).await
        }
        FileChange::Deleted {
            previous: Preimage::Absent,
            ..
        } => Ok(Undone::Nothing),
        FileChange::Deleted { path, previous } => put_back(files, path, previous).await,
        FileChange::Renamed {
            from,
            to,
            moved,
            overwritten,
        } => {
            if !moved.is_at(files, to).await {
                // A link is an entry even when it points at nothing.
                if files.read_link(to).await?.is_none() {
                    files.metadata(to).await?;
                }
                return Err(UndoError::Replaced(to.clone()));
            }
            restore_parent(files, from).await?;
            files.rename(to, from).await?;
            let restored = Undone::Restored(from.clone());
            if *overwritten == Preimage::Absent {
                return Ok(restored);
            }
            // The move is back, so only the file it landed on is left to restore.
            let path = std::mem::take(to);
            let previous = std::mem::replace(overwritten, Preimage::Absent);
            *after = Some(ObservedAfter {
                path: path.clone(),
                state: EntryState::Absent,
                extra: None,
            });
            *change = FileChange::Written { path, previous };
            if let FileChange::Written { path, previous } = change {
                put_back(files, path, previous).await?;
            }
            Ok(restored)
        }
    }
}

/// Makes a path hold what it held before.
async fn put_back(files: &dyn FileSystem, path: &Path, previous: &Preimage) -> Result<Undone, UndoError> {
    match previous {
        Preimage::Contents(bytes) => {
            restore_parent(files, path).await?;
            files.write(path, bytes).await?;
            Ok(Undone::Restored(path.to_path_buf()))
        }
        Preimage::Absent => match files.remove(path).await {
            Ok(()) | Err(FsError::NotFound(_)) => Ok(Undone::Removed(path.to_path_buf())),
            Err(error) => Err(error.into()),
        },
        Preimage::Uncaptured => Err(UndoError::NotCaptured(path.to_path_buf())),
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
