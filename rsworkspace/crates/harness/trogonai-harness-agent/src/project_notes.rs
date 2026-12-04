//! A notes file the agent keeps for its own later sessions.
//!
//! Each session starts with no memory of the last one. The harness shows the
//! agent what it wrote down last time at the start of every turn, and when a
//! turn that changed files is about to end without the notes having moved, it
//! sends the answer back once to have them updated.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_types::path::path_inside;

mod constants;

pub use constants::NOTES_PATH;
use constants::{NOTES_CEILING_BYTES, NOTES_LIMIT_BYTES, WHAT_TO_KEEP};

/// The notes file of one workspace, read through the host that serves it.
#[derive(Clone)]
pub struct ProjectNotes {
    files: Arc<dyn FileSystem>,
    root: PathBuf,
}

impl fmt::Debug for ProjectNotes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProjectNotes")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// The same file, read through the same host.
impl PartialEq for ProjectNotes {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root && Arc::ptr_eq(&self.files, &other.files)
    }
}

impl ProjectNotes {
    /// The notes of the workspace at `root`.
    #[must_use]
    pub fn under(files: Arc<dyn FileSystem>, root: &Path) -> Self {
        Self {
            files,
            root: root.to_path_buf(),
        }
    }

    /// What the notes say now.
    ///
    /// The file is read only when it resolves to a regular file inside the
    /// workspace. A link out of it could show the model a file the user never
    /// meant to share, and a pipe or device would never finish reading.
    pub async fn read(&self) -> Kept {
        let Ok(root) = self.files.canonicalize(&self.root).await else {
            return Kept::Refused;
        };
        let path = self.root.join(NOTES_PATH);
        let target = match self.files.canonicalize(&path).await {
            Ok(target) => target,
            Err(FsError::NotFound(_)) if self.can_be_created(&root, &path).await => return Kept::Missing,
            Err(_) => return Kept::Refused,
        };
        if !path_inside(&root, &target) {
            return Kept::Refused;
        }
        let Ok(metadata) = self.files.metadata(&target).await else {
            return Kept::Refused;
        };
        if !metadata.is_file || metadata.len > NOTES_CEILING_BYTES {
            return Kept::Refused;
        }
        self.files
            .read_to_string(&target)
            .await
            .map_or(Kept::Refused, Kept::Text)
    }

    /// Whether notes that are not there yet would be written inside the
    /// workspace. A dangling link, at the file or at its directory, would
    /// carry the agent's write somewhere else.
    async fn can_be_created(&self, root: &Path, path: &Path) -> bool {
        if !matches!(self.files.read_link(path).await, Ok(None)) {
            return false;
        }
        let Some(directory) = path.parent() else {
            return false;
        };
        match self.files.canonicalize(directory).await {
            Ok(directory) => path_inside(root, &directory),
            Err(FsError::NotFound(_)) => matches!(self.files.read_link(directory).await, Ok(None)),
            Err(_) => false,
        }
    }
}

/// What a read of the notes found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// No notes yet.
    Missing,
    /// The notes as written.
    Text(String),
    /// Something is at the notes path that is not safe to read or write.
    Refused,
}

/// The note opening a turn, carrying what earlier sessions kept.
#[must_use]
pub fn opening_note(kept: &Kept) -> String {
    let kept = match kept {
        Kept::Refused => {
            return format!(
                "{NOTES_PATH} is not a regular file inside the workspace, so it was not read. \
                 Do not write to it; tell the user it needs to be replaced with a regular file."
            );
        }
        Kept::Missing => "",
        Kept::Text(text) => text.trim(),
    };
    let shown = prefix_by_bytes(kept, NOTES_LIMIT_BYTES);
    let kept = if kept.is_empty() {
        "(none yet)".to_owned()
    } else if shown.len() == kept.len() {
        kept.to_owned()
    } else {
        format!("{shown}\n[notes cut short]")
    };
    format!(
        "You don't remember earlier sessions. Notes you kept in them ({NOTES_PATH}):\n{kept}\n\n\
         Follow them. Before you finish, update {NOTES_PATH} with {WHAT_TO_KEEP}. Keep it short."
    )
}

/// The note sending an answer back because the notes were not updated.
#[must_use]
pub fn update_note() -> String {
    format!(
        "Before this run ends, update {NOTES_PATH} with {WHAT_TO_KEEP} from this session. \
         A later session starts with only that file. Then give your final answer again."
    )
}

/// `time_note`, the note telling a run near its time limit to wrap up, with
/// the notes added to what it must leave behind.
///
/// The notes are asked for only when the agent answers, and a run its time
/// limit cuts off never answers, so near the end it is told to save them first.
#[must_use]
pub fn winding_down(time_note: String) -> String {
    format!(
        "{time_note} Update {NOTES_PATH} now with {WHAT_TO_KEEP} from this session: a later session starts with only \
         that file, and a run cut off at its limit cannot save it."
    )
}

/// Whether a turn has kept its notes up to date.
#[derive(Debug, Clone, PartialEq)]
pub struct NotesCheck {
    notes: ProjectNotes,
    before: Kept,
    wrote: bool,
    asked: bool,
}

impl NotesCheck {
    /// Watches `notes` from what they say now, as a turn opens.
    pub async fn start(notes: ProjectNotes) -> Self {
        let before = notes.read().await;
        Self {
            notes,
            before,
            wrote: false,
            asked: false,
        }
    }

    /// The note opening the turn, carrying the notes as they stood.
    #[must_use]
    pub fn opening_note(&self) -> String {
        opening_note(&self.before)
    }

    /// Whether the agent may be asked to write the notes: never when they could
    /// not be read safely, because it was told not to write to them.
    #[must_use]
    pub fn writable(&self) -> bool {
        self.before != Kept::Refused
    }

    /// Notes a step that ran tools; `wrote` says whether one changed a file.
    pub const fn stepped(&mut self, wrote: bool) {
        self.wrote |= wrote;
    }

    /// Whether the answer goes back for the notes, at most once a turn: only
    /// when the turn changed files and the notes are as the turn found them.
    /// Notes that could not be read safely are never asked for.
    pub async fn asks(&mut self) -> bool {
        if self.asked || !self.wrote || self.before == Kept::Refused {
            return false;
        }
        if self.notes.read().await != self.before {
            return false;
        }
        self.asked = true;
        true
    }
}

#[cfg(test)]
mod tests;
