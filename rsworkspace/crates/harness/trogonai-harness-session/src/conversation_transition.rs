//! Whether one conversation frame may follow another in a log.

use serde_json::Value;

#[cfg(test)]
use crate::conversation_frame::CONVERSATION_SCHEMA_VERSION;

use crate::conversation_frame::{ConversationFrameError, parse_event_kind};

/// A tool call that was written but has not yet been answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingToolCall {
    /// Which call is still open.
    pub call_id: String,
    /// Which tool was invoked.
    pub tool_name: String,
    /// Where the call was written in the log.
    pub seq: u64,
}

/// What a replay knows about the conversation log before the next frame.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConversationStateView {
    /// The last frame the replay accepted.
    pub last_seq: u64,
    /// The furthest checkpoint coverage already recorded.
    pub latest_checkpoint_coverage: u64,
    /// Tool calls still waiting for a result.
    pub pending_tool_calls: Vec<PendingToolCall>,
}

/// One conversation frame with enough detail to validate a transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationTransitionEnvelope {
    /// The schema the frame was written under.
    pub schema_version: u8,
    /// Where the frame sits in the log.
    pub seq: u64,
    /// When the frame was written.
    pub timestamp_ms: i64,
    /// What happened.
    pub event: ConversationTransitionEvent,
}

/// The part of a conversation event a transition check needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationTransitionEvent {
    /// Canonical component state published without a conversation turn.
    ComponentPublication,
    /// A completed reply reports usage independently of history.
    ReplyUsage,
    /// The task contract the session is held to.
    TaskContract,
    /// The transcript an accepted model call was sent in place of the assembled one.
    TranscriptAdopted,
    /// Runtime-authored execution context.
    ContextState,
    /// A person spoke.
    User,
    /// The model answered.
    Assistant,
    /// A tool was invoked.
    ToolCall {
        /// Which call was opened.
        call_id: String,
    },
    /// A tool answered.
    ToolResult {
        /// Which call was answered.
        call_id: String,
        /// Which tool answered.
        tool_name: String,
    },
    /// The person steered without a full turn.
    Steering,
    /// A turn finished normally.
    TurnCompleted,
    /// A turn stopped early.
    Interrupted,
    /// A checkpoint was written into the log.
    ContextCheckpoint {
        /// How far back the checkpoint reaches.
        covers_through_seq: u64,
    },
}

/// Why one conversation frame cannot follow the log so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ConversationTransitionError {
    /// The frame says it was written under a schema this runtime does not read.
    #[error("the frame is written under a schema this trogonai does not read")]
    UnsupportedConversationSchema,
    /// The frame does not continue the log it was read from.
    #[error("the frame does not continue the log it was read from")]
    OutOfOrderConversationEvent,
    /// What the frame carries is not a conversation record.
    #[error("what the frame carries is not a conversation record")]
    InvalidConversationEvent,
    /// The log already holds an open call with this name.
    #[error("the log already holds an open call with this name")]
    DuplicateToolCall,
    /// A tool result names a call the log is not waiting on.
    #[error("a tool result names a call the log is not waiting on")]
    OrphanToolResult,
    /// A tool result names a different tool than the open call does.
    #[error("a tool result names a different tool than the open call does")]
    ToolIdentityMismatch,
    /// A checkpoint would cover a range the log has not reached.
    #[error("a checkpoint would cover a range the log has not reached")]
    InvalidCheckpointCoverage,
    /// A frame would finish while tool calls are still open.
    #[error("a frame would finish while tool calls are still open")]
    UnresolvedToolCall,
}

/// Checks whether one conversation frame may follow the log so far.
///
/// # Errors
///
/// Returns [`ConversationTransitionError`] when the frame would break ordering,
/// tool-call pairing, or checkpoint safety.
pub fn validate_conversation_transition(
    state: &ConversationStateView,
    envelope: &ConversationTransitionEnvelope,
) -> Result<(), ConversationTransitionError> {
    if !(1..=crate::conversation_frame::MAX_CONVERSATION_SCHEMA_VERSION).contains(&envelope.schema_version) {
        return Err(ConversationTransitionError::UnsupportedConversationSchema);
    }
    let expected_seq = state
        .last_seq
        .checked_add(1)
        .ok_or(ConversationTransitionError::OutOfOrderConversationEvent)?;
    if envelope.seq != expected_seq {
        return Err(ConversationTransitionError::OutOfOrderConversationEvent);
    }
    if envelope.timestamp_ms < 0 {
        return Err(ConversationTransitionError::InvalidConversationEvent);
    }

    match &envelope.event {
        ConversationTransitionEvent::ToolCall { call_id } => {
            for pending in &state.pending_tool_calls {
                if pending.call_id == *call_id {
                    return Err(ConversationTransitionError::DuplicateToolCall);
                }
            }
        }
        ConversationTransitionEvent::ToolResult { call_id, tool_name } => {
            let pending = find_pending_tool_call(&state.pending_tool_calls, call_id)
                .ok_or(ConversationTransitionError::OrphanToolResult)?;
            if pending.tool_name != *tool_name {
                return Err(ConversationTransitionError::ToolIdentityMismatch);
            }
        }
        ConversationTransitionEvent::ContextCheckpoint { covers_through_seq } => {
            if *covers_through_seq < state.latest_checkpoint_coverage || *covers_through_seq > state.last_seq {
                return Err(ConversationTransitionError::InvalidCheckpointCoverage);
            }
            for pending in &state.pending_tool_calls {
                if pending.seq <= *covers_through_seq {
                    return Err(ConversationTransitionError::UnresolvedToolCall);
                }
            }
        }
        ConversationTransitionEvent::TurnCompleted => {
            if !state.pending_tool_calls.is_empty() {
                return Err(ConversationTransitionError::UnresolvedToolCall);
            }
        }
        ConversationTransitionEvent::ComponentPublication
        | ConversationTransitionEvent::ReplyUsage
        | ConversationTransitionEvent::TaskContract
        | ConversationTransitionEvent::TranscriptAdopted
        | ConversationTransitionEvent::ContextState
        | ConversationTransitionEvent::User
        | ConversationTransitionEvent::Assistant
        | ConversationTransitionEvent::Steering
        | ConversationTransitionEvent::Interrupted => {}
    }
    Ok(())
}

/// Reads one conversation frame and checks whether it may follow the log so far.
///
/// # Errors
///
/// Returns [`ConversationTransitionError::InvalidConversationEvent`] when the
/// bytes are not a frame this runtime reads, and the other variants when the frame
/// would break ordering, tool-call pairing, or checkpoint safety.
pub fn validate_conversation_transition_line(
    state: &ConversationStateView,
    bytes: &str,
) -> Result<(), ConversationTransitionError> {
    let envelope = parse_transition_envelope(bytes)?;
    validate_conversation_transition(state, &envelope)
}

fn parse_transition_envelope(bytes: &str) -> Result<ConversationTransitionEnvelope, ConversationTransitionError> {
    if bytes.is_empty() || bytes.len() > crate::event_log::EVENT_FRAME_MAX_BYTES || !bytes.ends_with('\n') {
        return Err(ConversationTransitionError::InvalidConversationEvent);
    }
    let payload = bytes.trim_end_matches('\n');
    let value = crate::canonical_checkpoint::decode_json(payload)
        .map_err(|_| ConversationTransitionError::InvalidConversationEvent)?;
    let object = value
        .as_object()
        .ok_or(ConversationTransitionError::InvalidConversationEvent)?;
    let schema_version = object
        .get("schema_version")
        .and_then(Value::as_u64)
        .and_then(|version| u8::try_from(version).ok())
        .ok_or(ConversationTransitionError::InvalidConversationEvent)?;
    let seq = object
        .get("seq")
        .and_then(Value::as_u64)
        .ok_or(ConversationTransitionError::InvalidConversationEvent)?;
    if seq == 0 {
        return Err(ConversationTransitionError::InvalidConversationEvent);
    }
    let timestamp_ms = object
        .get("timestamp_ms")
        .and_then(Value::as_i64)
        .ok_or(ConversationTransitionError::InvalidConversationEvent)?;
    let event = object
        .get("event")
        .ok_or(ConversationTransitionError::InvalidConversationEvent)?;
    if crate::logical_read::is_projection_schema(schema_version) || object.contains_key("read_projection") {
        crate::conversation_event::decode_conversation_envelope(bytes)
            .map_err(|_| ConversationTransitionError::InvalidConversationEvent)?;
    }
    parse_event_kind(event, schema_version).map_err(map_frame_error)?;
    crate::conversation_event::parse_compatibility_usage_totals(object, schema_version, event)
        .map_err(|_| ConversationTransitionError::InvalidConversationEvent)?;
    crate::canonical_checkpoint::record(&value).map_err(|_| ConversationTransitionError::InvalidConversationEvent)?;
    let transition_event = parse_transition_event(event)?;
    Ok(ConversationTransitionEnvelope {
        schema_version,
        seq,
        timestamp_ms,
        event: transition_event,
    })
}

fn parse_transition_event(event: &Value) -> Result<ConversationTransitionEvent, ConversationTransitionError> {
    let object = event
        .as_object()
        .ok_or(ConversationTransitionError::InvalidConversationEvent)?;
    let mut entries = object.iter();
    let (Some((name, payload)), None) = (entries.next(), entries.next()) else {
        return Err(ConversationTransitionError::InvalidConversationEvent);
    };
    match name.as_str() {
        "user" => Ok(ConversationTransitionEvent::User),
        "assistant" => Ok(ConversationTransitionEvent::Assistant),
        "component_publication" => Ok(ConversationTransitionEvent::ComponentPublication),
        "reply_usage" => Ok(ConversationTransitionEvent::ReplyUsage),
        "task_contract" => Ok(ConversationTransitionEvent::TaskContract),
        "transcript_adopted" => Ok(ConversationTransitionEvent::TranscriptAdopted),
        "context_state" | "external_observations" | "external_observation" => {
            Ok(ConversationTransitionEvent::ContextState)
        }
        "steering" => Ok(ConversationTransitionEvent::Steering),
        "tool_call" => {
            let call_id = required_identity(payload.get("call_id"))?;
            Ok(ConversationTransitionEvent::ToolCall { call_id })
        }
        "tool_result" => Ok(ConversationTransitionEvent::ToolResult {
            call_id: required_identity(payload.get("call_id"))?,
            tool_name: required_identity(payload.get("tool_name"))?,
        }),
        "turn_completed" => Ok(ConversationTransitionEvent::TurnCompleted),
        "interrupted" => Ok(ConversationTransitionEvent::Interrupted),
        "context_checkpoint" => {
            let covers_through_seq = payload
                .get("covers_through_seq")
                .and_then(Value::as_u64)
                .ok_or(ConversationTransitionError::InvalidConversationEvent)?;
            Ok(ConversationTransitionEvent::ContextCheckpoint { covers_through_seq })
        }
        _ => Err(ConversationTransitionError::InvalidConversationEvent),
    }
}

fn required_identity(value: Option<&Value>) -> Result<String, ConversationTransitionError> {
    let text = value
        .and_then(Value::as_str)
        .ok_or(ConversationTransitionError::InvalidConversationEvent)?;
    if text.is_empty() {
        return Err(ConversationTransitionError::InvalidConversationEvent);
    }
    Ok(text.to_owned())
}

fn find_pending_tool_call<'a>(pending_calls: &'a [PendingToolCall], call_id: &str) -> Option<&'a PendingToolCall> {
    pending_calls.iter().find(|pending| pending.call_id == call_id)
}

fn map_frame_error(error: ConversationFrameError) -> ConversationTransitionError {
    match error {
        ConversationFrameError::InvalidFrame
        | ConversationFrameError::FrameTooLarge
        | ConversationFrameError::TruncatedFrame => ConversationTransitionError::InvalidConversationEvent,
    }
}

#[cfg(test)]
#[path = "conversation_transition_tests.rs"]
mod tests;
