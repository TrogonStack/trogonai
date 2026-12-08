//! A notes file the agent keeps for its own later sessions.
//!
//! Each session starts with no memory of the last one. The harness shows the
//! agent what it wrote down last time at the start of every turn, and when a
//! turn that changed files is about to end without the notes having moved, it
//! sends the answer back once to have them updated.
//!
//! Every session on the workspace shares the file, and so do a team's
//! subagents. When it changes outside a turn after the turn last saw it, the
//! answer goes back with what changed, so the turn does not finish on notes
//! someone else has since corrected.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_types::ToolCall;
use trogonai_harness_types::path::path_inside;

mod constants;

pub(crate) use constants::NOTES_LIMIT_BYTES;
pub use constants::NOTES_PATH;
use constants::{CHANGE_LIMIT_BYTES, CHANGE_NOTES_PER_TURN, NOTES_CEILING_BYTES, WHAT_TO_KEEP};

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
        self.read_at(NOTES_PATH).await
    }

    /// Replaces the notes with `text`, only where [`Self::read`] would read
    /// them; returns whether they were written.
    pub async fn write(&self, text: &str) -> bool {
        self.write_at(NOTES_PATH, text).await
    }

    /// What the file at `relative` beside the notes says now, read under the
    /// same rules as the notes themselves.
    pub(crate) async fn read_at(&self, relative: &str) -> Kept {
        let Ok(root) = self.files.canonicalize(&self.root).await else {
            return Kept::Refused;
        };
        let path = self.root.join(relative);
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

    /// Replaces the file at `relative` with `text`, only when [`Self::read_at`]
    /// would read it or it could be created inside the workspace; returns
    /// whether it was written.
    pub(crate) async fn write_at(&self, relative: &str, text: &str) -> bool {
        if self.read_at(relative).await == Kept::Refused {
            return false;
        }
        let path = self.root.join(relative);
        if let Some(directory) = path.parent()
            && self.files.create_dir_all(directory).await.is_err()
        {
            return false;
        }
        self.files.write(&path, text.as_bytes()).await.is_ok()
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
    let kept = if kept.is_empty() {
        "(none yet)".to_owned()
    } else {
        cut_short(kept, NOTES_LIMIT_BYTES, "notes")
    };
    format!(
        "You don't remember earlier sessions. Notes you kept in them ({NOTES_PATH}):\n{kept}\n\n\
         Follow them. Before you finish, update {NOTES_PATH} with {WHAT_TO_KEEP}. Keep it short."
    )
}

/// The non-blank lines of `kept`, trimmed.
fn note_lines(kept: &Kept) -> Vec<&str> {
    match kept {
        Kept::Text(text) => text.lines().map(str::trim).filter(|line| !line.is_empty()).collect(),
        Kept::Missing | Kept::Refused => Vec::new(),
    }
}

/// `text` within `limit` bytes, marked as cut short when it did not fit.
pub(crate) fn cut_short(text: &str, limit: usize, what: &str) -> String {
    let shown = prefix_by_bytes(text, limit);
    if shown.len() == text.len() {
        text.to_owned()
    } else {
        format!("{shown}\n[{what} cut short]")
    }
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

/// The note sending an answer back because the notes changed outside the turn
/// after it last saw them, or `None` when no line did.
///
/// Lines are compared as a set: notes are short lists of separate facts, and
/// the model needs the facts that came and went, not where they moved to.
#[must_use]
pub fn change_note(seen: &Kept, now: &Kept) -> Option<String> {
    let (seen, now) = (note_lines(seen), note_lines(now));
    let seen_set: HashSet<&str> = seen.iter().copied().collect();
    let now_set: HashSet<&str> = now.iter().copied().collect();
    let removed = seen
        .iter()
        .filter(|line| !now_set.contains(*line))
        .map(|line| format!("- {line}"));
    let added = now
        .iter()
        .filter(|line| !seen_set.contains(*line))
        .map(|line| format!("+ {line}"));
    let changes = removed.chain(added).collect::<Vec<_>>().join("\n");
    if changes.is_empty() {
        return None;
    }
    let shown = cut_short(&changes, CHANGE_LIMIT_BYTES, "changes");
    Some(format!(
        "{NOTES_PATH} changed after you last read it; another session or person edited it:\n{shown}\n\n\
         If this affects your answer or your work, revise them. Then give your final answer again."
    ))
}

/// Whether a turn has kept its notes up to date, and whether it last saw
/// them as they are.
#[derive(Debug, Clone, PartialEq)]
pub struct NotesCheck {
    notes: ProjectNotes,
    before: Kept,
    /// The notes as the turn last saw them: as it opened, or as they stood
    /// after a step whose calls named the file.
    seen: Kept,
    wrote: bool,
    asked: bool,
    changes_shown: usize,
}

impl NotesCheck {
    /// Watches `notes` from what they say now, as a turn opens.
    pub async fn start(notes: ProjectNotes) -> Self {
        let before = notes.read().await;
        Self {
            notes,
            seen: before.clone(),
            before,
            wrote: false,
            asked: false,
            changes_shown: 0,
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

    /// Whether the step about to run `calls` may move what the turn has seen
    /// to what it leaves: a call names the notes, and they are still as the
    /// turn last saw them. A call that only quotes the path, fails or is
    /// refused must not hide a change made elsewhere before the step.
    pub async fn begin_step(&self, calls: &[ToolCall]) -> bool {
        calls.iter().any(|call| call.arguments_json.contains(NOTES_PATH)) && self.notes.read().await == self.seen
    }

    /// Notes a step that ran; `wrote` says whether one of its calls changed a
    /// file, and `seen_after` is what [`Self::begin_step`] said. A change
    /// another session made during that step is then taken as the turn's own.
    pub async fn stepped(&mut self, wrote: bool, seen_after: bool) {
        self.wrote |= wrote;
        if seen_after {
            self.seen = self.notes.read().await;
        }
    }

    /// The note sending the answer back because the notes changed outside the
    /// turn since it last saw them, a few times a turn at most. Notes that
    /// could not be read safely are never shown.
    pub async fn changed_elsewhere(&mut self) -> Option<String> {
        if self.changes_shown >= CHANGE_NOTES_PER_TURN || self.before == Kept::Refused {
            return None;
        }
        let now = self.notes.read().await;
        if now == self.seen || now == Kept::Refused {
            return None;
        }
        let note = change_note(&self.seen, &now);
        self.seen = now;
        if note.is_some() {
            self.changes_shown += 1;
        }
        note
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
