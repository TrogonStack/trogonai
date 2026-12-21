//! Bounded observation replay from committed portable history.

use std::io::{self, Write};
use std::num::NonZeroUsize;

use trogonai_harness_agent::portable_journal::JournalState;
use trogonai_harness_host::journal::{JournalId, MAX_LOAD_BYTES};
use trogonai_harness_output::session_event::{EventEnvelope, EventJournal, EventSequence, SessionEvent, TextOrigin};
use trogonai_harness_types::history::{HistoryTurn, InterruptedTerminalReason};
use trogonai_harness_types::{
    ContentHash, ContentHasher, PersistedToolStatus, SessionId, ToolOutcomeKind, TurnId, TurnPresentationOutcome,
};

mod constants;
use constants::{MAX_PAGE_EVENTS, MAX_PROJECTED_EVENTS};

/// A bounded reconnect page size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayLimit(NonZeroUsize);

impl ReplayLimit {
    /// Accepts a nonzero page size no greater than 1024 observations.
    pub fn new(events: NonZeroUsize) -> Result<Self, ReplayError> {
        if events.get() > MAX_PAGE_EVENTS {
            return Err(ReplayError::TooLarge);
        }
        Ok(Self(events))
    }
}

impl Default for ReplayLimit {
    fn default() -> Self {
        Self(const { NonZeroUsize::new(256).unwrap() })
    }
}

/// An acknowledged committed-history prefix belonging to one journal and session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DurableEventCursor {
    journal_id: JournalId,
    session_id: SessionId,
    sequence: EventSequence,
    history_turns: usize,
    prefix: ContentHash,
}

impl DurableEventCursor {
    /// The last delivered observation sequence.
    #[must_use]
    pub const fn sequence(&self) -> EventSequence {
        self.sequence
    }

    /// Encodes the reconnect token without modifying native journal formats.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "a cursor of plain strings and integers always serializes"
    )]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("a cursor of plain strings and integers always serializes")
    }

    /// Restores a token whose owner and prefix are validated on reconnect.
    pub fn from_json(value: &serde_json::Value) -> Result<Self, ReplayError> {
        let object = value.as_object().ok_or(ReplayError::CursorInvalid)?;
        if object.len() != 5 {
            return Err(ReplayError::CursorInvalid);
        }
        let read = |name: &str| object.get(name).cloned().ok_or(ReplayError::CursorInvalid);
        Ok(Self {
            journal_id: serde_json::from_value(read("journal_id")?).map_err(|_| ReplayError::CursorInvalid)?,
            session_id: serde_json::from_value(read("session_id")?).map_err(|_| ReplayError::CursorInvalid)?,
            sequence: serde_json::from_value(read("sequence")?).map_err(|_| ReplayError::CursorInvalid)?,
            history_turns: serde_json::from_value(read("history_turns")?).map_err(|_| ReplayError::CursorInvalid)?,
            prefix: serde_json::from_value(read("prefix")?).map_err(|_| ReplayError::CursorInvalid)?,
        })
    }
}

/// A committed observation suffix and its acknowledged reconnect position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableEventPage {
    /// Source observations ordered by model rounds and call identity.
    pub events: Vec<EventEnvelope>,
    /// Position after the last observation in this page.
    pub cursor: DurableEventCursor,
    /// Whether committed observations remain after this page.
    pub has_more: bool,
}

/// Why committed observations could not be replayed safely.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    /// A cursor belongs elsewhere or does not describe a delivered prefix.
    #[error("invalid durable event cursor")]
    CursorInvalid,
    /// A page or projected history exceeds its observation bound.
    #[error("durable event replay too large")]
    TooLarge,
    /// Native history could not be represented as source observations.
    #[error("invalid durable event source")]
    InvalidSource,
    /// Portable history could not be reopened.
    #[error(transparent)]
    Journal(#[from] trogonai_harness_agent::portable_journal::JournalError),
}

/// Projects committed source history while leaving evolving checkpoints separate.
/// Turn identities follow history position and are scoped by the cursor prefix.
pub fn project(
    journal_id: &JournalId,
    session_id: &SessionId,
    state: &JournalState,
    after: Option<&DurableEventCursor>,
    limit: ReplayLimit,
) -> Result<DurableEventPage, ReplayError> {
    let history = state.history();
    if after.is_some_and(|cursor| cursor.journal_id != *journal_id || cursor.session_id != *session_id) {
        return Err(ReplayError::CursorInvalid);
    }
    let mut journal = EventJournal::new(session_id.clone());
    let mut owners = Vec::new();
    let mut budget = ProjectionBudget::default();
    for (index, turn) in history.iter().enumerate() {
        let turn_id = TurnId::new(
            u64::try_from(index)
                .map_err(|_| ReplayError::TooLarge)?
                .checked_add(1)
                .ok_or(ReplayError::TooLarge)?,
        );
        let mut emit = |event: SessionEvent| -> Result<(), ReplayError> {
            if owners.len() >= MAX_PROJECTED_EVENTS {
                return Err(ReplayError::TooLarge);
            }
            let envelope = EventEnvelope {
                protocol_version: trogonai_harness_output::session_event::PROTOCOL_VERSION,
                seq: EventSequence::new((owners.len() + 1) as u64),
                session_id: session_id.clone(),
                turn_id,
                event: event.clone(),
            };
            budget.retain(&envelope)?;
            journal.append(turn_id, event).map_err(|_| ReplayError::InvalidSource)?;
            owners.push(index + 1);
            Ok(())
        };
        if let HistoryTurn::CompactedSummary(summary) = turn {
            emit(SessionEvent::Compaction {
                summary: summary.summary.clone(),
                removed_turn_count: u64::try_from(summary.removed_turn_count).map_err(|_| ReplayError::TooLarge)?,
                compaction_count: u64::try_from(summary.compaction_count).map_err(|_| ReplayError::TooLarge)?,
            })?;
            continue;
        }
        if let Some(execution) = turn.execution() {
            for step in &execution.tool_steps {
                if let Some(text) = &step.assistant {
                    emit(text_event(text))?;
                }
                for call in &step.tool_calls {
                    emit(SessionEvent::ToolStarted {
                        call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        arguments_json: Some(call.arguments_json.clone()),
                    })?;
                }
                for call in &step.tool_calls {
                    if let Some(result) = step.result_for(&call.id) {
                        emit(SessionEvent::ToolFinished {
                            call_id: call.id.clone(),
                            outcome: match result.status {
                                PersistedToolStatus::Success => ToolOutcomeKind::Completed,
                                PersistedToolStatus::Failure => ToolOutcomeKind::Failed,
                                PersistedToolStatus::Denied => ToolOutcomeKind::Denied,
                            },
                            result: Some(result.output.clone()),
                        })?;
                    }
                }
            }
        }
        if let Some(text) = turn.assistant_text() {
            emit(text_event(text))?;
        }
        emit(SessionEvent::TurnFinished {
            outcome: match turn {
                HistoryTurn::Assistant(_) => TurnPresentationOutcome::Completed,
                HistoryTurn::Interrupted(turn) => match turn.terminal_reason {
                    InterruptedTerminalReason::Cancelled => TurnPresentationOutcome::Interrupted,
                    InterruptedTerminalReason::Failed => TurnPresentationOutcome::Failed,
                },
                HistoryTurn::CompactedSummary(_) => unreachable!(),
            },
        })?;
    }
    let start =
        usize::try_from(after.map_or(0, |cursor| cursor.sequence.get())).map_err(|_| ReplayError::CursorInvalid)?;
    if after.is_some_and(|cursor| owners.get(start.wrapping_sub(1)).copied().unwrap_or(0) != cursor.history_turns) {
        return Err(ReplayError::CursorInvalid);
    }
    let all = journal.events_after(None).map_err(|_| ReplayError::InvalidSource)?;
    if let Some(cursor) = after {
        let source = history.get(..cursor.history_turns).ok_or(ReplayError::CursorInvalid)?;
        let events = all.get(..start).ok_or(ReplayError::CursorInvalid)?;
        if hash_prefix(journal_id, session_id, source, events)? != cursor.prefix {
            return Err(ReplayError::CursorInvalid);
        }
    }
    let remaining = journal
        .events_after(after.map(|cursor| cursor.sequence))
        .map_err(|_| ReplayError::CursorInvalid)?;
    let events = remaining.iter().take(limit.0.get()).cloned().collect::<Vec<_>>();
    let end = start + events.len();
    let history_turns = owners.get(end.wrapping_sub(1)).copied().unwrap_or(0);
    Ok(DurableEventPage {
        has_more: events.len() < remaining.len(),
        events,
        cursor: DurableEventCursor {
            journal_id: journal_id.clone(),
            session_id: session_id.clone(),
            sequence: EventSequence::new(u64::try_from(end).map_err(|_| ReplayError::TooLarge)?),
            history_turns,
            prefix: hash_prefix(journal_id, session_id, &history[..history_turns], &all[..end])?,
        },
    })
}

#[derive(Default)]
struct ProjectionBudget {
    encoded_bytes: usize,
}

impl ProjectionBudget {
    fn retain(&mut self, envelope: &EventEnvelope) -> Result<(), ReplayError> {
        let bytes = serde_json::to_vec(envelope)
            .map_err(|_| ReplayError::InvalidSource)?
            .len();
        let total = self.encoded_bytes.checked_add(bytes).ok_or(ReplayError::TooLarge)?;
        if total > MAX_LOAD_BYTES {
            return Err(ReplayError::TooLarge);
        }
        self.encoded_bytes = total;
        Ok(())
    }
}

fn hash_prefix(
    journal_id: &JournalId,
    session_id: &SessionId,
    history: &[HistoryTurn],
    events: &[EventEnvelope],
) -> Result<ContentHash, ReplayError> {
    let mut writer = PrefixHasher::default();
    if serde_json::to_writer(&mut writer, &(journal_id, session_id, history, events)).is_err() {
        return Err(if writer.exhausted {
            ReplayError::TooLarge
        } else {
            ReplayError::InvalidSource
        });
    }
    Ok(writer.hasher.finish())
}

#[derive(Default)]
struct PrefixHasher {
    hasher: ContentHasher,
    bytes: usize,
    exhausted: bool,
}

impl Write for PrefixHasher {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.exhausted {
            return Err(io::Error::other("durable replay prefix too large"));
        }
        let total = self
            .bytes
            .checked_add(bytes.len())
            .filter(|total| *total <= MAX_LOAD_BYTES * 2);
        let Some(total) = total else {
            self.exhausted = true;
            return Err(io::Error::other("durable replay prefix too large"));
        };
        self.hasher.update(bytes);
        self.bytes = total;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn text_event(text: &str) -> SessionEvent {
    SessionEvent::TextChunk {
        origin: TextOrigin::Assistant,
        text: text.to_owned(),
    }
}

#[cfg(test)]
#[path = "durable_event_replay_tests.rs"]
mod tests;
