//! The guest's typed `session-event`s, read back as the envelopes native
//! `ask --output-format stream-json` writes.
//!
//! This is the inverse of the guest's own projection
//! (`trogonai_harness_core_component::embedding::envelope`), so one schema,
//! [`trogonai_harness_output::session_event`], describes both surfaces.

use trogonai_harness_output::session_event::{
    EventEnvelope, EventSequence, PermissionRequestId, SessionEvent, TextOrigin,
};
use trogonai_harness_types::lifecycle::{TurnPhase, TurnPresentationOutcome};
use trogonai_harness_types::result::ToolOutcomeKind;
use trogonai_harness_types::{IdError, SessionId, StepId, TokenCount, ToolCallId, ToolName, TurnId, TurnTokens};

use crate::embed::exports::trogonstack::trogonai::agent as wit;

/// A guest event whose identifiers the host refuses.
#[derive(Debug, thiserror::Error)]
#[error("the guest sent an event the host cannot read: {0}")]
pub struct UnreadableEventError(#[from] IdError);

/// The former name of [`UnreadableEventError`].
pub type UnreadableEvent = UnreadableEventError;

/// Reads one guest event as the envelope the shared schema defines.
///
/// # Errors
/// Returns [`UnreadableEventError`] when an identifier the guest sent is not one
/// the shared types accept, such as an empty session or tool-call id.
pub fn envelope(value: wit::SessionEvent) -> Result<EventEnvelope, UnreadableEventError> {
    Ok(EventEnvelope {
        protocol_version: value.protocol_version,
        seq: EventSequence::new(value.seq),
        session_id: SessionId::new(value.session_id)?,
        turn_id: TurnId::new(value.turn_id),
        event: event(value.event)?,
    })
}

fn event(value: wit::Observation) -> Result<SessionEvent, UnreadableEventError> {
    Ok(match value {
        wit::Observation::TextChunk(chunk) => SessionEvent::TextChunk {
            origin: match chunk.origin {
                wit::TextOrigin::Assistant => TextOrigin::Assistant,
                wit::TextOrigin::Operational => TextOrigin::Operational,
            },
            text: chunk.text,
        },
        wit::Observation::ReasoningChunk(text) => SessionEvent::ReasoningChunk { text },
        wit::Observation::ToolStarted(started) => SessionEvent::ToolStarted {
            call_id: ToolCallId::new(started.call_id)?,
            tool_name: ToolName::new(started.tool_name)?,
            arguments_json: started.arguments_json,
        },
        wit::Observation::ToolOutput(output) => SessionEvent::ToolOutput {
            call_id: output.call_id.map(ToolCallId::new).transpose()?,
            text: output.text,
        },
        wit::Observation::ToolFinished(finished) => SessionEvent::ToolFinished {
            call_id: ToolCallId::new(finished.call_id)?,
            outcome: match finished.outcome {
                wit::ToolOutcome::Completed => ToolOutcomeKind::Completed,
                wit::ToolOutcome::Denied => ToolOutcomeKind::Denied,
                wit::ToolOutcome::Cancelled => ToolOutcomeKind::Cancelled,
                wit::ToolOutcome::Failed => ToolOutcomeKind::Failed,
                wit::ToolOutcome::Deferred => ToolOutcomeKind::Deferred,
                wit::ToolOutcome::Unknown => ToolOutcomeKind::Unknown,
            },
            result: finished.result,
        },
        wit::Observation::PermissionRequested(request) => SessionEvent::PermissionRequested {
            request_id: PermissionRequestId::new(request.request_id),
            call_id: ToolCallId::new(request.call_id)?,
            tool_name: ToolName::new(request.tool_name)?,
            arguments_json: request.arguments_json,
            command: request.command,
            repository_git_programs: request.repository_git_programs,
            repository_git_programs_incomplete: request.repository_git_programs_incomplete,
        },
        wit::Observation::TokenUsage(usage) => SessionEvent::TokenUsage {
            tokens: TurnTokens {
                input: token(usage.input),
                output: token(usage.output),
            },
        },
        wit::Observation::TurnPhase(update) => SessionEvent::TurnPhase {
            step_id: StepId::new(update.step_id),
            phase: match update.phase {
                wit::TurnPhase::Thinking => TurnPhase::Thinking,
                wit::TurnPhase::Generating => TurnPhase::Generating,
                wit::TurnPhase::Running => TurnPhase::Running,
                wit::TurnPhase::WaitingForSubagent => TurnPhase::WaitingForSubagent,
            },
        },
        wit::Observation::Compaction(compaction) => SessionEvent::Compaction {
            summary: compaction.summary,
            removed_turn_count: compaction.removed_turn_count,
            compaction_count: compaction.compaction_count,
        },
        wit::Observation::TurnFinished(outcome) => SessionEvent::TurnFinished {
            outcome: match outcome {
                wit::TurnOutcome::Completed => TurnPresentationOutcome::Completed,
                wit::TurnOutcome::Interrupted => TurnPresentationOutcome::Interrupted,
                wit::TurnOutcome::Failed => TurnPresentationOutcome::Failed,
                wit::TurnOutcome::Paused => TurnPresentationOutcome::Paused,
            },
        },
        wit::Observation::Error(message) => SessionEvent::Error { message },
    })
}

const fn token(value: wit::TokenCount) -> TokenCount {
    match value {
        wit::TokenCount::Estimated(value) => TokenCount::Estimated(value),
        wit::TokenCount::Exact(value) => TokenCount::Exact(value),
    }
}

#[cfg(test)]
mod tests;
