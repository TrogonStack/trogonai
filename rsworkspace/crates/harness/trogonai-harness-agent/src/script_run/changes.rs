//! What a program changed and ran, and how its result says so.
//!
//! The model never sees a program's calls, so this account is the only place
//! it, and the person, learn what a script did. It is kept outside the
//! run itself: a run that is dropped where it stands leaves an account that is
//! still true, because a change is written into it before it can take effect.

use std::fmt::Write as _;
use std::path::PathBuf;

use trogonai_harness_text::TerminalSafe;
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;
use trogonai_harness_types::ToolName;

use crate::constants::{CHANGES_AND_COMMANDS_HEADER, CHANGES_HEADER, COMMANDS_HEADER, MAX_REPORTED_REASON_BYTES};
use crate::portable_journal::{ChangeEnding, RecordedChange};
use crate::script_change::{CommandLine, ScriptChange};

/// What a program did, for the turn to act on once the call is over.
#[derive(Debug, Default)]
pub struct ScriptChanges {
    /// Each change of content that was committed, as a direct one is handed on.
    pub committed: Vec<CommittedFileHandoff>,
    /// Whether a file may differ because the program changed one, which also
    /// covers the changes no handoff exists for.
    pub may_have_changed: bool,
    /// Whether the program ran a command. What a command did to the workspace
    /// is not known, here or for one the model ran itself.
    pub ran_commands: bool,
}

impl ScriptChanges {
    /// Whether the program did nothing that has to be told.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.wrote_files() && !self.ran_commands
    }

    /// Whether the program changed files, or may have.
    #[must_use]
    pub fn wrote_files(&self) -> bool {
        !self.committed.is_empty() || self.may_have_changed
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
    /// It was refused before it could start.
    Refused,
    /// It ended, with the tool's own words when it failed.
    Ended(ChangeEnding, Option<String>),
}

#[derive(Debug)]
struct Entry {
    run: Run,
    ordinal: u32,
    tool: ToolName,
    change: ScriptChange,
    /// What the person said while approving it.
    said: Option<String>,
    progress: Progress,
}

impl Entry {
    /// Whether it may have left something different behind.
    fn may_have_taken_effect(&self) -> bool {
        !matches!(
            self.progress,
            Progress::Refused | Progress::Ended(ChangeEnding::NothingChanged, _)
        )
    }
}

/// A change about to be made.
pub(super) struct Starting {
    /// The request's place in the order the program asked, from zero.
    pub(super) ordinal: u32,
    /// The tool that makes it.
    pub(super) tool: ToolName,
    /// What is about to happen.
    pub(super) change: ScriptChange,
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
    changes_never_started: usize,
    /// Commands it did the same with.
    commands_never_started: usize,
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

    /// Says a command was refused, by this run or, `on_record`, by the one it
    /// repeats. A refused file change is only a refused call: nobody has to be
    /// told what did not happen to a file, but a command that was asked for is
    /// worth knowing whatever came of it.
    pub(super) fn refuse(&mut self, ordinal: u32, tool: ToolName, command: CommandLine, on_record: bool) {
        self.entries.push(Entry {
            run: if on_record { Run::Interrupted } else { Run::This },
            ordinal,
            tool,
            change: ScriptChange::ran(command),
            said: None,
            progress: Progress::Refused,
        });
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

    /// Whether the interrupted run is known to have started a change there.
    pub(super) fn knows(&self, ordinal: u32) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.run == Run::Interrupted && entry.ordinal == ordinal)
    }

    /// Whether a change is being made now.
    pub(super) fn is_running(&self) -> bool {
        self.entries.iter().any(|entry| entry.progress == Progress::Running)
    }

    /// Counts changes and commands the program asked for that never began.
    pub(super) fn never_started(&mut self, changes: usize, commands: usize) {
        self.changes_never_started += changes;
        self.commands_never_started += commands;
    }

    /// Whether anything may be different because of the program.
    pub(super) fn may_have_changed(&self) -> bool {
        self.entries.iter().any(Entry::may_have_taken_effect)
    }

    fn may_have_done(&self, command: bool) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.change.is_command() == command && entry.may_have_taken_effect())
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
        let untold = (self.may_have_changed() && !output.contains(&told)).then_some(told);
        (
            ScriptChanges {
                may_have_changed: self.may_have_done(false),
                ran_commands: self.may_have_done(true),
                committed: self.committed,
            },
            untold,
        )
    }

    fn text(&self, room: usize) -> String {
        let mut lines: Vec<String> = self.entries.iter().filter_map(line).collect();
        let listed = |command: bool| {
            self.entries
                .iter()
                .any(|entry| entry.change.is_command() == command && line(entry).is_some())
        };
        let header = match (
            listed(false) || self.changes_never_started > 0,
            listed(true) || self.commands_never_started > 0,
        ) {
            (_, false) => CHANGES_HEADER,
            (false, true) => COMMANDS_HEADER,
            (true, true) => CHANGES_AND_COMMANDS_HEADER,
        };
        for (count, what) in [
            (self.changes_never_started, "change"),
            (self.commands_never_started, "command"),
        ] {
            if count > 0 {
                let plural = if count == 1 { "" } else { "s" };
                lines.push(format!("\n- {count} {what}{plural} it asked for never started"));
            }
        }
        if lines.is_empty() {
            return String::new();
        }
        let more = |left: usize| format!("\n- and {left} more, too many to list here");
        let reserve = more(lines.len()).len();
        let mut text = header.to_owned();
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
    let mut text = match &entry.progress {
        Progress::Refused => format!("\n- {}: refused", entry.change.subject()),
        Progress::Ended(ending, reason) => change_line(&entry.tool, &entry.change, Some(*ending), reason.as_deref())?,
        Progress::Running | Progress::Unknown => change_line(&entry.tool, &entry.change, None, None)?,
    };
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
    change: &ScriptChange,
    ending: Option<ChangeEnding>,
    reason: Option<&str>,
) -> Option<String> {
    let change = match change {
        ScriptChange::File(change) => change,
        ScriptChange::Command(_) => return Some(command_line(change, ending, reason)),
    };
    let mut text = match ending {
        Some(ChangeEnding::NothingChanged) => return None,
        Some(ChangeEnding::Made) => format!("\n- {change}"),
        // Only a command ends in the last two ways.
        Some(ChangeEnding::Failed | ChangeEnding::Exited(_) | ChangeEnding::TimedOut) => {
            format!("\n- {tool} failed on {}", change.subject())
        }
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

/// What became of one command, as a line of a list. Unlike a change that made
/// nothing different, one that never started is listed too.
fn command_line(command: &ScriptChange, ending: Option<ChangeEnding>, reason: Option<&str>) -> String {
    let command = command.subject();
    let told = |what: &str| match reason {
        Some(reason) => format!("\n- {command}: {what}: {}", one_line(reason)),
        None => format!("\n- {command}: {what}"),
    };
    match ending {
        Some(ChangeEnding::Exited(code)) => format!("\n- {command}: exit code {code}"),
        // Its reason is what the program was told, which repeats this.
        Some(ChangeEnding::TimedOut) => format!("\n- {command}: timed out, and may have taken effect"),
        Some(ChangeEnding::NothingChanged) => told("never started"),
        Some(ChangeEnding::Made | ChangeEnding::Failed) => told("ended without a status, and may have taken effect"),
        None => {
            format!("\n- {command} was stopped partway: it may have taken effect, so check before running it again")
        }
    }
}

fn one_line(text: &str) -> String {
    TerminalSafe::encode(text.as_bytes(), MAX_REPORTED_REASON_BYTES)
        .as_str()
        .to_owned()
}

#[cfg(test)]
mod tests;
