pub(crate) use crate::constants::FRAME_SCHEMA;
pub(crate) use crate::constants::IMAGE_FRAME_SCHEMA;
pub(crate) use crate::constants::METADATA_SCHEMA;
pub(crate) use crate::constants::TEXT_FRAME_SCHEMA;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::memory::{StoredOutput, ToolResultMemory};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::tool_output::ToolResultObservations;
use trogonai_harness_types::{ArtifactHandle, ContentHash, ToolImage};

use crate::child_store::{ManagedChildKind, ManagedName, Mode, SessionChildCapability};
use crate::conversation_event::{
    ArtifactCompleteness, ConversationEnvelope, ConversationEvent, ConversationEventError, ConversationToolResult,
    append_history_turn_conversation_events, encode_conversation_frame,
};
use crate::conversation_storage::ConversationStorageError;
use crate::durable_state::{DurableHistory, DurableSessionState};
use crate::event_log::EVENT_FRAME_MAX_BYTES;

pub(crate) fn is_projection_schema(schema: u8) -> bool {
    matches!(schema, FRAME_SCHEMA | TEXT_FRAME_SCHEMA | IMAGE_FRAME_SCHEMA)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageArtifact {
    handle: String,
    sha256: ContentHash,
    encoded_bytes: usize,
}

pub(crate) type ImageBindings = BTreeMap<String, ImageArtifact>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum ProjectionReader {
    #[default]
    Read,
    Text,
    Current,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadResultProjection {
    #[serde(skip)]
    reader: ProjectionReader,
    logical_output: StoredOutput,
    observations: Option<ToolResultObservations>,
    artifact_sha256: ContentHash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    logical_memory: Option<ToolResultMemory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_artifact: Option<ImageArtifact>,
}

impl ReadResultProjection {
    pub(crate) fn frame_schema(&self) -> u8 {
        match self.reader {
            ProjectionReader::Read => FRAME_SCHEMA,
            ProjectionReader::Text => TEXT_FRAME_SCHEMA,
            ProjectionReader::Current => IMAGE_FRAME_SCHEMA,
        }
    }

    fn wire_value(&self) -> Result<Value, ConversationEventError> {
        let mut value = serde_json::to_value(self).map_err(|_| invalid())?;
        if self.reader == ProjectionReader::Current {
            value.as_object_mut().ok_or_else(invalid)?.insert(
                "image_artifact".to_owned(),
                serde_json::to_value(&self.image_artifact).map_err(|_| invalid())?,
            );
        }
        Ok(value)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PendingReadResult {
    pub(crate) turn: usize,
    pub(crate) step: usize,
    pub(crate) result: usize,
    pub(crate) descriptor: ConversationToolResult,
    pub(crate) projection: ReadResultProjection,
}

pub(crate) fn contains_projection(text: &str, length: u64) -> Result<bool, ConversationEventError> {
    contains_projection_in(&crate::log_frames::LogFrames::lazy(text), text, length)
}

/// [`contains_projection`] over `text`, the log `frames` decoded.
pub(crate) fn contains_projection_in(
    frames: &crate::log_frames::LogFrames<'_>,
    text: &str,
    length: u64,
) -> Result<bool, ConversationEventError> {
    let prefix = text
        .get(..usize::try_from(length).map_err(|_| invalid())?)
        .ok_or_else(invalid)?;
    Ok(prefix
        .split_inclusive('\n')
        .any(|line| frames.read_projection(line.trim_end_matches('\n'))))
}

/// Which kinds of projection frame a log holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ProjectionFrames {
    /// A frame a reader of any projection version has to understand.
    pub(crate) any: bool,
    /// A frame only a reader that supports text projections understands.
    pub(crate) text: bool,
    /// A frame only a reader that supports image projections understands.
    pub(crate) image: bool,
}

/// Which kinds of projection frame the first `length` bytes of `text`, the
/// log `frames` decoded, hold, from one look at each frame.
///
/// Both the text and the image schema are projection schemas, so a frame is
/// only decoded for its schema once the first look has found it to be a
/// projection frame.
pub(crate) fn projection_frames(
    frames: &crate::log_frames::LogFrames<'_>,
    text: &str,
    length: u64,
) -> Result<ProjectionFrames, ConversationEventError> {
    let prefix = text
        .get(..usize::try_from(length).map_err(|_| invalid())?)
        .ok_or_else(invalid)?;
    let mut found = ProjectionFrames::default();
    for line in prefix.split_inclusive('\n') {
        let line = line.trim_end_matches('\n');
        if !frames.read_projection(line) {
            continue;
        }
        found.any = true;
        let schema = crate::canonical_checkpoint::decode_json(line)
            .ok()
            .and_then(|value| value.get("schema_version").and_then(Value::as_u64));
        found.text |= schema == Some(u64::from(TEXT_FRAME_SCHEMA)) || schema == Some(u64::from(IMAGE_FRAME_SCHEMA));
        found.image |= schema == Some(u64::from(IMAGE_FRAME_SCHEMA));
    }
    Ok(found)
}

fn has_images(memory: &ToolResultMemory) -> bool {
    !memory.images().is_empty()
        || memory.image_handle().is_some()
        || memory.images_unavailable()
        || memory.image_unavailable_cause().is_some()
}

pub(crate) fn requires_image_projection(state: &DurableSessionState) -> bool {
    state
        .history
        .turns()
        .iter()
        .filter_map(HistoryTurn::execution)
        .chain(state.recovery_checkpoint.iter().map(|checkpoint| &checkpoint.execution))
        .flat_map(|execution| &execution.tool_steps)
        .flat_map(|step| &step.tool_results)
        .any(|result| has_images(&result.memory))
}

pub(crate) fn requires_current_projection(state: &DurableSessionState) -> bool {
    requires_image_projection(state)
        || state
            .history
            .turns()
            .iter()
            .filter_map(HistoryTurn::execution)
            .chain(state.recovery_checkpoint.iter().map(|checkpoint| &checkpoint.execution))
            .flat_map(|execution| &execution.tool_steps)
            .flat_map(|step| &step.tool_results)
            .any(|result| result.status == PersistedToolStatus::Denied)
}

fn validate_image_result(result: &PersistedToolResult) -> Result<(), ConversationEventError> {
    if result.tool_name.as_str() != "read_file"
        || result.status != PersistedToolStatus::Success
        || result.provider_native
        || result.review_feedback
        || result.memory.review_feedback()
        || result.memory.artifacts().is_some()
        || result.memory.images_unavailable()
        || result.memory.image_unavailable_cause().is_some()
        || result.output.len() != result.memory.stored_output_bytes()
        || result.output.len() > crate::execution_externalization::MAX_RESULT_FRAME_BYTES
    {
        return Err(invalid());
    }
    if !result.memory.images().is_empty()
        && crate::execution_externalization::encode_tool_images(result.memory.images())
            .map_err(|_| invalid())?
            .len()
            > crate::store_types::MAX_SESSION_BYTES
    {
        return Err(ConversationEventError::FrameTooLarge);
    }
    if let Some(handle) = result.memory.image_handle() {
        ManagedName::new(handle).map_err(|_| invalid())?;
        let artifact = ArtifactHandle::new(handle, ".txt").map_err(|_| invalid())?;
        if !handle.starts_with("image-result-read_file-") || artifact.digest_hex().is_none() {
            return Err(invalid());
        }
    }
    let physical = planned_result(result);
    let descriptor = crate::conversation_event::conversation_tool_result(&physical)?;
    // Saved-only artifacts are bound by I/O later; reserve their largest wire spelling now.
    let maximum = serde_json::to_value(MaximumFrame {
        schema_version: IMAGE_FRAME_SCHEMA,
        seq: u64::MAX,
        timestamp_ms: i64::MAX,
        event: MaximumEvent {
            tool_result: crate::conversation_event::tool_result_json(&descriptor),
        },
        read_projection: MaximumReadProjection {
            logical_output: result.memory.output(),
            observations: result.memory.observations(),
            logical_memory: &result.memory,
            artifact_sha256: ContentHash::from_bytes([255; 32]),
            image_artifact: MaximumImageArtifact {
                handle: physical.memory.image_handle(),
                sha256: ContentHash::from_bytes([255; 32]),
                encoded_bytes: usize::MAX,
            },
        },
    })
    .map_err(|_| invalid())?;
    if serde_json::to_vec(&maximum).map_err(|_| invalid())?.len() >= EVENT_FRAME_MAX_BYTES {
        return Err(ConversationEventError::FrameTooLarge);
    }
    Ok(())
}

#[derive(Serialize)]
struct MaximumFrame<'a> {
    schema_version: u8,
    seq: u64,
    timestamp_ms: i64,
    event: MaximumEvent,
    read_projection: MaximumReadProjection<'a>,
}

#[derive(Serialize)]
struct MaximumEvent {
    tool_result: Value,
}

#[derive(Serialize)]
struct MaximumReadProjection<'a> {
    logical_output: &'a trogonai_harness_types::StoredOutput,
    observations: Option<&'a trogonai_harness_types::ToolResultObservations>,
    logical_memory: &'a trogonai_harness_types::ToolResultMemory,
    artifact_sha256: ContentHash,
    image_artifact: MaximumImageArtifact<'a>,
}

#[derive(Serialize)]
struct MaximumImageArtifact<'a> {
    handle: Option<&'a str>,
    sha256: ContentHash,
    encoded_bytes: usize,
}

fn invalid() -> ConversationEventError {
    ConversationEventError::InvalidFrame
}

fn memory(
    descriptor: &ConversationToolResult,
    projection: &ReadResultProjection,
) -> Result<ToolResultMemory, ConversationEventError> {
    if let Some(logical) = &projection.logical_memory {
        return text_memory(descriptor, projection, logical);
    }
    let bytes = usize::try_from(descriptor.stored_bytes).map_err(|_| invalid())?;
    if descriptor.tool_name != "read_file"
        || descriptor.status != PersistedToolStatus::Success
        || descriptor.provider_native
        || descriptor.review_feedback
        || descriptor.output_bytes != Some(descriptor.stored_bytes)
        || descriptor.completeness != ArtifactCompleteness::Complete
        || descriptor
            .preview
            .as_ref()
            .is_none_or(|preview| preview.len() > crate::conversation_frame::MAX_CONVERSATION_PREVIEW_BYTES)
        || bytes > crate::execution_externalization::MAX_RESULT_FRAME_BYTES
        || descriptor.tool_image_handle.is_some()
        || !descriptor.output_fragments.is_empty()
        || descriptor.committed_file_presentation.is_some()
        || descriptor.command_replay_ref.is_some()
        || descriptor.command_replay_bytes.is_some()
        || descriptor.command_process_presentation.is_some()
        || descriptor.terminal_action_presentation.is_some()
        || !descriptor.artifact_ref.starts_with("result-read_file-")
    {
        return Err(invalid());
    }
    ManagedName::new(&descriptor.artifact_ref).map_err(|_| invalid())?;
    let artifact = ArtifactHandle::new(descriptor.artifact_ref.clone(), ".txt").map_err(|_| invalid())?;
    if !artifact.matches_digest(&projection.artifact_sha256) {
        return Err(invalid());
    }
    let mut remembered = ToolResultMemory::inline(bytes, bytes, false);
    if let StoredOutput::OutOfLine { handle, preview } = &projection.logical_output {
        if handle != &descriptor.artifact_ref
            || descriptor.preview.as_ref() != Some(preview)
            || preview.len() > crate::conversation_frame::MAX_CONVERSATION_PREVIEW_BYTES
        {
            return Err(invalid());
        }
        remembered = remembered.stored(handle, preview);
    }
    if let Some(observations) = &projection.observations {
        if let Some(coverage) = observations.coverage {
            remembered = remembered.covering(coverage);
        }
        remembered = remembered.observing(observations.clone());
    }
    Ok(remembered)
}

fn text_memory(
    descriptor: &ConversationToolResult,
    projection: &ReadResultProjection,
    logical: &ToolResultMemory,
) -> Result<ToolResultMemory, ConversationEventError> {
    let denied = projection.reader == ProjectionReader::Current && descriptor.status == PersistedToolStatus::Denied;
    if projection.reader == ProjectionReader::Current && (projection.image_artifact.is_none() != denied) {
        return Err(invalid());
    }
    if !matches!(
        descriptor.tool_name.as_str(),
        "read_file" | "list_files" | "glob_files" | "grep_files"
    ) || (!matches!(
        descriptor.status,
        PersistedToolStatus::Success | PersistedToolStatus::Failure
    ) && !denied)
        || descriptor.provider_native
        || descriptor.review_feedback
        || logical.review_feedback()
        || logical.artifacts().is_some()
        || logical.images_unavailable()
        || logical.image_unavailable_cause().is_some()
        || logical.stored_output_bytes() > crate::execution_externalization::MAX_RESULT_FRAME_BYTES
        || logical.output() != &projection.logical_output
        || logical.observations() != projection.observations.as_ref()
        || (projection.image_artifact.is_none()
            && (has_images(logical) || logical.coverage() != logical.observations().and_then(|value| value.coverage)))
        || !descriptor
            .artifact_ref
            .starts_with(&format!("result-{}-", descriptor.tool_name))
    {
        return Err(invalid());
    }
    if let Some(image) = &projection.image_artifact {
        if descriptor.tool_name != "read_file"
            || descriptor.status != PersistedToolStatus::Success
            || descriptor.tool_image_handle.as_deref() != Some(image.handle.as_str())
            || logical.image_handle().is_some_and(|handle| handle != image.handle)
            || (logical.images().is_empty() && logical.image_handle().is_none())
            || image.encoded_bytes > crate::execution_externalization::MAX_RESULT_FRAME_BYTES
            || !image.handle.starts_with("image-result-read_file-")
        {
            return Err(invalid());
        }
        ManagedName::new(&image.handle).map_err(|_| invalid())?;
        if !ArtifactHandle::new(&image.handle, ".txt")
            .map_err(|_| invalid())?
            .matches_digest(&image.sha256)
        {
            return Err(invalid());
        }
        if !logical.images().is_empty() {
            let encoded =
                crate::execution_externalization::encode_tool_images(logical.images()).map_err(|_| invalid())?;
            if encoded.len() != image.encoded_bytes || ContentHash::of(encoded.as_bytes()) != image.sha256 {
                return Err(invalid());
            }
        }
    }
    ManagedName::new(&descriptor.artifact_ref).map_err(|_| invalid())?;
    let artifact = ArtifactHandle::new(descriptor.artifact_ref.clone(), ".txt").map_err(|_| invalid())?;
    let preview = descriptor.preview.as_ref().ok_or_else(invalid)?;
    if !artifact.matches_digest(&projection.artifact_sha256)
        || preview.len() > crate::conversation_frame::MAX_CONVERSATION_PREVIEW_BYTES
    {
        return Err(invalid());
    }
    if let StoredOutput::OutOfLine {
        handle,
        preview: logical_preview,
    } = logical.output()
        && (handle != &descriptor.artifact_ref || logical_preview != preview)
    {
        return Err(invalid());
    }
    let mut physical = PersistedToolResult::new(
        trogonai_harness_types::ToolCallId::new(&descriptor.call_id).map_err(|_| invalid())?,
        trogonai_harness_types::ToolName::new(&descriptor.tool_name).map_err(|_| invalid())?,
        descriptor.status,
        String::new(),
    );
    physical.memory = logical.clone().stored(&descriptor.artifact_ref, preview);
    if let Some(image) = &projection.image_artifact {
        physical.memory = physical.memory.saving_images(&image.handle);
    }
    physical.created_at =
        (descriptor.created_at_ms != 0).then(|| trogonai_harness_types::UnixMillis::new(descriptor.created_at_ms));
    physical.permission_feedback = descriptor.permission_feedback.clone();
    if crate::conversation_event::conversation_tool_result(&physical)? != *descriptor {
        return Err(invalid());
    }
    Ok(logical.clone())
}

fn projection(
    result: &PersistedToolResult,
    images: &ImageBindings,
) -> Result<ReadResultProjection, ConversationEventError> {
    let mut projection = ReadResultProjection {
        reader: ProjectionReader::Read,
        logical_output: result.memory.output().clone(),
        observations: result.memory.observations().cloned(),
        artifact_sha256: ContentHash::of(result.output.as_bytes()),
        logical_memory: None,
        image_artifact: None,
    };
    if result.status == PersistedToolStatus::Denied && !has_images(&result.memory) {
        projection.reader = ProjectionReader::Current;
        projection.logical_memory = Some(result.memory.clone());
    }
    if has_images(&result.memory) {
        projection.reader = ProjectionReader::Current;
        validate_image_result(result)?;
        let handle = planned_result(result)
            .memory
            .image_handle()
            .ok_or_else(invalid)?
            .to_owned();
        projection.image_artifact = Some(match images.get(&handle) {
            Some(binding) => binding.clone(),
            None => {
                if result.memory.images().is_empty() {
                    return Err(invalid());
                }
                let encoded = crate::execution_externalization::encode_tool_images(result.memory.images())
                    .map_err(|_| invalid())?;
                ImageArtifact {
                    handle,
                    sha256: ContentHash::of(encoded.as_bytes()),
                    encoded_bytes: encoded.len(),
                }
            }
        });
        projection.logical_memory = Some(result.memory.clone());
    }
    let descriptor = crate::conversation_event::conversation_tool_result(&planned_result(result))?;
    if memory(&descriptor, &projection).as_ref() != Ok(&result.memory) {
        projection.logical_memory = Some(result.memory.clone());
        if projection.reader == ProjectionReader::Read {
            projection.reader = ProjectionReader::Text;
        }
    }
    if result.memory != memory(&descriptor, &projection)?
        || result.output.len() != result.memory.stored_output_bytes()
        || !result
            .output
            .starts_with(descriptor.preview.as_deref().ok_or_else(invalid)?)
    {
        return Err(invalid());
    }
    Ok(projection)
}

pub(crate) fn requires_text_projection(state: &DurableSessionState) -> Result<bool, ConversationEventError> {
    for result in state
        .history
        .turns()
        .iter()
        .filter_map(HistoryTurn::execution)
        .flat_map(|execution| &execution.tool_steps)
        .flat_map(|step| &step.tool_results)
    {
        if !has_images(&result.memory) && projection(result, &ImageBindings::new())?.logical_memory.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn planned_result(result: &PersistedToolResult) -> PersistedToolResult {
    let mut physical = result.clone();
    if physical.memory.image_handle().is_none()
        && !physical.memory.images().is_empty()
        && let Ok(encoded) = crate::execution_externalization::encode_tool_images(physical.memory.images())
    {
        let base = crate::execution_externalization::result_handle_for_call(
            result.call.as_str(),
            result.tool_name.as_str(),
            &encoded,
        );
        physical.memory = physical
            .memory
            .saving_images(crate::execution_externalization::image_handle_for(&base));
    }
    if physical.memory.output().handle().is_none() {
        physical.memory = physical.memory.clone().stored(
            crate::execution_externalization::result_handle_for_call(
                result.call.as_str(),
                result.tool_name.as_str(),
                &result.output,
            ),
            crate::execution_externalization::preview_text(
                &result.output,
                crate::conversation_frame::MAX_CONVERSATION_PREVIEW_BYTES,
            ),
        );
    }
    physical
}

pub(crate) fn validate_state(state: &DurableSessionState) -> Result<bool, ConversationEventError> {
    let mut present = false;
    for turn in state.history.turns() {
        let Some(execution) = turn.execution() else {
            continue;
        };
        let mut physical = turn.clone();
        let mut unbound_image = false;
        for step in &execution.tool_steps {
            for result in &step.tool_results {
                if has_images(&result.memory) {
                    validate_image_result(result)?;
                    unbound_image |= result.memory.images().is_empty();
                } else {
                    projection(result, &ImageBindings::new())?;
                }
                present = true;
            }
        }
        if let Some(execution) = physical.execution_mut() {
            for step in &mut execution.tool_steps {
                for result in &mut step.tool_results {
                    *result = planned_result(result);
                }
            }
        }
        if unbound_image {
            let mut events = Vec::new();
            append_history_turn_conversation_events(&mut events, &physical)?;
            for event in events {
                encode_conversation_frame(&ConversationEnvelope {
                    compatibility_usage_totals: None,
                    schema_version: crate::conversation_event::conversation_event_schema(&event),
                    seq: u64::MAX,
                    timestamp_ms: state.updated_at.as_millis(),
                    event,
                })?;
            }
            continue;
        }
        let (events, projections) = projected_events(turn, &physical, &ImageBindings::new())?;
        for (event, projection) in events.into_iter().zip(projections) {
            let envelope = ConversationEnvelope {
                compatibility_usage_totals: None,
                schema_version: crate::conversation_event::conversation_event_schema(&event),
                seq: u64::MAX,
                timestamp_ms: state.updated_at.as_millis(),
                event,
            };
            match projection {
                Some(projection) => {
                    encode_frame(&envelope, &projection)?;
                }
                None => {
                    encode_conversation_frame(&envelope)?;
                }
            }
        }
    }
    if let Some(checkpoint) = &state.recovery_checkpoint {
        for result in checkpoint
            .execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
        {
            if has_images(&result.memory) {
                validate_image_result(result)?;
                if result.memory.images().is_empty() {
                    return Err(invalid());
                }
                present = true;
            } else if result.status == PersistedToolStatus::Denied {
                projection(result, &ImageBindings::new())?;
                present = true;
            }
        }
    }
    if present {
        let mut metadata = crate::conversation_storage::metadata_from_state(state, None);
        if requires_current_projection(state) {
            metadata.require_image_projection();
        } else if requires_text_projection(state)? {
            metadata.require_text_projection();
        } else {
            metadata.require_read_projection();
        }
        crate::session_metadata::encode_session_metadata(&metadata).map_err(|_| invalid())?;
        crate::conversation_event::CompatibilityUsageTotals::from_state(state)?;
    }
    Ok(present)
}

pub(crate) fn projected_events(
    logical: &HistoryTurn,
    physical: &HistoryTurn,
    images: &ImageBindings,
) -> Result<(Vec<ConversationEvent>, Vec<Option<ReadResultProjection>>), ConversationEventError> {
    let mut events = Vec::new();
    append_history_turn_conversation_events(&mut events, physical)?;
    let mut originals = logical
        .execution()
        .into_iter()
        .flat_map(|execution| &execution.tool_steps)
        .flat_map(|step| &step.tool_results);
    let mut projections = Vec::with_capacity(events.len());
    for event in &events {
        let value = if let ConversationEvent::ToolResult(descriptor) = event {
            let original = originals.next().ok_or_else(invalid)?;
            if original.call.as_str() != descriptor.call_id || original.tool_name.as_str() != descriptor.tool_name {
                return Err(invalid());
            }
            let projected = projection(original, images)?;
            if memory(descriptor, &projected)? != original.memory {
                return Err(invalid());
            }
            Some(projected)
        } else {
            None
        };
        projections.push(value);
    }
    if originals.next().is_some() {
        return Err(invalid());
    }
    Ok((events, projections))
}

pub(crate) fn decode_projection(
    value: &Value,
    event: &ConversationEvent,
) -> Result<Option<ReadResultProjection>, ConversationEventError> {
    let schema = value.get("schema_version").and_then(Value::as_u64);
    if !schema.is_some_and(|schema| u8::try_from(schema).is_ok_and(is_projection_schema)) {
        return if value.get("read_projection").is_some() {
            Err(invalid())
        } else {
            Ok(None)
        };
    }
    let object = value.as_object().ok_or_else(invalid)?;
    if object.len() != 5
        || object
            .keys()
            .any(|key| !["schema_version", "seq", "timestamp_ms", "event", "read_projection"].contains(&key.as_str()))
    {
        return Err(invalid());
    }
    let raw = value.get("read_projection").ok_or_else(invalid)?;
    let fields = raw.as_object().ok_or_else(invalid)?;
    let text = schema == Some(u64::from(TEXT_FRAME_SCHEMA));
    let current = schema == Some(u64::from(IMAGE_FRAME_SCHEMA));
    if fields.len()
        != if current {
            5
        } else if text {
            4
        } else {
            3
        }
        || fields.keys().any(|key| {
            !["logical_output", "observations", "artifact_sha256"].contains(&key.as_str())
                && !((text || current) && key == "logical_memory")
                && !(current && key == "image_artifact")
        })
    {
        return Err(invalid());
    }
    let mut projection: ReadResultProjection = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
    projection.reader = if current {
        ProjectionReader::Current
    } else if text {
        ProjectionReader::Text
    } else {
        ProjectionReader::Read
    };
    if projection.logical_memory.is_some() != (text || current) || (!current && projection.image_artifact.is_some()) {
        return Err(invalid());
    }
    let ConversationEvent::ToolResult(descriptor) = event else {
        return Err(invalid());
    };
    if projection.wire_value()? != *raw
        || value.get("event").and_then(|event| event.get("tool_result"))
            != Some(&crate::conversation_event::tool_result_json(descriptor))
    {
        return Err(invalid());
    }
    memory(descriptor, &projection)?;
    Ok(Some(projection))
}

/// The line `bytes` of the log `frames` decoded, with its read-result
/// projection when it is a projection frame. `frame_use` says whether another
/// reader still needs the frame.
pub(crate) fn decode_frame(
    frames: &mut crate::log_frames::LogFrames<'_>,
    bytes: &str,
    frame_use: crate::log_frames::FrameUse,
) -> Result<(ConversationEnvelope, Option<ReadResultProjection>), ConversationEventError> {
    let envelope = frames.owned_envelope(bytes, frame_use)?;
    let projection = if is_projection_schema(envelope.schema_version) {
        let value = crate::canonical_checkpoint::strict_json(bytes.trim_end_matches('\n'))?;
        decode_projection(&value, &envelope.event)?
    } else {
        None
    };
    Ok((envelope, projection))
}

pub(crate) fn encode_frame(
    envelope: &ConversationEnvelope,
    projection: &ReadResultProjection,
) -> Result<String, ConversationEventError> {
    let mut physical = envelope.clone();
    physical.schema_version = crate::conversation_frame::CONVERSATION_SCHEMA_VERSION;
    let frame = encode_conversation_frame(&physical)?;
    let mut value: Value = serde_json::from_str(&frame).map_err(|_| invalid())?;
    value["schema_version"] = projection.frame_schema().into();
    value["read_projection"] = projection.wire_value()?;
    decode_projection(&value, &envelope.event)?;
    let mut encoded = serde_json::to_string(&value).map_err(|_| invalid())?;
    encoded.push('\n');
    if encoded.len() > EVENT_FRAME_MAX_BYTES {
        return Err(ConversationEventError::FrameTooLarge);
    }
    Ok(encoded)
}

async fn read_body(
    capability: &mut SessionChildCapability,
    descriptor: &ConversationToolResult,
    projection: &ReadResultProjection,
) -> Result<String, ConversationStorageError> {
    memory(descriptor, projection).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let bytes = usize::try_from(descriptor.stored_bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let file = capability
        .open_file_read_only(
            ManagedChildKind::ToolResults,
            &ManagedName::new(&descriptor.artifact_ref).map_err(|_| ConversationStorageError::InvalidMetadata)?,
        )
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if file
        .stat()
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?
        .size
        != descriptor.stored_bytes
    {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let body = file
        .read_to_end(bytes)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if body.len() != bytes || ContentHash::of(&body) != projection.artifact_sha256 {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let body = String::from_utf8(body).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if !body.starts_with(
        descriptor
            .preview
            .as_deref()
            .ok_or(ConversationStorageError::InvalidMetadata)?,
    ) {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    Ok(body)
}

pub(crate) async fn hydrate(
    store: &PrivateStore,
    history: &mut [HistoryTurn],
    pending: Vec<PendingReadResult>,
) -> Result<Vec<(usize, usize, usize)>, ConversationStorageError> {
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let mut capability = SessionChildCapability::init(store.handle().clone(), ".".to_owned(), Mode::ReadOnly)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let mut exact = Vec::new();
    for entry in pending {
        let result = history
            .get_mut(entry.turn)
            .and_then(HistoryTurn::execution_mut)
            .and_then(|execution| execution.tool_steps.get_mut(entry.step))
            .and_then(|step| step.tool_results.get_mut(entry.result))
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        if result.call.as_str() != entry.descriptor.call_id || result.tool_name.as_str() != entry.descriptor.tool_name {
            return Err(ConversationStorageError::InvalidMetadata);
        }
        let body = read_body(&mut capability, &entry.descriptor, &entry.projection).await?;
        if let Some(binding) = &entry.projection.image_artifact {
            let (_, images) = read_image_artifact(&mut capability, &binding.handle, Some(binding)).await?;
            if entry
                .projection
                .logical_memory
                .as_ref()
                .is_some_and(|memory| !memory.images().is_empty() && memory.images() != images)
            {
                return Err(ConversationStorageError::InvalidMetadata);
            }
        }
        if entry.projection.reader == ProjectionReader::Current {
            exact.push((entry.turn, entry.step, entry.result));
        }
        result.memory =
            memory(&entry.descriptor, &entry.projection).map_err(|_| ConversationStorageError::InvalidMetadata)?;
        result.output = body;
    }
    Ok(exact)
}

fn strict_images(bytes: &[u8]) -> Result<Vec<ToolImage>, ConversationStorageError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let value =
        crate::canonical_checkpoint::strict_json(text).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let rows = value.as_array().ok_or(ConversationStorageError::InvalidMetadata)?;
    if rows.is_empty() {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    rows.iter()
        .map(|row| {
            let row = row.as_object().ok_or(ConversationStorageError::InvalidMetadata)?;
            let typed = row.contains_key("type");
            let mime = match (row.get("mimeType"), row.get("mime_type")) {
                (Some(value), None) | (None, Some(value)) => value.as_str(),
                _ => None,
            }
            .ok_or(ConversationStorageError::InvalidMetadata)?;
            if row.len() != if typed { 3 } else { 2 }
                || (typed && row.get("type").and_then(Value::as_str) != Some("image"))
                || row
                    .keys()
                    .any(|key| !["type", "data", "mimeType", "mime_type"].contains(&key.as_str()))
            {
                return Err(ConversationStorageError::InvalidMetadata);
            }
            Ok(ToolImage {
                data: row
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or(ConversationStorageError::InvalidMetadata)?
                    .to_owned(),
                mime_type: mime.to_owned(),
            })
        })
        .collect()
}

async fn read_image_artifact(
    capability: &mut SessionChildCapability,
    handle: &str,
    expected: Option<&ImageArtifact>,
) -> Result<(ImageArtifact, Vec<ToolImage>), ConversationStorageError> {
    let invalid = || ConversationStorageError::InvalidMetadata;
    if !handle.starts_with("image-result-read_file-") {
        return Err(invalid());
    }
    let name = ManagedName::new(handle).map_err(|_| invalid())?;
    let stat = capability
        .stat_entry(ManagedChildKind::ToolResults, &name)
        .await
        .map_err(|_| invalid())?;
    let bytes = usize::try_from(stat.size).map_err(|_| invalid())?;
    if bytes > crate::store_types::MAX_SESSION_BYTES {
        return Err(ConversationStorageError::RawStateTooLarge);
    }
    if expected.is_some_and(|binding| binding.handle != handle || binding.encoded_bytes != bytes) {
        return Err(invalid());
    }
    let file = capability
        .open_file_read_only(ManagedChildKind::ToolResults, &name)
        .await
        .map_err(|_| invalid())?;
    if file.stat().await.map_err(|_| invalid())?.size != stat.size {
        return Err(invalid());
    }
    let data = file.read_to_end(bytes).await.map_err(|_| invalid())?;
    let sha256 = ContentHash::of(&data);
    if data.len() != bytes
        || !ArtifactHandle::new(handle, ".txt")
            .map_err(|_| invalid())?
            .matches_digest(&sha256)
        || expected.is_some_and(|binding| binding.sha256 != sha256)
    {
        return Err(invalid());
    }
    let images = strict_images(&data)?;
    Ok((
        ImageArtifact {
            handle: handle.to_owned(),
            sha256,
            encoded_bytes: bytes,
        },
        images,
    ))
}

fn inline_image_binding(
    memory: &ToolResultMemory,
    handle: &str,
) -> Result<Option<ImageArtifact>, ConversationStorageError> {
    if memory.images().is_empty() {
        return Ok(None);
    }
    let encoded = crate::execution_externalization::encode_tool_images(memory.images())
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    if encoded.len() > crate::store_types::MAX_SESSION_BYTES {
        return Err(ConversationStorageError::RawStateTooLarge);
    }
    Ok(Some(ImageArtifact {
        handle: handle.to_owned(),
        sha256: ContentHash::of(encoded.as_bytes()),
        encoded_bytes: encoded.len(),
    }))
}

pub(crate) async fn image_bindings(
    store: &PrivateStore,
    history: &DurableHistory,
) -> Result<ImageBindings, ConversationStorageError> {
    let mut bindings = ImageBindings::new();
    let mut capability = None;
    for result in history
        .turns()
        .iter()
        .filter_map(HistoryTurn::execution)
        .flat_map(|execution| &execution.tool_steps)
        .flat_map(|step| &step.tool_results)
    {
        if !has_images(&result.memory) {
            continue;
        }
        validate_image_result(result).map_err(|_| ConversationStorageError::InvalidMetadata)?;
        let physical = planned_result(result);
        let handle = physical
            .memory
            .image_handle()
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        let expected = inline_image_binding(&result.memory, handle)?;
        let (binding, images) = read_image_artifact(
            read_capability(store, &mut capability).await?,
            handle,
            expected.as_ref(),
        )
        .await?;
        if !result.memory.images().is_empty() && result.memory.images() != images.as_slice() {
            return Err(ConversationStorageError::InvalidMetadata);
        }
        bindings.insert(handle.to_owned(), binding);
    }
    Ok(bindings)
}

/// The read-only capability a check reads stored artifacts through, opened the first time one needs it.
async fn read_capability<'a>(
    store: &PrivateStore,
    capability: &'a mut Option<SessionChildCapability>,
) -> Result<&'a mut SessionChildCapability, ConversationStorageError> {
    let opened = match capability.take() {
        Some(opened) => opened,
        None => SessionChildCapability::init(store.handle().clone(), ".".to_owned(), Mode::ReadOnly)
            .await
            .map_err(|_| ConversationStorageError::InvalidMetadata)?,
    };
    Ok(capability.insert(opened))
}

pub(crate) async fn verify_checkpoint(
    store: &PrivateStore,
    checkpoint: &crate::durable_state::RecoveryCheckpoint,
) -> Result<(), ConversationStorageError> {
    let mut capability = None;
    for result in checkpoint
        .execution
        .tool_steps
        .iter()
        .flat_map(|step| &step.tool_results)
    {
        if has_images(&result.memory) {
            validate_image_result(result).map_err(|_| ConversationStorageError::InvalidMetadata)?;
            if result.memory.images().is_empty() {
                return Err(ConversationStorageError::InvalidMetadata);
            }
        }
        if result.memory.image_handle().is_some() || result.memory.output().handle().is_some() {
            let cap = read_capability(store, &mut capability).await?;
            if let Some(handle) = result.memory.image_handle() {
                let expected = inline_image_binding(&result.memory, handle)?;
                let (_, images) = read_image_artifact(cap, handle, expected.as_ref()).await?;
                if images.as_slice() != result.memory.images() {
                    return Err(ConversationStorageError::InvalidMetadata);
                }
            }
            if result.memory.output().handle().is_some() {
                let projected =
                    projection(result, &ImageBindings::new()).map_err(|_| ConversationStorageError::InvalidMetadata)?;
                let descriptor = crate::conversation_event::conversation_tool_result(&planned_result(result))
                    .map_err(|_| ConversationStorageError::InvalidMetadata)?;
                if read_body(cap, &descriptor, &projected).await? != result.output {
                    return Err(ConversationStorageError::InvalidMetadata);
                }
            }
        }
    }
    Ok(())
}

pub(crate) async fn verify_stored(
    store: &PrivateStore,
    history: &DurableHistory,
) -> Result<(), ConversationStorageError> {
    let mut capability = None;
    let mut bindings = ImageBindings::new();
    for turn in history.turns() {
        let Some(execution) = turn.execution() else {
            continue;
        };
        for result in execution.tool_steps.iter().flat_map(|step| &step.tool_results) {
            if let Some(handle) = result.memory.image_handle() {
                let expected = inline_image_binding(&result.memory, handle)?;
                let (binding, images) = read_image_artifact(
                    read_capability(store, &mut capability).await?,
                    handle,
                    expected.as_ref(),
                )
                .await?;
                if !result.memory.images().is_empty() && result.memory.images() != images.as_slice() {
                    return Err(ConversationStorageError::InvalidMetadata);
                }
                bindings.insert(handle.to_owned(), binding);
            }
            if result.memory.output().handle().is_none() {
                continue;
            }
            let projection = projection(result, &bindings).map_err(|_| ConversationStorageError::InvalidMetadata)?;
            let descriptor = crate::conversation_event::conversation_tool_result(result)
                .map_err(|_| ConversationStorageError::InvalidMetadata)?;
            let body = read_body(read_capability(store, &mut capability).await?, &descriptor, &projection).await?;
            if body != result.output {
                return Err(ConversationStorageError::InvalidMetadata);
            }
        }
    }
    Ok(())
}
