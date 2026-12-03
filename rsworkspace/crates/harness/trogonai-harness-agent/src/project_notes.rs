//! A notes file the agent keeps for its own later sessions.
//!
//! Each session starts with no memory of the last one. The harness shows the
//! agent what it wrote down last time at the start of every turn, and when a
//! turn that changed files is about to end without the notes having moved, it
//! sends the answer back once to have them updated.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_text::boundary::prefix_by_bytes;

/// Where the notes live, relative to the workspace root.
pub const NOTES_PATH: &str = ".memory/NOTES.md";

/// How much of the notes a turn is shown.
const NOTES_LIMIT_BYTES: usize = 16 * 1024;

/// What the notes are for, as the agent is told.
const WHAT_TO_KEEP: &str = "anything from this conversation a later session would need and could not get from \
the code: the user's rules and preferences, decisions, people, and plans";

/// The notes file of one workspace, read through the host that serves it.
#[derive(Clone)]
pub struct ProjectNotes {
    files: Arc<dyn FileSystem>,
    path: PathBuf,
}

impl fmt::Debug for ProjectNotes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProjectNotes")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// The same file, read through the same host.
impl PartialEq for ProjectNotes {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && Arc::ptr_eq(&self.files, &other.files)
    }
}

impl ProjectNotes {
    /// The notes of the workspace at `root`.
    #[must_use]
    pub fn under(files: Arc<dyn FileSystem>, root: &Path) -> Self {
        Self {
            files,
            path: root.join(NOTES_PATH),
        }
    }

    /// What the notes say now, or nothing when there are none to read.
    pub async fn read(&self) -> Option<String> {
        self.files.read_to_string(&self.path).await.ok()
    }
}

/// The note opening a turn, carrying what earlier sessions kept.
#[must_use]
pub fn opening_note(kept: Option<&str>) -> String {
    let kept = kept.map(str::trim).filter(|kept| !kept.is_empty()).map_or_else(
        || "(none yet)".to_owned(),
        |kept| {
            let shown = prefix_by_bytes(kept, NOTES_LIMIT_BYTES);
            if shown.len() == kept.len() {
                kept.to_owned()
            } else {
                format!("{shown}\n[notes cut short]")
            }
        },
    );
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

/// Whether a turn has kept its notes up to date.
#[derive(Debug, Clone, PartialEq)]
pub struct NotesCheck {
    notes: ProjectNotes,
    before: Option<String>,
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
        opening_note(self.before.as_deref())
    }

    /// Notes a step that ran tools; `wrote` says whether one changed a file.
    pub const fn stepped(&mut self, wrote: bool) {
        self.wrote |= wrote;
    }

    /// Whether the answer goes back for the notes, at most once a turn: only
    /// when the turn changed files and the notes are as the turn found them.
    pub async fn asks(&mut self) -> bool {
        if self.asked || !self.wrote || self.notes.read().await != self.before {
            return false;
        }
        self.asked = true;
        true
    }
}

#[cfg(test)]
mod tests;
