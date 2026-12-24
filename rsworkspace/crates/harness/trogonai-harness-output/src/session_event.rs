//! Versioned observations shared by embedders and presentation surfaces.
//!
//! Events preserve source data. Consumers redact credentials and account data
//! before displaying, exporting, or retaining them outside their trust boundary.
//! Emitters must not destroy source data to satisfy a particular presentation.

mod constants;
pub use constants::PROTOCOL_VERSION;

use serde::{Deserialize, Serialize};
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;
use trogonai_harness_types::result::ToolOutcomeKind;
use trogonai_harness_types::{SessionId, StepId, ToolCallId, ToolName, TurnId, TurnPhase, TurnTokens};

/// Identity of one pending permission question, scoped to its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PermissionRequestId(u64);

impl PermissionRequestId {
    /// Restores the identity supplied by a permission observation.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The wire identity.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// A cursor in one session's observation stream. Zero precedes its first event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventSequence(u64);

impl EventSequence {
    /// Restores a previously received cursor.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
    /// The wire cursor.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Source of text sharing the conversation with the assistant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextOrigin {
    /// Original model output before terminal rendering.
    Assistant,
    /// Status or notices from the session runtime.
    Operational,
}

/// An observation, never a command or a request to change UI state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    /// Text before consumer rendering or redaction.
    TextChunk {
        /// Who produced the text.
        origin: TextOrigin,
        /// Original source chunk.
        text: String,
    },
    /// Model reasoning, separate from its public answer.
    ReasoningChunk {
        /// Original reasoning chunk.
        text: String,
    },
    /// A tool call was announced by the runtime.
    ToolStarted {
        /// Provider call identity.
        call_id: ToolCallId,
        /// Registered tool name.
        tool_name: ToolName,
        /// Original arguments, when supplied.
        arguments_json: Option<String>,
    },
    /// Incremental tool output or progress.
    ToolOutput {
        /// Call identity, absent for unassociated command output.
        call_id: Option<ToolCallId>,
        /// Original output, absent when only the status changed.
        text: Option<String>,
    },
    /// A tool reached its terminal outcome.
    ToolFinished {
        /// Provider call identity.
        call_id: ToolCallId,
        /// Why execution stopped.
        outcome: ToolOutcomeKind,
        /// Original result, when available.
        result: Option<String>,
    },
    /// Execution is waiting on the consumer's permission decision.
    PermissionRequested {
        /// Correlation identity used to answer this question once.
        request_id: PermissionRequestId,
        /// Provider call identity.
        call_id: ToolCallId,
        /// Tool requiring approval.
        tool_name: ToolName,
        /// Original arguments subject to approval.
        arguments_json: String,
        /// The command line the call would run, as the person is shown it,
        /// when the call runs one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        /// What the repository's git config would make that command run,
        /// masked and escaped as the question shows it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repository_git_programs: Vec<String>,
        /// Whether the command may run more than `repository_git_programs` lists.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        repository_git_programs_incomplete: bool,
    },
    /// Cumulative turn token counts, preserving exact versus estimated values.
    TokenUsage {
        /// Tokens consumed so far.
        tokens: TurnTokens,
    },
    /// The runtime entered another phase.
    TurnPhase {
        /// Runtime step ordering within the turn.
        step_id: StepId,
        /// Current phase.
        phase: TurnPhase,
    },
    /// History was compacted successfully.
    Compaction {
        /// Summary replacing the removed history.
        summary: String,
        /// Number of removed history turns.
        removed_turn_count: u64,
        /// Session compaction count.
        compaction_count: u64,
    },
    /// The turn stopped.
    TurnFinished {
        /// Terminal disposition.
        outcome: TurnPresentationOutcome,
    },
    /// A runtime error that a consumer may present.
    Error {
        /// Source error text, before rendering.
        message: String,
    },
}

/// One observation with its stable ordering and owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    /// Envelope schema version.
    pub protocol_version: u32,
    /// Monotonic session cursor, starting at one.
    pub seq: EventSequence,
    /// Session owning the event.
    pub session_id: SessionId,
    /// Turn owning the event.
    pub turn_id: TurnId,
    /// The source observation.
    pub event: SessionEvent,
}

/// Observer installed at a composition boundary, with no runtime requirement.
pub trait SessionObserver {
    /// Receives source data before a surface formats or redacts it.
    fn observe(&self, session_id: &SessionId, turn_id: TurnId, event: SessionEvent);
}

/// A replay request or imported journal violates stream ordering.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JournalError {
    /// The cursor names an event not yet published.
    #[error("event cursor is ahead of the session")]
    FutureCursor,
    /// The cursor cannot be incremented without wrapping.
    #[error("event sequence exhausted")]
    SequenceExhausted,
    /// An imported event has a different session, version, or sequence.
    #[error("invalid event version, session, or sequence")]
    InvalidEnvelope,
    /// A line is not an event envelope.
    #[error("invalid event JSON: {0}")]
    InvalidJson(String),
}

/// Retained observations for the lifetime of one session.
///
/// Reconnect resumes strictly after the supplied cursor. No silent eviction is
/// allowed: a composition root must close the session if its retention budget
/// is exhausted, or persist the journal before releasing its memory.
#[derive(Debug, Clone)]
pub struct EventJournal {
    session_id: SessionId,
    events: Vec<EventEnvelope>,
}

impl EventJournal {
    /// Starts the session before any observation has been published.
    #[must_use]
    pub const fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            events: Vec::new(),
        }
    }

    /// Appends an observation and assigns its session cursor.
    ///
    /// # Errors
    /// Returns [`JournalError::SequenceExhausted`] rather than wrapping a cursor.
    pub fn append(&mut self, turn_id: TurnId, event: SessionEvent) -> Result<EventEnvelope, JournalError> {
        let seq = self
            .events
            .last()
            .map_or(0, |event| event.seq.get())
            .checked_add(1)
            .ok_or(JournalError::SequenceExhausted)?;
        let envelope = EventEnvelope {
            protocol_version: PROTOCOL_VERSION,
            seq: EventSequence::new(seq),
            session_id: self.session_id.clone(),
            turn_id,
            event,
        };
        self.events.push(envelope.clone());
        Ok(envelope)
    }

    /// Replays exactly the suffix following a consumer's last received event.
    ///
    /// # Errors
    /// Rejects a cursor ahead of the journal instead of silently losing events.
    pub fn events_after(&self, after: Option<EventSequence>) -> Result<&[EventEnvelope], JournalError> {
        let index = usize::try_from(after.unwrap_or_default().get()).map_err(|_| JournalError::FutureCursor)?;
        self.events.get(index..).ok_or(JournalError::FutureCursor)
    }

    /// Encodes complete JSON lines, escaping embedded newlines in source data.
    ///
    /// # Errors
    /// Returns a serialization error if an envelope cannot be encoded.
    pub fn to_jsonl(&self) -> Result<String, serde_json::Error> {
        let mut output = String::new();
        for event in &self.events {
            output.push_str(&serde_json::to_string(event)?);
            output.push('\n');
        }
        Ok(output)
    }

    /// Restores a complete journal and rejects gaps, duplicates and mixed owners.
    ///
    /// # Errors
    /// Returns [`JournalError`] for malformed JSON or invalid envelope ordering.
    pub fn from_jsonl(session_id: SessionId, input: &str) -> Result<Self, JournalError> {
        let mut journal = Self::new(session_id);
        for line in input.lines() {
            let envelope: EventEnvelope =
                serde_json::from_str(line).map_err(|error| JournalError::InvalidJson(error.to_string()))?;
            let expected = journal
                .events
                .last()
                .map_or(0, |event| event.seq.get())
                .checked_add(1)
                .ok_or(JournalError::SequenceExhausted)?;
            if envelope.protocol_version != PROTOCOL_VERSION
                || envelope.session_id != journal.session_id
                || envelope.seq.get() != expected
            {
                return Err(JournalError::InvalidEnvelope);
            }
            journal.events.push(envelope);
        }
        Ok(journal)
    }
}

#[cfg(test)]
mod tests;
