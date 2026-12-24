//! What a code-mode program's run left in the journal.
//!
//! A program reads the time once and asks for a sequence of calls and
//! lookups. Recording both lets a rerun after a restart give the program the
//! same time and answer the requests it already made from here, in the order
//! it received them, instead of calling the tools again. The first request
//! that differs from the record, or the first one past it, runs live.
//!
//! A change to a file, and a command, is recorded twice: that it is starting,
//! before it can take effect, and how it ended. A change with only the first may have taken
//! effect, and nothing but the workspace can say whether it did.

use serde::{Deserialize, Serialize};
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::{ToolCallId, ToolName};

use crate::script_change::ScriptChange;

pub use crate::portable_journal::constants::MAX_SCRIPT_ANSWERS;

/// A program started: the call it runs under and the time it reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptStart {
    /// The `run_script` call the program runs as.
    #[serde(rename = "id")]
    pub call: ToolCallId,
    /// The time the program reads, in milliseconds since the Unix epoch.
    #[serde(rename = "startedAtMs")]
    pub started_at_ms: u64,
}

/// One request a program made and the answer it was given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptAnswer {
    /// The `run_script` call the program runs as.
    #[serde(rename = "id")]
    pub call: ToolCallId,
    /// The request's place in the order the program asked, from zero.
    pub ordinal: u32,
    /// A digest of what was asked, so a rerun that asks something else at the
    /// same place is noticed rather than answered with the wrong record.
    pub request: ContentHash,
    /// What the program was told.
    pub answer: RecordedAnswer,
}

/// An answer as the program received it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecordedAnswer {
    /// The request was answered with this JSON.
    Value(String),
    /// The request was refused, with this reason.
    Refused(String),
}

/// A change a program asked for is about to be made, or a command to be run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptChangeStart {
    /// The `run_script` call the program runs as.
    #[serde(rename = "id")]
    pub call: ToolCallId,
    /// The request's place in the order the program asked, from zero.
    pub ordinal: u32,
    /// A digest of what was asked.
    pub request: ContentHash,
    /// The tool that makes the change.
    pub tool: ToolName,
    /// What is about to happen to which file, or which command is about to run.
    pub change: ScriptChange,
}

/// How a started change ended, for one whose ending is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeEnding {
    /// The change was made.
    Made,
    /// Nothing changed: the workspace already was as the call asked, or the
    /// call was refused before it could do anything.
    NothingChanged,
    /// The tool reported a failure. What it left behind is in its own words.
    Failed,
    /// The command ran and ended with this status.
    Exited(i64),
    /// The command outlasted its time and was ended partway.
    TimedOut,
}

impl ChangeEnding {
    /// Whether only a command ends this way, which readers from before
    /// commands were recorded do not know.
    pub(super) const fn is_a_commands(self) -> bool {
        match self {
            Self::Made | Self::NothingChanged | Self::Failed => false,
            Self::Exited(_) | Self::TimedOut => true,
        }
    }
}

/// A started change ended, and this is what the program was told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptChangeEnd {
    /// The `run_script` call the program runs as.
    #[serde(rename = "id")]
    pub call: ToolCallId,
    /// The ordinal the change started under.
    pub ordinal: u32,
    /// How it ended.
    pub ending: ChangeEnding,
    /// What the program was told.
    pub answer: RecordedAnswer,
}

/// A rerun stopped following the record: what it recorded past its first
/// `kept` answers describes a path the program no longer takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptDivergence {
    /// The `run_script` call the program runs as.
    #[serde(rename = "id")]
    pub call: ToolCallId,
    /// How many answers, in the order they were given, the rerun was given too.
    pub kept: u32,
}

/// One change inside a [`ScriptRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedChange {
    /// The request's place in the order the program asked, from zero.
    pub ordinal: u32,
    /// A digest of what was asked.
    pub request: ContentHash,
    /// The tool that made the change.
    pub tool: ToolName,
    /// What happened, or was about to happen, to which file, or the command.
    pub change: ScriptChange,
    /// How it ended. Absent for one that may or may not have taken effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ending: Option<ChangeEnding>,
}

impl RecordedChange {
    /// Whether the workspace may differ because of it.
    #[must_use]
    pub fn may_have_taken_effect(&self) -> bool {
        self.ending != Some(ChangeEnding::NothingChanged)
    }
}

/// Everything one run of a program recorded so far.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptRecord {
    /// When and under which call the program started.
    #[serde(flatten)]
    pub start: ScriptStart,
    /// The answers, in the order the program received them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<RecordedStep>,
    /// The changes it started, in the order they started. Absent when there
    /// are none, so a record without one reads as it always did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<RecordedChange>,
}

/// One answered request inside a [`ScriptRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedStep {
    /// The request's place in the order the program asked, from zero.
    pub ordinal: u32,
    /// A digest of what was asked.
    pub request: ContentHash,
    /// What the program was told.
    pub answer: RecordedAnswer,
}

impl ScriptRecord {
    /// A record with no answers yet.
    #[must_use]
    pub fn started(start: ScriptStart) -> Self {
        Self {
            start,
            answers: Vec::new(),
            changes: Vec::new(),
        }
    }

    /// What is left of the record once its call is answered as interrupted:
    /// nothing is replayed under it any more, but a call that repeats it still
    /// needs its start and what it changed.
    pub(super) fn interrupted(&self) -> Self {
        Self {
            start: self.start.clone(),
            answers: Vec::new(),
            changes: self.changes.clone(),
        }
    }

    /// Whether the `ordinal`th request already has an answer.
    fn has_answer(&self, ordinal: u32) -> bool {
        self.answers.iter().any(|step| step.ordinal == ordinal)
    }

    /// Adds `answer`, or says why the journal must refuse it.
    pub(super) fn answered(&mut self, answer: &ScriptAnswer) -> Result<(), ()> {
        // A change ends through its own event, which says how it ended.
        if self.changes.iter().any(|change| change.ordinal == answer.ordinal) {
            return Err(());
        }
        self.add_answer(answer)
    }

    fn add_answer(&mut self, answer: &ScriptAnswer) -> Result<(), ()> {
        if answer.call != self.start.call || self.answers.len() >= MAX_SCRIPT_ANSWERS || self.has_answer(answer.ordinal)
        {
            return Err(());
        }
        self.answers.push(RecordedStep {
            ordinal: answer.ordinal,
            request: answer.request,
            answer: answer.answer.clone(),
        });
        Ok(())
    }

    /// Adds a change that is starting, or says why the journal must refuse it.
    pub(super) fn change_started(&mut self, start: &ScriptChangeStart) -> Result<(), ()> {
        if start.call != self.start.call
            || self.changes.len() >= MAX_SCRIPT_ANSWERS
            || self.has_answer(start.ordinal)
            || self.changes.iter().any(|change| change.ordinal == start.ordinal)
        {
            return Err(());
        }
        self.changes.push(RecordedChange {
            ordinal: start.ordinal,
            request: start.request,
            tool: start.tool.clone(),
            change: start.change.clone(),
            ending: None,
        });
        Ok(())
    }

    /// Says how a started change ended, or why the journal must refuse it.
    pub(super) fn change_ended(&mut self, end: &ScriptChangeEnd) -> Result<(), ()> {
        let request = self
            .changes
            .iter()
            .find(|change| change.ordinal == end.ordinal && change.ending.is_none())
            .map(|change| change.request)
            .ok_or(())?;
        self.add_answer(&ScriptAnswer {
            call: end.call.clone(),
            ordinal: end.ordinal,
            request,
            answer: end.answer.clone(),
        })?;
        for change in &mut self.changes {
            if change.ordinal == end.ordinal {
                change.ending = Some(end.ending);
            }
        }
        Ok(())
    }

    /// Drops the answers past the ones a rerun was given.
    ///
    /// Refused once the record holds a change that may have taken effect: a
    /// program that changed something never goes on along another path.
    pub(super) fn diverged(&mut self, divergence: &ScriptDivergence) -> Result<(), ()> {
        let kept = usize::try_from(divergence.kept).map_err(|_| ())?;
        if divergence.call != self.start.call || kept >= self.answers.len() || self.has_changes() {
            return Err(());
        }
        self.answers.truncate(kept);
        let answers = &self.answers;
        self.changes
            .retain(|change| answers.iter().any(|step| step.ordinal == change.ordinal));
        Ok(())
    }

    /// Whether the workspace may differ because of what the program did.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.changes.iter().any(RecordedChange::may_have_taken_effect)
    }

    /// Whether one of its changes is a command.
    pub(super) fn has_commands(&self) -> bool {
        self.changes.iter().any(|change| change.change.is_command())
    }

    /// The events that rebuild this record, in order.
    pub(super) fn events(&self) -> Vec<super::JournalEvent> {
        let call = &self.start.call;
        let mut events = vec![super::JournalEvent::ScriptStarted(self.start.clone())];
        events.extend(self.changes.iter().map(|change| {
            super::JournalEvent::ScriptChangeStarted(ScriptChangeStart {
                call: call.clone(),
                ordinal: change.ordinal,
                request: change.request,
                tool: change.tool.clone(),
                change: change.change.clone(),
            })
        }));
        events.extend(self.answers.iter().map(|step| {
            let ended = self
                .changes
                .iter()
                .find(|change| change.ordinal == step.ordinal)
                .and_then(|change| change.ending);
            match ended {
                Some(ending) => super::JournalEvent::ScriptChangeEnded(ScriptChangeEnd {
                    call: call.clone(),
                    ordinal: step.ordinal,
                    ending,
                    answer: step.answer.clone(),
                }),
                None => super::JournalEvent::ScriptAnswered(ScriptAnswer {
                    call: call.clone(),
                    ordinal: step.ordinal,
                    request: step.request,
                    answer: step.answer.clone(),
                }),
            }
        }));
        events
    }
}
