//! Conversation frames a session log writes beside its metadata record.

use serde::Deserialize;
use serde_json::{Map, Value};
use trogonai_harness_types::chat::{
    ArgumentIntegrity, ImageAttachment, IssuedCallId, Provenance, ProviderReplay, ToolCall,
};
use trogonai_harness_types::completion::MAX_CONVERSATION_IDENTITY_BYTES;
use trogonai_harness_types::execution::{ExecutionMemory, FileEvidence, PersistedSteering};
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CancellationOrigin, HistoryTurn, InterruptedHistoryTurn, InterruptedTerminalReason,
};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::result::{
    CommandOutputReplay, CommandProcessOutcome, CommittedFileContent, CommittedFilePresentation,
    TerminalActionPresentation,
};
use trogonai_harness_types::{ContentHash, ToolOutputFragment, TurnSummary, UnixMillis};

use crate::conversation_frame::{
    CONVERSATION_SCHEMA_VERSION, ConversationFrameError, MAX_CONVERSATION_ARGUMENTS_BYTES, MAX_CONVERSATION_PATH_BYTES,
    MAX_CONVERSATION_PREVIEW_BYTES, MAX_CONVERSATION_TEXT_BYTES,
};
use crate::conversation_transition::{
    ConversationStateView, ConversationTransitionEnvelope, ConversationTransitionError, ConversationTransitionEvent,
    validate_conversation_transition,
};
use crate::event_log::EVENT_FRAME_MAX_BYTES;
use crate::session_json::{committed_file_json, file_evidence_json};

/// Whether a tool result's artifact is complete on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactCompleteness {
    /// The whole result is available.
    Complete,
    /// Only part of it is.
    Partial,
    /// Whether it is complete is not known.
    Unknown,
}

impl ArtifactCompleteness {
    fn label(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Unknown => "unknown",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "complete" => Some(Self::Complete),
            "partial" => Some(Self::Partial),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Text in a conversation record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationText {
    /// What was said.
    pub text: String,
}

/// An assistant message in a conversation record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationAssistant {
    /// What the model said.
    pub text: String,
    /// The provider's own parts, when the route replays them.
    pub provider_replay: Option<ProviderReplay>,
    /// Whether this assistant message stands alone without tool calls.
    pub standalone_response: bool,
}

/// A user message in a conversation record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationUser {
    /// What the person said.
    pub text: String,
    /// Images handed to the model with the message.
    pub images: Vec<ImageAttachment>,
    /// Which work unit this turn belongs to.
    pub work_id: Option<String>,
    /// The id a client was told this message goes by, when one was. Only
    /// written when present, so a record without one reads the same as
    /// before ids were kept.
    pub message_id: Option<String>,
    /// The prompts a client named that this turn answers. Only written when
    /// there are any.
    pub operations: Vec<trogonai_harness_types::TurnOperation>,
}

/// A tool call in a conversation record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationToolCall {
    /// Which call this is.
    pub call_id: String,
    /// Which tool was invoked.
    pub tool_name: String,
    /// The arguments as the model wrote them.
    pub arguments_json: String,
    /// Whether the arguments are well formed.
    pub argument_integrity: ArgumentIntegrity,
    /// The id the call was first announced under.
    pub provisional_id: Option<String>,
    /// The provider's id for the call, when the runtime renamed it.
    pub issued_as: Option<IssuedCallId>,
    /// The result the provider returned, when it ran the tool.
    pub provider_result: Option<String>,
    /// Whether the call id on the wire was usable.
    pub final_identity: FinalToolIdentity,
    /// Who ran the call.
    pub provenance: ToolExecutionProvenance,
}

/// Whether a tool call's identity on the wire was usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FinalToolIdentity {
    /// The id was usable.
    #[default]
    Valid,
    /// No id field.
    Absent,
    /// An empty id.
    Empty,
    /// An id that was not a string.
    WrongType,
}

impl FinalToolIdentity {
    fn label(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Absent => "absent",
            Self::Empty => "empty",
            Self::WrongType => "wrong_type",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "valid" => Some(Self::Valid),
            "absent" => Some(Self::Absent),
            "empty" => Some(Self::Empty),
            "wrong_type" => Some(Self::WrongType),
            _ => None,
        }
    }
}

/// Who executed a tool call on the conversation wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolExecutionProvenance {
    /// The runtime ran the call locally.
    #[default]
    TrogonaiLocal,
    /// The provider ran it server-side.
    ProviderExecuted,
}

impl ToolExecutionProvenance {
    fn label(self) -> &'static str {
        match self {
            Self::TrogonaiLocal => "trogonai_local",
            Self::ProviderExecuted => "provider_executed",
        }
    }

    fn from_call(call: &ToolCall) -> Self {
        match call.provenance {
            Provenance::Local => Self::TrogonaiLocal,
            Provenance::ProviderExecuted { .. } => Self::ProviderExecuted,
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "trogonai_local" => Some(Self::TrogonaiLocal),
            "provider_executed" => Some(Self::ProviderExecuted),
            _ => None,
        }
    }
}

/// A tool result in a conversation record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationToolResult {
    /// Which call this answers.
    pub call_id: String,
    /// Which tool ran.
    pub tool_name: String,
    /// Whether it worked.
    pub status: PersistedToolStatus,
    /// Where the full result lives.
    pub artifact_ref: String,
    /// Where tool images were saved.
    pub tool_image_handle: Option<String>,
    /// Structured values and resource links retained from the result.
    pub output_fragments: Vec<ToolOutputFragment>,
    /// Size of the result before anything was done to it.
    pub output_bytes: Option<u64>,
    /// Size of what was kept.
    pub stored_bytes: u64,
    /// Whether the artifact is complete.
    pub completeness: ArtifactCompleteness,
    /// An excerpt shown in place of the full result.
    pub preview: Option<String>,
    /// Whether the provider ran the tool.
    pub provider_native: bool,
    /// Host review feedback retained for the agent, not security evidence.
    pub review_feedback: bool,
    /// When the result was recorded.
    pub created_at_ms: i64,
    /// What the user said when asked to allow the call.
    pub permission_feedback: Vec<String>,
    /// The file change the call committed.
    pub committed_file_presentation: Option<CommittedFilePresentation>,
    /// Where command output replay lives.
    pub command_replay_ref: Option<String>,
    /// Size of the framed replay behind that handle.
    pub command_replay_bytes: Option<u64>,
    /// How the command's process ended.
    pub command_process_presentation: Option<CommandProcessOutcome>,
    /// How a terminal action ended.
    pub terminal_action_presentation: Option<TerminalActionPresentation>,
}

/// A turn that stopped before it finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationInterruption {
    /// Why it stopped.
    pub reason: InterruptedTerminalReason,
    /// What the model had said by then.
    pub partial_text: Option<String>,
    /// Where command output replay lives.
    pub command_replay_ref: Option<String>,
    /// Size of the framed replay behind that handle.
    pub command_replay_bytes: Option<u64>,
    /// The artifact a cancelled command wrote.
    pub command_artifact_ref: Option<String>,
    /// Files the turn touched.
    pub files: Vec<FileEvidence>,
    /// How long the turn took.
    pub turn_summary: Option<TurnSummary>,
    /// What stopped the turn.
    pub cancellation_origin: CancellationOrigin,
    /// The digest of the agent definition the turn ran under, if it ran under one.
    pub definition: Option<ContentHash>,
}

/// A turn that finished normally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationTurnCompleted {
    /// Files the turn touched.
    pub files: Vec<FileEvidence>,
    /// How long the turn took.
    pub turn_summary: Option<TurnSummary>,
    /// The digest of the agent definition the turn ran under, if it ran under one.
    pub definition: Option<ContentHash>,
}

/// A checkpoint written into the conversation log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationCheckpoint {
    /// How far back this checkpoint reaches.
    pub covers_through_seq: u64,
    /// What the checkpoint says.
    pub summary: String,
}

/// Trusted context retained independently of tool output and user speech.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationContextState {
    /// Admitted context updates with their execution boundaries.
    pub notes: Vec<trogonai_harness_types::context_note::PersistedContextNote>,
    /// Captured initial runtime context, when present.
    pub initial_runtime_context: Option<trogonai_harness_types::context_note::CapturedRuntimeContext>,
}

/// One thing that happened in a conversation frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationEvent {
    /// Canonical component state published without a conversation turn.
    ComponentPublication,
    /// One external datum at its causal execution boundary.
    ExternalObservation(trogonai_harness_types::external_observation::ExternalObservation),
    /// Provenance-bearing external data anchored to its original turn.
    ExternalObservations(Vec<trogonai_harness_types::external_observation::PersistedExternalObservation>),
    /// A completed reply reports usage independently of history.
    ReplyUsage(crate::reply_usage::ReplyUsage),
    /// The task contract the session is held to, its baseline and the claims spent.
    TaskContract(Box<crate::task_contract::TaskContractRecord>),
    /// The transcript an accepted model call was sent in place of the assembled one.
    TranscriptAdopted(Box<crate::adopted_transcript::AdoptedTranscriptRecord>),
    /// Runtime-authored context, never user steering.
    ContextState(ConversationContextState),
    /// A person spoke.
    User(ConversationUser),
    /// The model answered.
    Assistant(ConversationAssistant),
    /// A tool was invoked.
    ToolCall(ConversationToolCall),
    /// A tool answered.
    ToolResult(Box<ConversationToolResult>),
    /// The person steered without a full turn.
    Steering(ConversationText),
    /// A turn finished normally.
    TurnCompleted(ConversationTurnCompleted),
    /// A turn stopped early.
    Interrupted(ConversationInterruption),
    /// A checkpoint was written.
    ContextCheckpoint(ConversationCheckpoint),
}

/// Cumulative compatibility counters, including receipts preceding this frame.
///
/// These counters carry no provider reply identity or billing/cache evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompatibilityUsageTotals {
    /// Accepted cumulative session input tokens.
    pub input_tokens: u64,
    /// Accepted cumulative session output tokens.
    pub output_tokens: u64,
}

impl CompatibilityUsageTotals {
    pub(crate) fn from_state(
        state: &crate::durable_state::DurableSessionState,
    ) -> Result<Self, ConversationEventError> {
        let reported = state.reply_usage.total();
        if state.total_input_tokens < reported.input_tokens.unwrap_or(0)
            || state.total_output_tokens < reported.output_tokens.unwrap_or(0)
        {
            return Err(ConversationEventError::InvalidEvent("compatibility-usage-totals"));
        }
        Ok(Self {
            input_tokens: state.total_input_tokens,
            output_tokens: state.total_output_tokens,
        })
    }
}

pub(crate) fn parse_compatibility_usage_totals(
    object: &Map<String, Value>,
    schema_version: u8,
    event: &Value,
) -> Result<Option<CompatibilityUsageTotals>, ConversationEventError> {
    let Some(value) = object.get("compatibility_usage_totals") else {
        return Ok(None);
    };
    if schema_version != crate::conversation_frame::ACCOUNTING_CONVERSATION_SCHEMA_VERSION
        || ![
            "turn_completed",
            "interrupted",
            "context_checkpoint",
            "component_publication",
        ]
        .iter()
        .any(|name| event.get(*name).is_some())
    {
        return Err(ConversationEventError::InvalidFrame);
    }
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|_| ConversationEventError::InvalidFrame)
}

/// One conversation frame, typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationEnvelope {
    /// Accepted totals at this frame, independent of provider-reply evidence.
    pub compatibility_usage_totals: Option<CompatibilityUsageTotals>,
    /// The schema the frame was written under.
    pub schema_version: u8,
    /// Where the frame sits in the log.
    pub seq: u64,
    /// When the frame was written.
    pub timestamp_ms: i64,
    /// What happened.
    pub event: ConversationEvent,
}

/// Why a conversation event could not be written or read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ConversationEventError {
    /// What the event carries is not a conversation record.
    #[error("what the event carries is not a conversation record (rule={0})")]
    InvalidEvent(&'static str),
    /// One frame holds more bytes than a frame may.
    #[error("one frame holds more bytes than a frame may")]
    FrameTooLarge,
    /// A tool result names no artifact.
    #[error("a tool result names no artifact")]
    ArtifactRequired,
    /// A compacted summary cannot be projected without a sequence.
    #[error("a compacted summary cannot be projected without a sequence")]
    CheckpointRequiresSequence,
    /// The line is not a conversation frame this runtime reads.
    #[error("the line is not a conversation frame this trogonai reads")]
    InvalidFrame,
}

impl From<ConversationFrameError> for ConversationEventError {
    fn from(error: ConversationFrameError) -> Self {
        match error {
            ConversationFrameError::InvalidFrame => Self::InvalidFrame,
            ConversationFrameError::FrameTooLarge => Self::FrameTooLarge,
            ConversationFrameError::TruncatedFrame => Self::InvalidFrame,
        }
    }
}

impl From<ConversationTransitionError> for ConversationEventError {
    fn from(error: ConversationTransitionError) -> Self {
        match error {
            ConversationTransitionError::InvalidConversationEvent => Self::InvalidEvent("transition"),
            _ => Self::InvalidEvent("transition"),
        }
    }
}

/// Writes one conversation frame, including the newline that ends it.
///
/// # Errors
///
/// Returns [`ConversationEventError::InvalidEvent`] when the envelope would
/// break shape rules, and [`ConversationEventError::FrameTooLarge`] when the
/// encoded line exceeds the ceiling.
/// Projected read frames require the native artifact-bearing writer and are refused here.
pub fn encode_conversation_frame(envelope: &ConversationEnvelope) -> Result<String, ConversationEventError> {
    if crate::logical_read::is_projection_schema(envelope.schema_version) {
        return Err(ConversationEventError::InvalidFrame);
    }
    if !(CONVERSATION_SCHEMA_VERSION..=crate::conversation_frame::MAX_CONVERSATION_SCHEMA_VERSION)
        .contains(&envelope.schema_version)
        || envelope.seq == 0
        || envelope.timestamp_ms < 0
    {
        return Err(ConversationEventError::InvalidEvent("envelope-header"));
    }
    validate_event_shape(&envelope.event, envelope.schema_version)?;
    let payload = envelope_json(envelope);
    let event = payload
        .get("event")
        .ok_or(ConversationEventError::InvalidEvent("envelope-json"))?;
    parse_compatibility_usage_totals(&payload, envelope.schema_version, event)?;
    let mut json =
        serde_json::to_string(&payload).map_err(|_| ConversationEventError::InvalidEvent("envelope-json"))?;
    json.push('\n');
    if json.len() > EVENT_FRAME_MAX_BYTES {
        return Err(ConversationEventError::FrameTooLarge);
    }
    Ok(json)
}

/// Reads one conversation frame back as a typed physical envelope.
///
/// Read projections are validated but require the native session reader to hydrate
/// logical history. They cannot be re-encoded through the physical envelope API.
///
/// # Errors
///
/// Returns [`ConversationEventError::InvalidFrame`] when the bytes are not a
/// frame this runtime reads.
pub fn decode_conversation_envelope(bytes: &str) -> Result<ConversationEnvelope, ConversationEventError> {
    decode_conversation_envelope_and_value(bytes).map(|(envelope, _)| envelope)
}

/// Decodes one frame and keeps the JSON it was parsed from, for callers that
/// inspect fields the typed envelope does not carry.
pub(crate) fn decode_conversation_envelope_and_value(
    bytes: &str,
) -> Result<(ConversationEnvelope, Value), ConversationEventError> {
    let payload = frame_payload(bytes)?;
    let value = crate::canonical_checkpoint::decode_json(payload)?;
    let envelope = parse_envelope(&value)?;
    Ok((envelope, value))
}

/// The JSON text of one frame, once the line is shaped like a frame at all.
pub(crate) fn frame_payload(bytes: &str) -> Result<&str, ConversationEventError> {
    if bytes.is_empty() || bytes.len() > EVENT_FRAME_MAX_BYTES || !bytes.ends_with('\n') {
        return Err(ConversationEventError::InvalidFrame);
    }
    Ok(bytes.trim_end_matches('\n'))
}

/// Appends the conversation events one history turn projects to.
///
/// The caller owns the destination list; event payloads borrow from `turn`.
///
/// # Errors
///
/// Returns [`ConversationEventError::ArtifactRequired`] when a tool result has
/// images but no handle, and [`ConversationEventError::CheckpointRequiresSequence`]
/// for a compacted summary turn.
pub fn append_history_turn_conversation_events(
    events: &mut Vec<ConversationEvent>,
    turn: &HistoryTurn,
) -> Result<(), ConversationEventError> {
    let initial_len = events.len();
    let result = match turn {
        HistoryTurn::Assistant(entry) => append_assistant_turn(events, entry.as_ref()),
        HistoryTurn::Interrupted(entry) => append_interrupted_turn(events, entry.as_ref()),
        HistoryTurn::CompactedSummary(_) => Err(ConversationEventError::CheckpointRequiresSequence),
    };
    if result.is_err() {
        events.truncate(initial_len);
    }
    result
}

/// Checks whether one typed envelope may follow the log so far.
///
/// # Errors
///
/// Returns [`ConversationTransitionError`] when the frame would break ordering,
/// tool-call pairing, or checkpoint safety.
pub fn validate_envelope_transition(
    state: &ConversationStateView,
    envelope: &ConversationEnvelope,
) -> Result<(), ConversationTransitionError> {
    validate_conversation_transition(state, &transition_envelope(envelope))
}

fn transition_envelope(envelope: &ConversationEnvelope) -> ConversationTransitionEnvelope {
    ConversationTransitionEnvelope {
        schema_version: envelope.schema_version,
        seq: envelope.seq,
        timestamp_ms: envelope.timestamp_ms,
        event: match &envelope.event {
            ConversationEvent::User(_) => ConversationTransitionEvent::User,
            ConversationEvent::Assistant(_) => ConversationTransitionEvent::Assistant,
            ConversationEvent::ToolCall(call) => ConversationTransitionEvent::ToolCall {
                call_id: call.call_id.clone(),
            },
            ConversationEvent::ToolResult(result) => ConversationTransitionEvent::ToolResult {
                call_id: result.call_id.clone(),
                tool_name: result.tool_name.clone(),
            },
            ConversationEvent::ComponentPublication => ConversationTransitionEvent::ComponentPublication,
            ConversationEvent::ReplyUsage(_) => ConversationTransitionEvent::ReplyUsage,
            ConversationEvent::TaskContract(_) => ConversationTransitionEvent::TaskContract,
            ConversationEvent::TranscriptAdopted(_) => ConversationTransitionEvent::TranscriptAdopted,
            ConversationEvent::ContextState(_)
            | ConversationEvent::ExternalObservation(_)
            | ConversationEvent::ExternalObservations(_) => ConversationTransitionEvent::ContextState,
            ConversationEvent::Steering(_) => ConversationTransitionEvent::Steering,
            ConversationEvent::TurnCompleted(_) => ConversationTransitionEvent::TurnCompleted,
            ConversationEvent::Interrupted(_) => ConversationTransitionEvent::Interrupted,
            ConversationEvent::ContextCheckpoint(checkpoint) => ConversationTransitionEvent::ContextCheckpoint {
                covers_through_seq: checkpoint.covers_through_seq,
            },
        },
    }
}

fn append_assistant_turn(
    events: &mut Vec<ConversationEvent>,
    entry: &AssistantHistoryTurn,
) -> Result<(), ConversationEventError> {
    events.push(ConversationEvent::User(ConversationUser {
        text: entry.user.text.clone(),
        images: entry.user.images.clone(),
        work_id: entry.user.work_id.as_ref().map(|id| id.as_str().to_owned()),
        message_id: entry.user.message_id.as_ref().map(|id| id.as_str().to_owned()),
        operations: entry.user.operations.clone(),
    }));
    append_execution_conversation_events(events, &entry.execution)?;
    let follows_standalone = entry
        .execution
        .tool_steps
        .last()
        .is_some_and(|step| step.tool_calls.is_empty());
    if !entry.assistant.is_empty() || entry.provider_replay.is_some() || follows_standalone {
        events.push(ConversationEvent::Assistant(ConversationAssistant {
            text: entry.assistant.clone(),
            provider_replay: entry.provider_replay.clone(),
            standalone_response: false,
        }));
    }
    events.push(ConversationEvent::TurnCompleted(ConversationTurnCompleted {
        files: entry.execution.files.clone(),
        turn_summary: entry.execution.turn_summary,
        definition: entry.definition,
    }));
    Ok(())
}

fn append_interrupted_turn(
    events: &mut Vec<ConversationEvent>,
    entry: &InterruptedHistoryTurn,
) -> Result<(), ConversationEventError> {
    events.push(ConversationEvent::User(ConversationUser {
        text: entry.user.text.clone(),
        images: entry.user.images.clone(),
        work_id: entry.user.work_id.as_ref().map(|id| id.as_str().to_owned()),
        message_id: entry.user.message_id.as_ref().map(|id| id.as_str().to_owned()),
        operations: entry.user.operations.clone(),
    }));
    append_execution_conversation_events(events, &entry.execution)?;
    if let Some(call) = &entry.tool_call {
        if entry
            .execution
            .tool_steps
            .last()
            .is_some_and(|step| step.tool_calls.is_empty())
        {
            events.push(ConversationEvent::Assistant(ConversationAssistant {
                text: String::new(),
                provider_replay: None,
                standalone_response: false,
            }));
        }
        events.push(ConversationEvent::ToolCall(conversation_tool_call(call)));
    }
    events.push(ConversationEvent::Interrupted(ConversationInterruption {
        reason: entry.terminal_reason,
        cancellation_origin: entry.cancellation_origin,
        partial_text: entry.assistant.clone(),
        command_replay_ref: interrupted_command_replay_ref(entry),
        command_replay_bytes: interrupted_command_replay_bytes(entry),
        command_artifact_ref: entry
            .cancelled_command
            .as_ref()
            .and_then(|presentation| presentation.command_artifact_handle.clone()),
        files: entry.execution.files.clone(),
        turn_summary: entry.execution.turn_summary,
        definition: entry.definition,
    }));
    Ok(())
}

fn append_external_boundary(
    events: &mut Vec<ConversationEvent>,
    execution: &ExecutionMemory,
    index: &mut usize,
    boundary: usize,
) {
    while let Some(entry) = execution.external_observations.get(*index)
        && entry.after_tool_steps == boundary
    {
        events.push(ConversationEvent::ExternalObservation(entry.observation.clone()));
        *index += 1;
    }
}

fn append_execution_conversation_events(
    events: &mut Vec<ConversationEvent>,
    execution: &ExecutionMemory,
) -> Result<(), ConversationEventError> {
    if !execution.external_observations.is_empty() {
        trogonai_harness_types::external_observation::validate_external_observations(
            &execution.external_observations,
            execution.tool_steps.len(),
        )
        .map_err(|_| ConversationEventError::InvalidFrame)?;
    }
    if !execution.context_notes.is_empty() || execution.initial_runtime_context.is_some() {
        events.push(ConversationEvent::ContextState(ConversationContextState {
            notes: execution.context_notes.clone(),
            initial_runtime_context: execution.initial_runtime_context.clone(),
        }));
    }
    let mut external_index = 0usize;
    append_external_boundary(events, execution, &mut external_index, 0);
    let mut steering_index = 0usize;
    while steering_index < execution.steering.len() && execution.steering[steering_index].after_tool_steps == 0 {
        append_steering_conversation_events(events, &execution.steering[steering_index]);
        steering_index += 1;
    }
    for (step_index, step) in execution.tool_steps.iter().enumerate() {
        let assistant = step.assistant.as_deref().unwrap_or("");
        let follows_standalone = step_index > 0 && execution.tool_steps[step_index - 1].tool_calls.is_empty();
        if !assistant.is_empty() || step.provider_replay.is_some() || follows_standalone {
            events.push(ConversationEvent::Assistant(ConversationAssistant {
                text: assistant.to_owned(),
                provider_replay: step.provider_replay.clone(),
                standalone_response: step.tool_calls.is_empty(),
            }));
        }
        for call in &step.tool_calls {
            events.push(ConversationEvent::ToolCall(conversation_tool_call(call)));
        }
        for result in &step.tool_results {
            events.push(ConversationEvent::ToolResult(Box::new(conversation_tool_result(
                result,
            )?)));
        }
        let completed_steps = step_index + 1;
        append_external_boundary(events, execution, &mut external_index, completed_steps);
        while steering_index < execution.steering.len()
            && execution.steering[steering_index].after_tool_steps == completed_steps
        {
            append_steering_conversation_events(events, &execution.steering[steering_index]);
            steering_index += 1;
        }
    }
    if steering_index != execution.steering.len() {
        return Err(ConversationEventError::InvalidEvent("steering-boundary"));
    }
    Ok(())
}

fn append_steering_conversation_events(events: &mut Vec<ConversationEvent>, steering: &PersistedSteering) {
    if let Some(assistant) = steering.assistant_prefix.as_deref()
        && !assistant.is_empty()
    {
        events.push(ConversationEvent::Assistant(ConversationAssistant {
            text: assistant.to_owned(),
            provider_replay: None,
            standalone_response: false,
        }));
    }
    if !steering.text.is_empty() {
        events.push(ConversationEvent::Steering(ConversationText {
            text: steering.text.clone(),
        }));
    }
}

fn conversation_tool_call(call: &ToolCall) -> ConversationToolCall {
    ConversationToolCall {
        call_id: call.id.as_str().to_owned(),
        tool_name: call.name.as_str().to_owned(),
        arguments_json: call.arguments_json.clone(),
        argument_integrity: call.argument_integrity(),
        provisional_id: call.provisional_id.as_ref().map(|id| id.as_str().to_owned()),
        issued_as: call.issued_as.clone(),
        provider_result: call.provider_result().map(str::to_owned),
        final_identity: FinalToolIdentity::Valid,
        provenance: ToolExecutionProvenance::from_call(call),
    }
}

pub(crate) fn conversation_tool_result(
    result: &PersistedToolResult,
) -> Result<ConversationToolResult, ConversationEventError> {
    let memory = &result.memory;
    let artifact_ref = result_artifact_ref(result).ok_or(ConversationEventError::ArtifactRequired)?;
    if memory.has_images() && memory.image_handle().is_none() {
        return Err(ConversationEventError::ArtifactRequired);
    }
    let output_bytes = u64::try_from(memory.output_bytes())
        .map_err(|_| ConversationEventError::InvalidEvent("tool-result-output-bytes"))?;
    let stored_bytes = u64::try_from(memory.stored_output_bytes())
        .map_err(|_| ConversationEventError::InvalidEvent("tool-result-stored-bytes"))?;
    let preview = memory.output().preview().map(str::to_owned).or_else(|| {
        if memory.output().handle().is_none() && result.output.len() <= MAX_CONVERSATION_PREVIEW_BYTES {
            Some(result.output.clone())
        } else {
            None
        }
    });
    Ok(ConversationToolResult {
        call_id: result.call.as_str().to_owned(),
        tool_name: result.tool_name.as_str().to_owned(),
        status: result.status,
        artifact_ref: artifact_ref.to_owned(),
        tool_image_handle: memory.image_handle().map(str::to_owned),
        output_fragments: memory.output_fragments().to_vec(),
        output_bytes: Some(output_bytes),
        stored_bytes,
        completeness: if memory.was_truncated() {
            ArtifactCompleteness::Partial
        } else {
            ArtifactCompleteness::Complete
        },
        preview,
        provider_native: result.provider_native,
        review_feedback: result.review_feedback,
        created_at_ms: result.created_at.map(UnixMillis::as_millis).unwrap_or(0),
        permission_feedback: result.permission_feedback.clone(),
        committed_file_presentation: memory.committed_file().cloned(),
        command_replay_ref: result_command_replay_ref(result).map(str::to_owned),
        command_replay_bytes: result_command_replay_bytes(result),
        command_process_presentation: memory.command_process(),
        terminal_action_presentation: memory.terminal_action(),
    })
}

fn result_artifact_ref(result: &PersistedToolResult) -> Option<&str> {
    if let Some(handle) = result.memory.output().handle() {
        return Some(handle);
    }
    result
        .memory
        .artifacts()
        .and_then(|artifacts| artifacts.command_output_replay.as_ref())
        .and_then(|replay| match replay {
            CommandOutputReplay::Available(descriptor) => Some(descriptor.handle.as_str()),
            CommandOutputReplay::Unavailable => None,
        })
}

fn result_command_replay_ref(result: &PersistedToolResult) -> Option<&str> {
    result
        .memory
        .artifacts()
        .and_then(|artifacts| artifacts.command_output_replay.as_ref())
        .and_then(|replay| match replay {
            CommandOutputReplay::Available(descriptor) => Some(descriptor.handle.as_str()),
            CommandOutputReplay::Unavailable => None,
        })
}

fn result_command_replay_bytes(result: &PersistedToolResult) -> Option<u64> {
    result
        .memory
        .artifacts()
        .and_then(|artifacts| artifacts.command_output_replay.as_ref())
        .and_then(|replay| match replay {
            CommandOutputReplay::Available(descriptor) => u64::try_from(descriptor.framed_bytes).ok(),
            CommandOutputReplay::Unavailable => None,
        })
}

fn interrupted_command_replay_ref(entry: &InterruptedHistoryTurn) -> Option<String> {
    entry
        .cancelled_command
        .as_ref()
        .and_then(|presentation| presentation.output_replay.as_ref())
        .and_then(|replay| match replay {
            CommandOutputReplay::Available(descriptor) => Some(descriptor.handle.clone()),
            CommandOutputReplay::Unavailable => None,
        })
}

fn interrupted_command_replay_bytes(entry: &InterruptedHistoryTurn) -> Option<u64> {
    entry
        .cancelled_command
        .as_ref()
        .and_then(|presentation| presentation.output_replay.as_ref())
        .and_then(|replay| match replay {
            CommandOutputReplay::Available(descriptor) => u64::try_from(descriptor.framed_bytes).ok(),
            CommandOutputReplay::Unavailable => None,
        })
}

fn validate_event_shape(event: &ConversationEvent, schema_version: u8) -> Result<(), ConversationEventError> {
    match event {
        ConversationEvent::User(user) => {
            validate_conversation_text(&user.text)?;
            if user.images.len() > 128 {
                return Err(ConversationEventError::InvalidEvent("user-images-count"));
            }
            for image in &user.images {
                validate_conversation_path(&image.path)?;
                if image.media_type.is_empty() || image.media_type.len() > MAX_CONVERSATION_IDENTITY_BYTES {
                    return Err(ConversationEventError::InvalidEvent("user-image-field"));
                }
            }
            if let Some(work_id) = &user.work_id {
                validate_conversation_identity(work_id)?;
            }
        }
        ConversationEvent::Assistant(assistant) => {
            if schema_version == 1 && (assistant.text.is_empty() || assistant.provider_replay.is_some()) {
                return Err(ConversationEventError::InvalidEvent("assistant-schema-v1"));
            }
            validate_optional_conversation_text(&assistant.text)?;
            if let Some(replay) = &assistant.provider_replay {
                validate_conversation_identity(replay.source.model.as_str())?;
                if replay.parts_json.is_empty() || replay.parts_json.len() > ProviderReplay::MAX_BYTES {
                    return Err(ConversationEventError::InvalidEvent("assistant-replay-parts"));
                }
            }
        }
        ConversationEvent::ComponentPublication
        | ConversationEvent::ReplyUsage(_)
        | ConversationEvent::TaskContract(_)
        | ConversationEvent::TranscriptAdopted(_) => {
            if schema_version < 2 {
                return Err(ConversationEventError::InvalidFrame);
            }
        }
        ConversationEvent::ExternalObservation(observation) => {
            if schema_version != 4 {
                return Err(ConversationEventError::InvalidFrame);
            }
            observation
                .validate()
                .map_err(|_| ConversationEventError::InvalidFrame)?;
        }
        ConversationEvent::ExternalObservations(observations) => {
            if schema_version != 3 || observations.is_empty() {
                return Err(ConversationEventError::InvalidFrame);
            }
            trogonai_harness_types::external_observation::validate_external_observations(observations, usize::MAX)
                .map_err(|_| ConversationEventError::InvalidFrame)?;
        }
        ConversationEvent::ContextState(context) => {
            if schema_version < 2 {
                return Err(ConversationEventError::InvalidFrame);
            }
            for note in &context.notes {
                validate_conversation_text(&note.note.render())?;
            }
        }
        ConversationEvent::Steering(text) => validate_conversation_text(&text.text)?,
        ConversationEvent::ToolCall(call) => {
            validate_conversation_identity(&call.call_id)?;
            validate_conversation_identity(&call.tool_name)?;
            if call.arguments_json.is_empty() || call.arguments_json.len() > MAX_CONVERSATION_ARGUMENTS_BYTES {
                return Err(ConversationEventError::InvalidEvent("tool-call-arguments"));
            }
            if let Some(value) = &call.provisional_id {
                validate_conversation_identity(value)?;
            }
            if let Some(issued) = &call.issued_as {
                validate_conversation_identity(issued.id.as_str())?;
                validate_conversation_identity(issued.source.model.as_str())?;
            }
            if let Some(value) = &call.provider_result
                && value.len() > MAX_CONVERSATION_ARGUMENTS_BYTES
            {
                return Err(ConversationEventError::InvalidEvent("tool-call-provider-result"));
            }
        }
        ConversationEvent::ToolResult(result) => {
            if result.review_feedback
                && (!matches!(
                    result.status,
                    PersistedToolStatus::Failure | PersistedToolStatus::Denied
                ) || result.provider_native)
            {
                return Err(ConversationEventError::InvalidEvent("tool-result-review-feedback"));
            }
            validate_conversation_identity(&result.call_id)?;
            validate_conversation_identity(&result.tool_name)?;
            validate_conversation_identity(&result.artifact_ref)?;
            if let Some(preview) = &result.preview
                && preview.len() > MAX_CONVERSATION_PREVIEW_BYTES
            {
                return Err(ConversationEventError::InvalidEvent("tool-result-preview"));
            }
            if let Some(handle) = &result.tool_image_handle {
                validate_conversation_identity(handle)?;
            }
            if result.created_at_ms < 0 {
                return Err(ConversationEventError::InvalidEvent("tool-result-created-at"));
            }
            for feedback in &result.permission_feedback {
                validate_optional_conversation_text(feedback)?;
            }
            if let Some(presentation) = &result.committed_file_presentation {
                if !presentation.full_view_source_is_valid() {
                    return Err(ConversationEventError::InvalidEvent("file-review-source"));
                }
                if let Some(rows) = &presentation.review_lines {
                    let lifecycle = presentation
                        .lifecycle_id
                        .as_ref()
                        .ok_or(ConversationEventError::InvalidEvent("file-review-lifecycle"))?;
                    if lifecycle.call.as_str() != result.call_id {
                        return Err(ConversationEventError::InvalidEvent("file-review-lifecycle"));
                    }
                    match rows {
                        trogonai_harness_types::CommittedFileReview::Inline(rows) => {
                            for row in rows {
                                validate_optional_conversation_text(row.text())?;
                            }
                        }
                        trogonai_harness_types::CommittedFileReview::Artifact(artifact) => {
                            validate_conversation_identity(&artifact.handle)?;
                            if !artifact.handle.starts_with("diff-review-") || artifact.length > 4 * 1024 * 1024 {
                                return Err(ConversationEventError::InvalidEvent("file-review-artifact"));
                            }
                        }
                    }
                }
                validate_conversation_path(&presentation.path)?;
                for line in &presentation.lines {
                    validate_optional_conversation_text(line.text())?;
                }
                if let Some(content) = &presentation.previous_content {
                    validate_committed_file_content(content)?;
                }
                if let Some(content) = &presentation.after_content {
                    validate_committed_file_content(content)?;
                }
            }
            if result.command_replay_ref.is_some() != result.command_replay_bytes.is_some() {
                return Err(ConversationEventError::InvalidEvent("tool-result-command-replay-pair"));
            }
            if let Some(handle) = &result.command_replay_ref {
                validate_conversation_identity(handle)?;
            }
        }
        ConversationEvent::Interrupted(interrupted) => {
            if let Some(text) = &interrupted.partial_text {
                validate_optional_conversation_text(text)?;
            }
            if interrupted.command_replay_ref.is_some() != interrupted.command_replay_bytes.is_some() {
                return Err(ConversationEventError::InvalidEvent("interrupted-command-replay-pair"));
            }
            if let Some(handle) = &interrupted.command_replay_ref {
                validate_conversation_identity(handle)?;
            }
            if let Some(handle) = &interrupted.command_artifact_ref {
                validate_conversation_identity(handle)?;
            }
            validate_conversation_files(&interrupted.files)?;
        }
        ConversationEvent::ContextCheckpoint(checkpoint) => {
            validate_conversation_text(&checkpoint.summary)?;
        }
        ConversationEvent::TurnCompleted(completed) => {
            validate_conversation_files(&completed.files)?;
        }
    }
    Ok(())
}

fn validate_conversation_files(files: &[FileEvidence]) -> Result<(), ConversationEventError> {
    for file in files {
        validate_conversation_path(&file.path)?;
        if let Some(path) = &file.new_path {
            validate_conversation_path(path)?;
        }
        validate_conversation_identity(file.call.as_str())?;
        validate_conversation_identity(file.tool_name.as_str())?;
    }
    Ok(())
}

fn validate_conversation_path(path: &str) -> Result<(), ConversationEventError> {
    if path.is_empty() || path.len() > MAX_CONVERSATION_PATH_BYTES {
        return Err(ConversationEventError::InvalidEvent("file-path"));
    }
    Ok(())
}

fn validate_conversation_text(text: &str) -> Result<(), ConversationEventError> {
    if text.is_empty() {
        return Err(ConversationEventError::InvalidEvent("text-empty"));
    }
    validate_optional_conversation_text(text)
}

fn validate_optional_conversation_text(text: &str) -> Result<(), ConversationEventError> {
    if text.len() > MAX_CONVERSATION_TEXT_BYTES {
        return Err(ConversationEventError::InvalidEvent("text-field"));
    }
    Ok(())
}

fn validate_conversation_identity(value: &str) -> Result<(), ConversationEventError> {
    if value.is_empty() || value.len() > MAX_CONVERSATION_IDENTITY_BYTES {
        return Err(ConversationEventError::InvalidEvent("identity"));
    }
    Ok(())
}

/// Bounds a whole-file snapshot carried in a conversation frame.
///
/// A snapshot still held beside the change is bounded like any other text
/// field; one spilled to an artifact is already bounded by its preview, so
/// only the handle naming the artifact and that preview are checked.
fn validate_committed_file_content(content: &CommittedFileContent) -> Result<(), ConversationEventError> {
    match content {
        CommittedFileContent::Inline(text) => validate_optional_conversation_text(text),
        CommittedFileContent::Spilled { handle, preview, .. } => {
            validate_conversation_identity(handle)?;
            validate_optional_conversation_text(preview)
        }
    }
}

fn envelope_json(envelope: &ConversationEnvelope) -> Map<String, Value> {
    let mut object = Map::new();
    if let Some(totals) = envelope.compatibility_usage_totals {
        object.insert(
            "compatibility_usage_totals".into(),
            crate::plain_json::plain_value(&totals),
        );
    }
    object.insert("schema_version".to_owned(), Value::from(envelope.schema_version));
    object.insert("seq".to_owned(), Value::from(envelope.seq));
    object.insert("timestamp_ms".to_owned(), Value::from(envelope.timestamp_ms));
    object.insert("event".to_owned(), event_json(&envelope.event));
    object
}

fn event_json(event: &ConversationEvent) -> Value {
    let (name, payload) = match event {
        ConversationEvent::ComponentPublication => ("component_publication", Value::Object(Map::new())),
        ConversationEvent::ReplyUsage(reply) => ("reply_usage", reply.json()),
        ConversationEvent::TaskContract(record) => ("task_contract", record.json()),
        ConversationEvent::TranscriptAdopted(record) => ("transcript_adopted", record.json()),
        ConversationEvent::User(user) => ("user", user_json(user)),
        ConversationEvent::Assistant(assistant) => ("assistant", assistant_json(assistant)),
        ConversationEvent::ToolCall(call) => ("tool_call", tool_call_json(call)),
        ConversationEvent::ToolResult(result) => ("tool_result", tool_result_json(result)),
        ConversationEvent::ExternalObservation(observation) => {
            ("external_observation", crate::plain_json::plain_value(&observation))
        }
        ConversationEvent::ExternalObservations(observations) => {
            ("external_observations", crate::plain_json::plain_value(&observations))
        }
        ConversationEvent::ContextState(context) => ("context_state", crate::plain_json::plain_value(&context)),
        ConversationEvent::Steering(text) => ("steering", steering_json(text)),
        ConversationEvent::TurnCompleted(completed) => ("turn_completed", turn_completed_json(completed)),
        ConversationEvent::Interrupted(interrupted) => ("interrupted", interrupted_json(interrupted)),
        ConversationEvent::ContextCheckpoint(checkpoint) => ("context_checkpoint", checkpoint_json(checkpoint)),
    };
    let mut object = Map::new();
    object.insert(name.to_owned(), payload);
    Value::Object(object)
}

fn user_json(user: &ConversationUser) -> Value {
    let mut object = Map::new();
    object.insert("text".to_owned(), Value::from(user.text.as_str()));
    object.insert(
        "images".to_owned(),
        user.images.iter().map(image_attachment_json).collect::<Vec<_>>().into(),
    );
    object.insert(
        "work_id".to_owned(),
        user.work_id.as_ref().map_or(Value::Null, |id| Value::from(id.as_str())),
    );
    if let Some(message_id) = &user.message_id {
        object.insert("message_id".to_owned(), Value::from(message_id.as_str()));
    }
    if !user.operations.is_empty() {
        object.insert(
            "operations".to_owned(),
            crate::durable_turn::turn_operations_json(&user.operations),
        );
    }
    Value::Object(object)
}

fn image_attachment_json(image: &ImageAttachment) -> Value {
    let mut object = Map::new();
    object.insert("id".to_owned(), Value::from(image.id));
    object.insert("path".to_owned(), Value::from(image.path.as_str()));
    object.insert("media_type".to_owned(), Value::from(image.media_type.as_str()));
    object.insert(
        "snapshot_path".to_owned(),
        image.snapshot_path.as_deref().map_or(Value::Null, Value::from),
    );
    object.insert(
        "snapshot_sha256".to_owned(),
        image.snapshot_sha256.as_deref().map_or(Value::Null, Value::from),
    );
    Value::Object(object)
}

fn assistant_json(assistant: &ConversationAssistant) -> Value {
    let mut object = Map::new();
    object.insert("text".to_owned(), Value::from(assistant.text.as_str()));
    object.insert(
        "provider_replay".to_owned(),
        assistant
            .provider_replay
            .as_ref()
            .map_or(Value::Null, provider_replay_json),
    );
    if assistant.standalone_response {
        object.insert("standalone_response".to_owned(), Value::from(true));
    }
    Value::Object(object)
}

fn provider_replay_json(replay: &ProviderReplay) -> Value {
    crate::plain_json::plain_value(&replay)
}

fn tool_call_json(call: &ConversationToolCall) -> Value {
    let mut object = Map::new();
    object.insert("call_id".to_owned(), Value::from(call.call_id.as_str()));
    object.insert("tool_name".to_owned(), Value::from(call.tool_name.as_str()));
    object.insert("arguments_json".to_owned(), Value::from(call.arguments_json.as_str()));
    object.insert(
        "argument_integrity".to_owned(),
        crate::plain_json::plain_value(&call.argument_integrity),
    );
    object.insert(
        "provisional_id".to_owned(),
        call.provisional_id
            .as_ref()
            .map_or(Value::Null, |id| Value::from(id.as_str())),
    );
    if let Some(issued) = &call.issued_as {
        object.insert("issued_as".to_owned(), crate::plain_json::plain_value(issued));
    }
    object.insert(
        "provider_result".to_owned(),
        call.provider_result
            .as_ref()
            .map_or(Value::Null, |value| Value::from(value.as_str())),
    );
    object.insert("final_identity".to_owned(), Value::from(call.final_identity.label()));
    object.insert("provenance".to_owned(), Value::from(call.provenance.label()));
    Value::Object(object)
}

pub(crate) fn tool_result_json(result: &ConversationToolResult) -> Value {
    let mut object = Map::new();
    object.insert("call_id".to_owned(), Value::from(result.call_id.as_str()));
    object.insert("tool_name".to_owned(), Value::from(result.tool_name.as_str()));
    object.insert("status".to_owned(), crate::plain_json::plain_value(&result.status));
    object.insert("artifact_ref".to_owned(), Value::from(result.artifact_ref.as_str()));
    object.insert(
        "tool_image_handle".to_owned(),
        result
            .tool_image_handle
            .as_ref()
            .map_or(Value::Null, |handle| Value::from(handle.as_str())),
    );
    object.insert(
        "output_fragments".to_owned(),
        crate::plain_json::plain_value(&result.output_fragments),
    );
    object.insert(
        "output_bytes".to_owned(),
        result.output_bytes.map_or(Value::Null, Value::from),
    );
    object.insert("stored_bytes".to_owned(), Value::from(result.stored_bytes));
    object.insert("completeness".to_owned(), Value::from(result.completeness.label()));
    object.insert(
        "preview".to_owned(),
        result
            .preview
            .as_ref()
            .map_or(Value::Null, |preview| Value::from(preview.as_str())),
    );
    object.insert("provider_native".to_owned(), Value::from(result.provider_native));
    if result.review_feedback {
        object.insert("review_feedback".to_owned(), Value::from(result.review_feedback));
    }
    object.insert("created_at_ms".to_owned(), Value::from(result.created_at_ms));
    object.insert(
        "permission_feedback".to_owned(),
        result
            .permission_feedback
            .iter()
            .map(|feedback| Value::from(feedback.as_str()))
            .collect::<Vec<_>>()
            .into(),
    );
    object.insert(
        "committed_file_presentation".to_owned(),
        result
            .committed_file_presentation
            .as_ref()
            .map_or(Value::Null, committed_file_json),
    );
    object.insert(
        "command_replay_ref".to_owned(),
        result
            .command_replay_ref
            .as_ref()
            .map_or(Value::Null, |handle| Value::from(handle.as_str())),
    );
    object.insert(
        "command_replay_bytes".to_owned(),
        result.command_replay_bytes.map_or(Value::Null, Value::from),
    );
    object.insert(
        "command_process_presentation".to_owned(),
        result
            .command_process_presentation
            .map_or(Value::Null, |outcome| crate::plain_json::plain_value(&outcome)),
    );
    object.insert(
        "terminal_action_presentation".to_owned(),
        result.terminal_action_presentation.map_or(Value::Null, |presentation| {
            crate::plain_json::plain_value(&presentation)
        }),
    );
    Value::Object(object)
}

fn steering_json(text: &ConversationText) -> Value {
    let mut object = Map::new();
    object.insert("text".to_owned(), Value::from(text.text.as_str()));
    Value::Object(object)
}

fn turn_completed_json(completed: &ConversationTurnCompleted) -> Value {
    let mut object = Map::new();
    object.insert(
        "files".to_owned(),
        completed
            .files
            .iter()
            .map(file_evidence_json)
            .collect::<Vec<_>>()
            .into(),
    );
    object.insert(
        "turn_summary".to_owned(),
        completed.turn_summary.map(turn_summary_json).unwrap_or(Value::Null),
    );
    crate::durable_turn::insert_definition(&mut object, completed.definition);
    Value::Object(object)
}

/// The definition a turn's closing record names, if it names one.
fn parse_definition(payload: &Value) -> Result<Option<ContentHash>, ConversationEventError> {
    let object = payload.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    crate::durable_turn::parse_definition(object).map_err(|_| ConversationEventError::InvalidFrame)
}

fn interrupted_json(interrupted: &ConversationInterruption) -> Value {
    let mut object = Map::new();
    object.insert("reason".to_owned(), crate::plain_json::plain_value(&interrupted.reason));
    object.insert(
        "partial_text".to_owned(),
        interrupted
            .partial_text
            .as_ref()
            .map_or(Value::Null, |text| Value::from(text.as_str())),
    );
    object.insert(
        "command_replay_ref".to_owned(),
        interrupted
            .command_replay_ref
            .as_ref()
            .map_or(Value::Null, |handle| Value::from(handle.as_str())),
    );
    object.insert(
        "command_replay_bytes".to_owned(),
        interrupted.command_replay_bytes.map_or(Value::Null, Value::from),
    );
    object.insert(
        "command_artifact_ref".to_owned(),
        interrupted
            .command_artifact_ref
            .as_ref()
            .map_or(Value::Null, |handle| Value::from(handle.as_str())),
    );
    object.insert(
        "files".to_owned(),
        interrupted
            .files
            .iter()
            .map(file_evidence_json)
            .collect::<Vec<_>>()
            .into(),
    );
    object.insert(
        "turn_summary".to_owned(),
        interrupted.turn_summary.map(turn_summary_json).unwrap_or(Value::Null),
    );
    if interrupted.cancellation_origin == CancellationOrigin::Compaction {
        object.insert("cancellation_origin".to_owned(), Value::from("compaction"));
    }
    crate::durable_turn::insert_definition(&mut object, interrupted.definition);
    Value::Object(object)
}

fn checkpoint_json(checkpoint: &ConversationCheckpoint) -> Value {
    let mut object = Map::new();
    object.insert(
        "covers_through_seq".to_owned(),
        Value::from(checkpoint.covers_through_seq),
    );
    object.insert("summary".to_owned(), Value::from(checkpoint.summary.as_str()));
    Value::Object(object)
}

fn turn_summary_json(summary: TurnSummary) -> Value {
    let mut object = Map::new();
    object.insert(
        "started_at_ms".to_owned(),
        summary.started_at.map(UnixMillis::as_millis).unwrap_or(0).into(),
    );
    object.insert(
        "completed_at_ms".to_owned(),
        summary.completed_at.map(UnixMillis::as_millis).unwrap_or(0).into(),
    );
    object.insert(
        "thinking_duration_ms".to_owned(),
        u64::try_from(summary.thinking.as_millis()).unwrap_or(u64::MAX).into(),
    );
    object.insert(
        "turn_duration_ms".to_owned(),
        u64::try_from(summary.duration.as_millis()).unwrap_or(u64::MAX).into(),
    );
    Value::Object(object)
}

pub(crate) fn parse_envelope(value: &Value) -> Result<ConversationEnvelope, ConversationEventError> {
    let object = value.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    let schema_version = object
        .get("schema_version")
        .and_then(Value::as_u64)
        .and_then(|version| u8::try_from(version).ok())
        .ok_or(ConversationEventError::InvalidFrame)?;
    let seq = object
        .get("seq")
        .and_then(Value::as_u64)
        .ok_or(ConversationEventError::InvalidFrame)?;
    if seq == 0 {
        return Err(ConversationEventError::InvalidFrame);
    }
    let timestamp_ms = object
        .get("timestamp_ms")
        .and_then(Value::as_i64)
        .ok_or(ConversationEventError::InvalidFrame)?;
    if timestamp_ms < 0 {
        return Err(ConversationEventError::InvalidFrame);
    }
    let event = object.get("event").ok_or(ConversationEventError::InvalidFrame)?;
    if !(1..=crate::conversation_frame::MAX_CONVERSATION_SCHEMA_VERSION).contains(&schema_version) {
        return Err(ConversationEventError::InvalidFrame);
    }
    let compatibility_usage_totals = parse_compatibility_usage_totals(object, schema_version, event)?;
    crate::canonical_checkpoint::record(value)?;
    let event = parse_event(event, schema_version)?;
    crate::logical_read::decode_projection(value, &event)?;
    Ok(ConversationEnvelope {
        compatibility_usage_totals,
        schema_version,
        seq,
        timestamp_ms,
        event,
    })
}

fn parse_event(value: &Value, schema_version: u8) -> Result<ConversationEvent, ConversationEventError> {
    let object = value.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    let mut entries = object.iter();
    let (Some((name, payload)), None) = (entries.next(), entries.next()) else {
        return Err(ConversationEventError::InvalidFrame);
    };
    let event = match name.as_str() {
        "component_publication"
            if schema_version >= 2 && payload.as_object().is_some_and(serde_json::Map::is_empty) =>
        {
            ConversationEvent::ComponentPublication
        }
        "user" => ConversationEvent::User(parse_user(payload)?),
        "assistant" => ConversationEvent::Assistant(parse_assistant(payload, schema_version)?),
        "tool_call" => ConversationEvent::ToolCall(parse_tool_call(payload)?),
        "tool_result" => ConversationEvent::ToolResult(Box::new(parse_tool_result(payload)?)),
        "reply_usage" if schema_version >= 2 => ConversationEvent::ReplyUsage(
            crate::reply_usage::ReplyUsage::parse(payload).ok_or(ConversationEventError::InvalidFrame)?,
        ),
        "task_contract" if schema_version >= 2 => ConversationEvent::TaskContract(Box::new(
            crate::task_contract::TaskContractRecord::parse(payload).ok_or(ConversationEventError::InvalidFrame)?,
        )),
        "transcript_adopted" if schema_version >= 2 => ConversationEvent::TranscriptAdopted(Box::new(
            crate::adopted_transcript::AdoptedTranscriptRecord::parse(payload)
                .ok_or(ConversationEventError::InvalidFrame)?,
        )),
        "external_observation" if schema_version == 4 => ConversationEvent::ExternalObservation(
            serde_json::from_value(payload.clone()).map_err(|_| ConversationEventError::InvalidFrame)?,
        ),
        "external_observations" if schema_version == 3 => ConversationEvent::ExternalObservations(
            serde_json::from_value(payload.clone()).map_err(|_| ConversationEventError::InvalidFrame)?,
        ),
        "context_state" if schema_version >= 2 => ConversationEvent::ContextState(
            serde_json::from_value(payload.clone()).map_err(|_| ConversationEventError::InvalidFrame)?,
        ),
        "steering" => ConversationEvent::Steering(parse_steering(payload)?),
        "turn_completed" => ConversationEvent::TurnCompleted(parse_turn_completed(payload)?),
        "interrupted" => ConversationEvent::Interrupted(parse_interrupted(payload)?),
        "context_checkpoint" => ConversationEvent::ContextCheckpoint(parse_checkpoint(payload)?),
        _ => return Err(ConversationEventError::InvalidFrame),
    };
    validate_event_shape(&event, schema_version)?;
    Ok(event)
}

fn parse_user(payload: &Value) -> Result<ConversationUser, ConversationEventError> {
    let object = payload.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    let text = required_string(object.get("text"))?;
    let images = object
        .get("images")
        .and_then(Value::as_array)
        .ok_or(ConversationEventError::InvalidFrame)?
        .iter()
        .map(parse_image_attachment)
        .collect::<Result<Vec<_>, _>>()?;
    let work_id = optional_string(object.get("work_id"))?;
    let message_id = optional_string(object.get("message_id"))?;
    let operations = match object.get("operations") {
        None => Vec::new(),
        Some(operations) => {
            crate::durable_turn::parse_turn_operations(operations).ok_or(ConversationEventError::InvalidFrame)?
        }
    };
    Ok(ConversationUser {
        text,
        images,
        work_id,
        message_id,
        operations,
    })
}

fn parse_image_attachment(value: &Value) -> Result<ImageAttachment, ConversationEventError> {
    let object = value.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    let id = match object.get("id") {
        None | Some(Value::Null) => 0,
        Some(value) => value
            .as_u64()
            .and_then(|id| usize::try_from(id).ok())
            .ok_or(ConversationEventError::InvalidFrame)?,
    };
    Ok(ImageAttachment {
        id,
        path: required_string(object.get("path"))?,
        media_type: required_string(object.get("media_type"))?,
        snapshot_path: optional_string(object.get("snapshot_path"))?,
        snapshot_sha256: optional_string(object.get("snapshot_sha256"))?,
    })
}

fn parse_assistant(payload: &Value, schema_version: u8) -> Result<ConversationAssistant, ConversationEventError> {
    let object = payload.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    let text = object.get("text").and_then(Value::as_str).unwrap_or("").to_owned();
    let provider_replay_present = !matches!(object.get("provider_replay"), None | Some(Value::Null));
    if schema_version == 1 && (text.is_empty() || provider_replay_present) {
        return Err(ConversationEventError::InvalidFrame);
    }
    let provider_replay = match object.get("provider_replay") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_provider_replay(value)?),
    };
    let standalone_response = object
        .get("standalone_response")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(ConversationAssistant {
        text,
        provider_replay,
        standalone_response,
    })
}

fn parse_provider_replay(value: &Value) -> Result<ProviderReplay, ConversationEventError> {
    serde_json::from_value(value.clone()).map_err(|_| ConversationEventError::InvalidFrame)
}

fn parse_tool_call(payload: &Value) -> Result<ConversationToolCall, ConversationEventError> {
    let object = payload.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    Ok(ConversationToolCall {
        call_id: required_string(object.get("call_id"))?,
        tool_name: required_string(object.get("tool_name"))?,
        arguments_json: required_string(object.get("arguments_json"))?,
        argument_integrity: parse_enum(object.get("argument_integrity"))?,
        provisional_id: optional_string(object.get("provisional_id"))?,
        issued_as: object
            .get("issued_as")
            .map(IssuedCallId::deserialize)
            .transpose()
            .map_err(|_| ConversationEventError::InvalidFrame)?,
        provider_result: optional_string(object.get("provider_result"))?,
        final_identity: parse_label(object.get("final_identity"), FinalToolIdentity::parse)
            .unwrap_or(FinalToolIdentity::Valid),
        provenance: parse_label(object.get("provenance"), ToolExecutionProvenance::parse)
            .unwrap_or(ToolExecutionProvenance::TrogonaiLocal),
    })
}

fn parse_tool_result(payload: &Value) -> Result<ConversationToolResult, ConversationEventError> {
    let object = payload.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    let replay_ref = optional_string(object.get("command_replay_ref"))?;
    let replay_bytes = optional_u64(object.get("command_replay_bytes"))?;
    if replay_ref.is_some() != replay_bytes.is_some() {
        return Err(ConversationEventError::InvalidFrame);
    }
    const ALLOWED: &[&str] = &[
        "call_id",
        "tool_name",
        "status",
        "artifact_ref",
        "tool_image_handle",
        "output_fragments",
        "output_bytes",
        "stored_bytes",
        "completeness",
        "preview",
        "provider_native",
        "review_feedback",
        "created_at_ms",
        "permission_feedback",
        "committed_file_presentation",
        "command_replay_ref",
        "command_replay_bytes",
        "command_process_presentation",
        "terminal_action_presentation",
    ];
    if object.keys().any(|key| !ALLOWED.contains(&key.as_str())) {
        return Err(ConversationEventError::InvalidFrame);
    }
    let status = parse_enum(object.get("status"))?;
    let provider_native = object.get("provider_native").and_then(Value::as_bool).unwrap_or(false);
    let review_feedback = match object.get("review_feedback") {
        None => false,
        Some(value) => value.as_bool().ok_or(ConversationEventError::InvalidFrame)?,
    };
    if review_feedback
        && (!matches!(status, PersistedToolStatus::Failure | PersistedToolStatus::Denied) || provider_native)
    {
        return Err(ConversationEventError::InvalidFrame);
    }
    Ok(ConversationToolResult {
        call_id: required_string(object.get("call_id"))?,
        tool_name: required_string(object.get("tool_name"))?,
        status,
        artifact_ref: required_string(object.get("artifact_ref"))?,
        tool_image_handle: optional_string(object.get("tool_image_handle"))?,
        output_fragments: object.get("output_fragments").map_or_else(
            || Ok(Vec::new()),
            |value| serde_json::from_value(value.clone()).map_err(|_| ConversationEventError::InvalidFrame),
        )?,
        output_bytes: optional_u64(object.get("output_bytes"))?,
        stored_bytes: object
            .get("stored_bytes")
            .and_then(Value::as_u64)
            .ok_or(ConversationEventError::InvalidFrame)?,
        completeness: parse_label(object.get("completeness"), ArtifactCompleteness::parse)
            .ok_or(ConversationEventError::InvalidFrame)?,
        preview: optional_string(object.get("preview"))?,
        provider_native,
        review_feedback,
        created_at_ms: object.get("created_at_ms").and_then(Value::as_i64).unwrap_or(0),
        permission_feedback: object
            .get("permission_feedback")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        committed_file_presentation: match object.get("committed_file_presentation") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                crate::stored_session::parse_committed_file(value).map_err(|_| ConversationEventError::InvalidFrame)?,
            ),
        },
        command_replay_ref: replay_ref,
        command_replay_bytes: replay_bytes,
        command_process_presentation: optional_plain(object.get("command_process_presentation"))?,
        terminal_action_presentation: optional_plain(object.get("terminal_action_presentation"))?,
    })
}

/// A plain record [`crate::plain_json::plain_value`] wrote, or nothing when
/// it is absent or null.
fn optional_plain<'a, T: serde::Deserialize<'a>>(
    value: Option<&'a Value>,
) -> Result<Option<T>, ConversationEventError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => T::deserialize(value)
            .map(Some)
            .map_err(|_| ConversationEventError::InvalidFrame),
    }
}

fn parse_steering(payload: &Value) -> Result<ConversationText, ConversationEventError> {
    let object = payload.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    Ok(ConversationText {
        text: required_string(object.get("text"))?,
    })
}

fn parse_turn_completed(payload: &Value) -> Result<ConversationTurnCompleted, ConversationEventError> {
    Ok(ConversationTurnCompleted {
        files: parse_files(payload)?,
        turn_summary: None,
        definition: parse_definition(payload)?,
    })
}

fn parse_interrupted(payload: &Value) -> Result<ConversationInterruption, ConversationEventError> {
    let object = payload.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    let replay_ref = optional_string(object.get("command_replay_ref"))?;
    let replay_bytes = optional_u64(object.get("command_replay_bytes"))?;
    if replay_ref.is_some() != replay_bytes.is_some() {
        return Err(ConversationEventError::InvalidFrame);
    }
    let cancellation_origin = match object.get("cancellation_origin") {
        None | Some(Value::Null) => CancellationOrigin::Turn,
        Some(Value::String(origin)) if origin == "turn" => CancellationOrigin::Turn,
        Some(Value::String(origin)) if origin == "compaction" => CancellationOrigin::Compaction,
        Some(_) => return Err(ConversationEventError::InvalidFrame),
    };
    Ok(ConversationInterruption {
        reason: parse_enum(object.get("reason"))?,
        partial_text: optional_string(object.get("partial_text"))?,
        command_replay_ref: replay_ref,
        command_replay_bytes: replay_bytes,
        command_artifact_ref: optional_string(object.get("command_artifact_ref"))?,
        files: parse_files(payload)?,
        turn_summary: None,
        cancellation_origin,
        definition: parse_definition(payload)?,
    })
}

fn parse_checkpoint(payload: &Value) -> Result<ConversationCheckpoint, ConversationEventError> {
    let object = payload.as_object().ok_or(ConversationEventError::InvalidFrame)?;
    Ok(ConversationCheckpoint {
        covers_through_seq: object
            .get("covers_through_seq")
            .and_then(Value::as_u64)
            .ok_or(ConversationEventError::InvalidFrame)?,
        summary: required_string(object.get("summary"))?,
    })
}

fn parse_files(payload: &Value) -> Result<Vec<FileEvidence>, ConversationEventError> {
    let Some(files) = payload
        .as_object()
        .and_then(|object| object.get("files"))
        .and_then(Value::as_array)
    else {
        return Ok(Vec::new());
    };
    files
        .iter()
        .map(|file| crate::durable_turn::parse_file_evidence(file).map_err(|_| ConversationEventError::InvalidFrame))
        .collect()
}

fn required_string(value: Option<&Value>) -> Result<String, ConversationEventError> {
    value
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(ConversationEventError::InvalidFrame)
}

fn optional_string(value: Option<&Value>) -> Result<Option<String>, ConversationEventError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(ConversationEventError::InvalidFrame),
    }
}

fn optional_u64(value: Option<&Value>) -> Result<Option<u64>, ConversationEventError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or(ConversationEventError::InvalidFrame),
    }
}

fn parse_label<T>(value: Option<&Value>, parse: fn(&str) -> Option<T>) -> Option<T> {
    value.and_then(Value::as_str).and_then(parse)
}

fn parse_enum<T>(value: Option<&Value>) -> Result<T, ConversationEventError>
where
    T: serde::de::DeserializeOwned,
{
    let value = value.ok_or(ConversationEventError::InvalidFrame)?.clone();
    serde_json::from_value(value).map_err(|_| ConversationEventError::InvalidFrame)
}

/// Minimum supported envelope version for one native conversation event.
#[must_use]
pub fn conversation_event_schema(event: &ConversationEvent) -> u8 {
    match event {
        ConversationEvent::ExternalObservation(_) => 4,
        ConversationEvent::ExternalObservations(_) => 3,
        _ => CONVERSATION_SCHEMA_VERSION,
    }
}

#[cfg(test)]
#[path = "conversation_event_tests.rs"]
mod tests;
