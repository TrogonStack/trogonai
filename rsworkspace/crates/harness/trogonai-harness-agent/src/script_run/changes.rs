//! What a program did to the workspace, and how its result says so.
//!
//! The model never sees a program's calls, so this account is the only place
//! it, and the person, learn what a script changed. It is kept outside the
//! run itself: a run that is dropped where it stands leaves an account that is
//! still true, because a change is written into it before it can take effect.

use std::fmt::Write as _;
use std::path::PathBuf;

use trogonai_harness_text::TerminalSafe;
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;
use trogonai_harness_types::ToolName;

use crate::constants::{CHANGES_HEADER, MAX_REPORTED_REASON_BYTES};
use crate::file_change::FileChange;
use crate::portable_journal::{ChangeEnding, RecordedChange};

/// What a program changed, for the turn to act on once the call is over.
#[derive(Debug, Default)]
pub struct ScriptChanges {
    /// Each change of content that was committed, as a direct one is handed on.
    pub committed: Vec<CommittedFileHandoff>,
    /// Whether the workspace may differ because of the program, which also
    /// covers the changes no handoff exists for.
    pub may_have_changed: bool,
}

impl ScriptChanges {
    /// Whether the program left the workspace as it was.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.committed.is_empty() && !self.may_have_changed
    }
}

/// Which run of the program made a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run {
    /// This one.
    This,
    /// The run this one repeats, before it was interrupted.
    Interrupted,
}

/// How far a change got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Progress {
    /// It is being made now.
    Running,
    /// It was started, and nothing says whether it took effect.
    Unknown,
    /// It ended, with the tool's own words when it failed.
    Ended(ChangeEnding, Option<String>),
}

#[derive(Debug)]
struct Entry {
    run: Run,
    ordinal: u32,
    tool: ToolName,
    change: FileChange,
    /// What the person said while approving it.
    said: Option<String>,
    progress: Progress,
}

/// A change about to be made.
pub(super) struct Starting {
    /// The request's place in the order the program asked, from zero.
    pub(super) ordinal: u32,
    /// The tool that makes it.
    pub(super) tool: ToolName,
    /// What is about to happen to which file.
    pub(super) change: FileChange,
    /// What the person said while approving it.
    pub(super) said: Option<String>,
}

/// Every change a program started, in the order it started them.
#[derive(Debug, Default)]
pub(super) struct ChangeLog {
    entries: Vec<Entry>,
    committed: Vec<CommittedFileHandoff>,
    touched: Vec<PathBuf>,
    /// Changes the program asked for and stopped waiting for before they began.
    never_started: usize,
    /// The account as the program's result carries it.
    told: Option<String>,
}

impl ChangeLog {
    /// Adds what the run this one repeats had started.
    pub(super) fn carry_over(&mut self, changes: &[RecordedChange]) {
        self.entries.extend(changes.iter().map(|recorded| {
            Entry {
                run: Run::Interrupted,
                ordinal: recorded.ordinal,
                tool: recorded.tool.clone(),
                change: recorded.change.clone(),
                said: None,
                progress: recorded
                    .ending
                    .map_or(Progress::Unknown, |ending| Progress::Ended(ending, None)),
            }
        }));
    }

    /// Says a change is about to be made.
    pub(super) fn start(&mut self, starting: Starting) {
        self.entries.push(Entry {
            run: Run::This,
            ordinal: starting.ordinal,
            tool: starting.tool,
            change: starting.change,
            said: starting.said,
            progress: Progress::Running,
        });
    }

    /// Takes back a change that was not made after all.
    pub(super) fn withdraw(&mut self, ordinal: u32) {
        self.entries
            .retain(|entry| entry.run == Run::Interrupted || entry.ordinal != ordinal);
    }

    /// Says how the change ended, or that nobody can tell.
    pub(super) fn end(&mut self, ordinal: u32, ending: Option<ChangeEnding>, reason: Option<String>) {
        for entry in &mut self.entries {
            if entry.run == Run::This && entry.ordinal == ordinal {
                entry.progress = match ending {
                    Some(ending) => Progress::Ended(ending, reason.clone()),
                    None => Progress::Unknown,
                };
            }
        }
    }

    /// Keeps what the turn has to act on for a change that was made.
    pub(super) fn commit(&mut self, handoff: Option<CommittedFileHandoff>, touched: impl IntoIterator<Item = PathBuf>) {
        self.committed.extend(handoff);
        self.touched.extend(touched);
    }

    /// Whether a change is being made now.
    pub(super) fn is_running(&self) -> bool {
        self.entries.iter().any(|entry| entry.progress == Progress::Running)
    }

    /// Counts changes the program asked for that never began.
    pub(super) fn never_started(&mut self, changes: usize) {
        self.never_started += changes;
    }

    /// Whether the workspace may differ because of the program.
    pub(super) fn may_have_changed(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| !matches!(entry.progress, Progress::Ended(ChangeEnding::NothingChanged, _)))
    }

    /// The paths this run changed.
    pub(super) fn touched(&self) -> &[PathBuf] {
        &self.touched
    }

    /// The account in at most `room` bytes, or nothing when there is nothing
    /// to say.
    ///
    /// A list that does not fit says how many changes it leaves out, so a
    /// reader never takes a part for the whole.
    pub(super) fn tell(&mut self, room: usize) -> String {
        let text = self.text(room);
        self.told = (!text.is_empty()).then(|| text.clone());
        text
    }

    /// Hands over what the turn acts on, and the account when `output` does
    /// not already carry it.
    pub(super) fn into_parts(mut self, output: &str, room: usize) -> (ScriptChanges, Option<String>) {
        // A run dropped before it could say anything is told about here.
        let told = match self.told.take() {
            Some(told) => told,
            None => self.text(room),
        };
        let may_have_changed = self.may_have_changed();
        let untold = (may_have_changed && !output.contains(&told)).then_some(told);
        (
            ScriptChanges {
                committed: self.committed,
                may_have_changed,
            },
            untold,
        )
    }

    fn text(&self, room: usize) -> String {
        let mut lines: Vec<String> = self.entries.iter().filter_map(line).collect();
        if self.never_started > 0 {
            lines.push(format!(
                "\n- {} change{} it asked for never started",
                self.never_started,
                if self.never_started == 1 { "" } else { "s" }
            ));
        }
        if lines.is_empty() {
            return String::new();
        }
        let more = |left: usize| format!("\n- and {left} more, too many to list here");
        let reserve = more(lines.len()).len();
        let mut text = CHANGES_HEADER.to_owned();
        for (index, line) in lines.iter().enumerate() {
            let left = lines.len() - index;
            // The last line needs no room kept for the count that would follow it.
            let after = if left == 1 { 0 } else { reserve };
            if text.len() + line.len() + after > room {
                text.push_str(&more(left));
                break;
            }
            text.push_str(line);
        }
        text
    }
}

/// One change as a line of the account, or nothing for one that did nothing.
fn line(entry: &Entry) -> Option<String> {
    let (ending, reason) = match &entry.progress {
        Progress::Ended(ending, reason) => (Some(*ending), reason.as_deref()),
        Progress::Running | Progress::Unknown => (None, None),
    };
    let mut text = change_line(&entry.tool, &entry.change, ending, reason)?;
    if entry.run == Run::Interrupted {
        text.push_str(" (by the run that was interrupted)");
    }
    if let Some(said) = &entry.said {
        let _ = write!(text, " (they said: {})", one_line(said));
    }
    Some(text)
}

/// What became of one change `tool` made, as a line of a list, or nothing when
/// it did nothing. `ending` is absent for one nobody can say the ending of.
pub(crate) fn change_line(
    tool: &ToolName,
    change: &FileChange,
    ending: Option<ChangeEnding>,
    reason: Option<&str>,
) -> Option<String> {
    let mut text = match ending {
        Some(ChangeEnding::NothingChanged) => return None,
        Some(ChangeEnding::Made) => format!("\n- {change}"),
        Some(ChangeEnding::Failed) => format!("\n- {tool} failed on {}", change.subject()),
        None => format!(
            "\n- {tool} on {} was stopped partway: it may have taken effect, so check before changing it again",
            change.subject()
        ),
    };
    if let Some(reason) = reason {
        let _ = write!(text, ": {}", one_line(reason));
    }
    Some(text)
}

fn one_line(text: &str) -> String {
    TerminalSafe::encode(text.as_bytes(), MAX_REPORTED_REASON_BYTES)
        .as_str()
        .to_owned()
}

#[cfg(test)]
mod tests;
