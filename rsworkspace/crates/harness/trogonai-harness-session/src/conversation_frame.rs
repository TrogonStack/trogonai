//! Conversation-format event frames beside a metadata record.

pub use crate::constants::ACCOUNTING_CONVERSATION_SCHEMA_VERSION;
pub use crate::constants::CONVERSATION_SCHEMA_VERSION;
pub use crate::constants::MAX_CONVERSATION_ARGUMENTS_BYTES;
pub use crate::constants::MAX_CONVERSATION_PATH_BYTES;
pub use crate::constants::MAX_CONVERSATION_PREVIEW_BYTES;
pub(crate) use crate::constants::MAX_CONVERSATION_SCHEMA_VERSION;
pub use crate::constants::MAX_CONVERSATION_TEXT_BYTES;
use serde_json::Value;
use trogonai_harness_types::MAX_CONVERSATION_IDENTITY_BYTES;

use crate::event_log::EVENT_FRAME_MAX_BYTES;

/// Which kind of thing happened in one conversation frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationEventKind {
    /// Canonical component state published without a conversation turn.
    ComponentPublication,
    /// One provider reply reports its nullable usage.
    ReplyUsage,
    /// The task contract the session is held to.
    TaskContract,
    /// The transcript an accepted model call was sent in place of the assembled one.
    TranscriptAdopted,
    /// Trusted execution context retained separately from user speech.
    ContextState,
    /// Provenance-bearing external data, separate from trusted context.
    ExternalObservations,
    /// One external datum at the current execution boundary.
    ExternalObservation,
    /// A person spoke.
    User,
    /// The model answered.
    Assistant,
    /// A tool was invoked.
    ToolCall,
    /// A tool answered.
    ToolResult,
    /// The person steered without a full turn.
    Steering,
    /// A turn finished normally.
    TurnCompleted,
    /// A turn stopped early.
    Interrupted,
    /// A checkpoint was written into the log.
    ContextCheckpoint,
}

/// One frame read back from a conversation log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationEnvelope {
    /// Accepted session totals at this frame, without provider-reply evidence.
    pub compatibility_usage_totals: Option<crate::conversation_event::CompatibilityUsageTotals>,
    /// The schema the frame was written under.
    pub schema_version: u8,
    /// Where the frame sits in the log.
    pub seq: u64,
    /// When the frame was written.
    pub timestamp_ms: i64,
    /// What happened.
    pub event: ConversationEventKind,
}

/// Why a conversation frame could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ConversationFrameError {
    /// The line is not a conversation frame this runtime reads.
    #[error("the line is not a conversation frame trogonai can read")]
    InvalidFrame,
    /// One frame holds more bytes than a frame may.
    #[error("the frame holds more bytes than one frame may")]
    FrameTooLarge,
    /// The log ends part way through a frame.
    #[error("the log ends part way through a frame")]
    TruncatedFrame,
}

/// Reads one conversation frame from a line of the log.
///
/// # Errors
///
/// Returns [`ConversationFrameError::InvalidFrame`] when the bytes are not a
/// frame this runtime reads, and [`ConversationFrameError::FrameTooLarge`] when they
/// exceed the ceiling.
pub fn decode_conversation_frame(bytes: &str) -> Result<ConversationEnvelope, ConversationFrameError> {
    if bytes.is_empty() || bytes.len() > EVENT_FRAME_MAX_BYTES || !bytes.ends_with('\n') {
        return Err(ConversationFrameError::InvalidFrame);
    }
    let payload = bytes.trim_end_matches('\n');
    let value = crate::canonical_checkpoint::decode_json(payload).map_err(|_| ConversationFrameError::InvalidFrame)?;
    let object = value.as_object().ok_or(ConversationFrameError::InvalidFrame)?;
    let schema_version = object
        .get("schema_version")
        .and_then(Value::as_u64)
        .and_then(|version| u8::try_from(version).ok())
        .ok_or(ConversationFrameError::InvalidFrame)?;
    if !(1..=MAX_CONVERSATION_SCHEMA_VERSION).contains(&schema_version) {
        return Err(ConversationFrameError::InvalidFrame);
    }
    if crate::logical_read::is_projection_schema(schema_version) || object.contains_key("read_projection") {
        crate::conversation_event::decode_conversation_envelope(bytes)
            .map_err(|_| ConversationFrameError::InvalidFrame)?;
    }
    let seq = object
        .get("seq")
        .and_then(Value::as_u64)
        .ok_or(ConversationFrameError::InvalidFrame)?;
    if seq == 0 {
        return Err(ConversationFrameError::InvalidFrame);
    }
    let timestamp_ms = object
        .get("timestamp_ms")
        .and_then(Value::as_i64)
        .ok_or(ConversationFrameError::InvalidFrame)?;
    if timestamp_ms < 0 {
        return Err(ConversationFrameError::InvalidFrame);
    }
    let event = object.get("event").ok_or(ConversationFrameError::InvalidFrame)?;
    crate::canonical_checkpoint::record(&value).map_err(|_| ConversationFrameError::InvalidFrame)?;
    let kind = parse_event_kind(event, schema_version)?;
    let compatibility_usage_totals =
        crate::conversation_event::parse_compatibility_usage_totals(object, schema_version, event)
            .map_err(|_| ConversationFrameError::InvalidFrame)?;
    Ok(ConversationEnvelope {
        compatibility_usage_totals,
        schema_version,
        seq,
        timestamp_ms,
        event: kind,
    })
}

pub(crate) fn parse_event_kind(
    event: &Value,
    schema_version: u8,
) -> Result<ConversationEventKind, ConversationFrameError> {
    let object = event.as_object().ok_or(ConversationFrameError::InvalidFrame)?;
    let mut entries = object.iter();
    let (Some((name, payload)), None) = (entries.next(), entries.next()) else {
        return Err(ConversationFrameError::InvalidFrame);
    };
    match name.as_str() {
        "component_publication"
            if schema_version >= 2 && payload.as_object().is_some_and(serde_json::Map::is_empty) =>
        {
            Ok(ConversationEventKind::ComponentPublication)
        }
        "user" => {
            validate_user(payload)?;
            Ok(ConversationEventKind::User)
        }
        "assistant" => {
            validate_assistant(payload, schema_version)?;
            Ok(ConversationEventKind::Assistant)
        }
        "reply_usage" if schema_version >= 2 => {
            crate::reply_usage::ReplyUsage::parse(payload).ok_or(ConversationFrameError::InvalidFrame)?;
            Ok(ConversationEventKind::ReplyUsage)
        }
        "task_contract" if schema_version >= 2 => {
            crate::task_contract::TaskContractRecord::parse(payload).ok_or(ConversationFrameError::InvalidFrame)?;
            Ok(ConversationEventKind::TaskContract)
        }
        "transcript_adopted" if schema_version >= 2 => {
            crate::adopted_transcript::AdoptedTranscriptRecord::parse(payload)
                .ok_or(ConversationFrameError::InvalidFrame)?;
            Ok(ConversationEventKind::TranscriptAdopted)
        }
        "external_observation" if schema_version == 4 => {
            let value: trogonai_harness_types::external_observation::ExternalObservation =
                serde_json::from_value(payload.clone()).map_err(|_| ConversationFrameError::InvalidFrame)?;
            value.validate().map_err(|_| ConversationFrameError::InvalidFrame)?;
            Ok(ConversationEventKind::ExternalObservation)
        }
        "external_observations" if schema_version == 3 => {
            let values: Vec<trogonai_harness_types::external_observation::PersistedExternalObservation> =
                serde_json::from_value(payload.clone()).map_err(|_| ConversationFrameError::InvalidFrame)?;
            if values.is_empty() {
                return Err(ConversationFrameError::InvalidFrame);
            }
            trogonai_harness_types::external_observation::validate_external_observations(&values, usize::MAX)
                .map_err(|_| ConversationFrameError::InvalidFrame)?;
            Ok(ConversationEventKind::ExternalObservations)
        }
        "context_state" if schema_version >= 2 => {
            serde_json::from_value::<crate::conversation_event::ConversationContextState>(payload.clone())
                .map_err(|_| ConversationFrameError::InvalidFrame)?;
            Ok(ConversationEventKind::ContextState)
        }
        "steering" => {
            validate_required_text(payload.get("text"))?;
            Ok(ConversationEventKind::Steering)
        }
        "tool_call" => {
            validate_tool_call(payload)?;
            Ok(ConversationEventKind::ToolCall)
        }
        "tool_result" => {
            validate_tool_result(payload)?;
            Ok(ConversationEventKind::ToolResult)
        }
        "turn_completed" => {
            validate_turn_completed(payload)?;
            Ok(ConversationEventKind::TurnCompleted)
        }
        "interrupted" => {
            validate_interrupted(payload)?;
            Ok(ConversationEventKind::Interrupted)
        }
        "context_checkpoint" => {
            validate_required_text(payload.get("summary"))?;
            Ok(ConversationEventKind::ContextCheckpoint)
        }
        _ => Err(ConversationFrameError::InvalidFrame),
    }
}

fn validate_user(payload: &Value) -> Result<(), ConversationFrameError> {
    validate_required_text(payload.get("text"))?;
    let images = payload
        .get("images")
        .and_then(Value::as_array)
        .ok_or(ConversationFrameError::InvalidFrame)?;
    if images.len() > 128 {
        return Err(ConversationFrameError::InvalidFrame);
    }
    for image in images {
        let object = image.as_object().ok_or(ConversationFrameError::InvalidFrame)?;
        validate_path(object.get("path").and_then(Value::as_str))?;
        validate_identity(object.get("media_type").and_then(Value::as_str))?;
    }
    if let Some(work_id) = optional_field(payload, "work_id") {
        validate_identity(work_id.as_str())?;
    }
    if let Some(message_id) = optional_field(payload, "message_id") {
        validate_identity(message_id.as_str())?;
    }
    Ok(())
}

fn validate_assistant(payload: &Value, schema_version: u8) -> Result<(), ConversationFrameError> {
    let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
    if schema_version == 1 && (text.is_empty() || optional_field(payload, "provider_replay").is_some()) {
        return Err(ConversationFrameError::InvalidFrame);
    }
    validate_optional_text(text)?;
    if let Some(replay) = optional_field(payload, "provider_replay") {
        let object = replay.as_object().ok_or(ConversationFrameError::InvalidFrame)?;
        validate_identity(
            object
                .get("source")
                .and_then(|source| source.get("model"))
                .and_then(Value::as_str),
        )?;
        let parts = object
            .get("parts_json")
            .and_then(Value::as_str)
            .ok_or(ConversationFrameError::InvalidFrame)?;
        if parts.is_empty() || parts.len() > MAX_CONVERSATION_ARGUMENTS_BYTES {
            return Err(ConversationFrameError::InvalidFrame);
        }
        validate_utf8(parts)?;
    }
    Ok(())
}

fn validate_tool_call(payload: &Value) -> Result<(), ConversationFrameError> {
    validate_identity(payload.get("call_id").and_then(Value::as_str))?;
    validate_identity(payload.get("tool_name").and_then(Value::as_str))?;
    let arguments = payload
        .get("arguments_json")
        .and_then(Value::as_str)
        .ok_or(ConversationFrameError::InvalidFrame)?;
    if arguments.is_empty() || arguments.len() > MAX_CONVERSATION_ARGUMENTS_BYTES {
        return Err(ConversationFrameError::InvalidFrame);
    }
    validate_utf8(arguments)?;
    if let Some(value) = optional_field(payload, "provisional_id") {
        validate_identity(value.as_str())?;
    }
    if let Some(issued) = payload.get("issued_as") {
        validate_issued_call(issued)?;
    }
    if let Some(value) = optional_field(payload, "provider_result") {
        let text = value.as_str().ok_or(ConversationFrameError::InvalidFrame)?;
        if text.len() > MAX_CONVERSATION_ARGUMENTS_BYTES {
            return Err(ConversationFrameError::InvalidFrame);
        }
        validate_utf8(text)?;
    }
    Ok(())
}

/// The provider's own id for a call the runtime renamed: an object naming the id and the route
/// (provider and model) that issued it, the same shape typed decoding reads.
fn validate_issued_call(issued: &Value) -> Result<(), ConversationFrameError> {
    let issued = issued.as_object().ok_or(ConversationFrameError::InvalidFrame)?;
    validate_identity(issued.get("id").and_then(Value::as_str))?;
    let source = issued
        .get("source")
        .and_then(Value::as_object)
        .ok_or(ConversationFrameError::InvalidFrame)?;
    let provider = source.get("provider").ok_or(ConversationFrameError::InvalidFrame)?;
    trogonai_harness_types::provider::parse_saved(provider).map_err(|_| ConversationFrameError::InvalidFrame)?;
    validate_identity(source.get("model").and_then(Value::as_str))
}

fn validate_tool_result(payload: &Value) -> Result<(), ConversationFrameError> {
    validate_identity(payload.get("call_id").and_then(Value::as_str))?;
    validate_identity(payload.get("tool_name").and_then(Value::as_str))?;
    let artifact = payload
        .get("artifact_ref")
        .and_then(Value::as_str)
        .ok_or(ConversationFrameError::InvalidFrame)?;
    validate_identity(Some(artifact))?;
    if let Some(preview) = payload.get("preview").and_then(Value::as_str) {
        if preview.len() > MAX_CONVERSATION_PREVIEW_BYTES {
            return Err(ConversationFrameError::InvalidFrame);
        }
        validate_utf8(preview)?;
    }
    if let Some(handle) = optional_field(payload, "tool_image_handle") {
        validate_identity(handle.as_str())?;
    }
    if let Some(created_at_ms) = payload.get("created_at_ms").and_then(Value::as_i64)
        && created_at_ms < 0
    {
        return Err(ConversationFrameError::InvalidFrame);
    }
    if let Some(feedback) = payload.get("permission_feedback").and_then(Value::as_array) {
        for entry in feedback {
            validate_optional_text(entry.as_str().unwrap_or(""))?;
        }
    }
    let replay_ref = optional_field(payload, "command_replay_ref");
    let replay_bytes = optional_field(payload, "command_replay_bytes");
    if replay_ref.is_some() != replay_bytes.is_some() {
        return Err(ConversationFrameError::InvalidFrame);
    }
    if let Some(handle) = replay_ref {
        validate_identity(handle.as_str())?;
    }
    Ok(())
}

fn validate_turn_completed(payload: &Value) -> Result<(), ConversationFrameError> {
    if let Some(files) = payload.get("files").and_then(Value::as_array) {
        for file in files {
            validate_file_evidence(file)?;
        }
    }
    Ok(())
}

fn validate_interrupted(payload: &Value) -> Result<(), ConversationFrameError> {
    if let Some(text) = payload.get("partial_text").and_then(Value::as_str) {
        validate_optional_text(text)?;
    }
    let replay_ref = optional_field(payload, "command_replay_ref");
    let replay_bytes = optional_field(payload, "command_replay_bytes");
    if replay_ref.is_some() != replay_bytes.is_some() {
        return Err(ConversationFrameError::InvalidFrame);
    }
    if let Some(handle) = replay_ref {
        validate_identity(handle.as_str())?;
    }
    if let Some(handle) = optional_field(payload, "command_artifact_ref") {
        validate_identity(handle.as_str())?;
    }
    if let Some(files) = payload.get("files").and_then(Value::as_array) {
        for file in files {
            validate_file_evidence(file)?;
        }
    }
    Ok(())
}

fn validate_file_evidence(file: &Value) -> Result<(), ConversationFrameError> {
    let object = file.as_object().ok_or(ConversationFrameError::InvalidFrame)?;
    validate_path(object.get("path").and_then(Value::as_str))?;
    if let Some(path) = optional_field(file, "new_path") {
        validate_path(path.as_str())?;
    }
    validate_identity(object.get("tool_call_id").and_then(Value::as_str))?;
    validate_identity(object.get("tool_name").and_then(Value::as_str))?;
    Ok(())
}

fn validate_required_text(value: Option<&Value>) -> Result<(), ConversationFrameError> {
    let text = value
        .and_then(Value::as_str)
        .ok_or(ConversationFrameError::InvalidFrame)?;
    if text.is_empty() {
        return Err(ConversationFrameError::InvalidFrame);
    }
    validate_optional_text(text)
}

pub(crate) fn validate_optional_text(text: &str) -> Result<(), ConversationFrameError> {
    if text.len() > MAX_CONVERSATION_TEXT_BYTES {
        return Err(ConversationFrameError::InvalidFrame);
    }
    validate_utf8(text)
}

fn validate_path(path: Option<&str>) -> Result<(), ConversationFrameError> {
    let path = path.ok_or(ConversationFrameError::InvalidFrame)?;
    if path.is_empty() || path.len() > MAX_CONVERSATION_PATH_BYTES {
        return Err(ConversationFrameError::InvalidFrame);
    }
    validate_utf8(path)
}

/// An optional field the writer may emit as an explicit `null` rather than
/// leaving out entirely; treated the same as absent, matching
/// `decode_conversation_envelope`.
fn optional_field<'a>(payload: &'a Value, key: &str) -> Option<&'a Value> {
    payload.get(key).filter(|value| !value.is_null())
}

fn validate_identity(value: Option<&str>) -> Result<(), ConversationFrameError> {
    let value = value.ok_or(ConversationFrameError::InvalidFrame)?;
    if value.is_empty() || value.len() > MAX_CONVERSATION_IDENTITY_BYTES {
        return Err(ConversationFrameError::InvalidFrame);
    }
    validate_utf8(value)
}

fn validate_utf8(text: &str) -> Result<(), ConversationFrameError> {
    if std::str::from_utf8(text.as_bytes()).is_err() {
        return Err(ConversationFrameError::InvalidFrame);
    }
    Ok(())
}

#[cfg(test)]
#[path = "conversation_frame_tests.rs"]
mod tests;
