//! What a code-mode program's run left in the journal.
//!
//! A program reads the time once and asks for a sequence of calls and
//! lookups. Recording both lets a rerun after a restart give the program the
//! same time and answer the requests it already made from here, in the order
//! it received them, instead of calling the tools again. The first request
//! that differs from the record, or the first one past it, runs live.

use serde::{Deserialize, Serialize};
use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::hash::ContentHash;

pub use crate::portable_journal::constants::MAX_SCRIPT_ANSWERS;

/// A program started: the call it runs under and the time it reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptStart {
    /// The `mcp_run_script` call the program runs as.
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
    /// The `mcp_run_script` call the program runs as.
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
        }
    }

    /// Adds `answer`, or says why the journal must refuse it.
    pub(super) fn answered(&mut self, answer: &ScriptAnswer) -> Result<(), ()> {
        if answer.call != self.start.call
            || self.answers.len() >= MAX_SCRIPT_ANSWERS
            || self.answers.iter().any(|step| step.ordinal == answer.ordinal)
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

    /// The events that rebuild this record, in order.
    pub(super) fn events(&self) -> Vec<super::JournalEvent> {
        let mut events = vec![super::JournalEvent::ScriptStarted(self.start.clone())];
        events.extend(self.answers.iter().map(|step| {
            super::JournalEvent::ScriptAnswered(ScriptAnswer {
                call: self.start.call.clone(),
                ordinal: step.ordinal,
                request: step.request,
                answer: step.answer.clone(),
            })
        }));
        events
    }
}
