//! Reading complete conversation turns back out of a session log.

use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_types::chat::{Provenance, ProviderReplay, ToolCall};
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn, InterruptedHistoryTurn};
use trogonai_harness_types::id::{IdError, MessageId, ToolCallId, ToolName, WorkId};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::persisted_result::PersistedToolResult;
use trogonai_harness_types::result::{
    CancelledCommandPresentation, CommandOutputReplay, CommandOutputReplayDescriptor,
};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::turn::TurnSummary;

use crate::authority::{event_file_stat, open_session_file};
use crate::conversation_event::{
    ConversationAssistant, ConversationEvent, ConversationEventError, ConversationInterruption, ConversationToolCall,
    ConversationToolResult, ConversationTurnCompleted, ConversationUser, ToolExecutionProvenance,
    decode_conversation_envelope,
};
use crate::log::SessionOpenError;
use crate::log_markers::{EVENTS_FILE, OpenMode};
use crate::replay::{ReplayError, read_line_at};

/// Why a conversation log could not be read back as turns.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConversationHistoryError {
    /// A frame breaks the rules a conversation log must obey.
    #[error("the conversation log holds a frame this trogonai does not read")]
    InvalidFrame,
    /// The log ends part way through a frame.
    #[error("the conversation log ends part way through a frame")]
    TruncatedFrame,
    /// A page window asked for does not fit the log.
    #[error("the history page cursor does not fit this session")]
    InvalidHistoryPageCursor,
    /// The session directory would not open.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
}

impl From<ConversationEventError> for ConversationHistoryError {
    fn from(error: ConversationEventError) -> Self {
        match error {
            ConversationEventError::InvalidFrame => Self::InvalidFrame,
            ConversationEventError::FrameTooLarge => Self::InvalidFrame,
            _ => Self::InvalidFrame,
        }
    }
}

impl From<ReplayError> for ConversationHistoryError {
    fn from(error: ReplayError) -> Self {
        match error {
            ReplayError::TruncatedEventFrame => Self::TruncatedFrame,
            _ => Self::InvalidFrame,
        }
    }
}

impl From<IdError> for ConversationHistoryError {
    fn from(_: IdError) -> Self {
        Self::InvalidFrame
    }
}

/// Replays complete canonical turns while retaining only the turn being built.
pub struct ConversationHistoryReader {
    source: String,
    length: u64,
    offset: u64,
    builder: ConversationTurnBuilder,
    canonical: crate::canonical_checkpoint::Scan,
    projected_history: bool,
}

impl ConversationHistoryReader {
    /// Opens a reader over the conversation log in `session_dir`.
    ///
    /// # Errors
    ///
    /// Returns [`ConversationHistoryError::Open`] when the log cannot be opened.
    pub async fn open(session_dir: &PrivateStore) -> Result<Self, ConversationHistoryError> {
        let dir = session_dir.handle().as_ref();
        let stat = event_file_stat(dir, EVENTS_FILE)
            .await
            .map_err(|_| SessionOpenError::NotFound)?;
        let text = read_log_text(session_dir, stat.size).await?;
        Ok(Self::over(text))
    }

    /// Opens a reader over text already read from the log.
    #[must_use]
    pub fn over(source: impl Into<String>) -> Self {
        let source = source.into();
        let length = u64::try_from(source.len()).unwrap_or(u64::MAX);
        let projected_history = crate::logical_read::contains_projection(&source, length).unwrap_or(true);
        Self {
            source,
            length,
            offset: 0,
            builder: ConversationTurnBuilder::default(),
            canonical: crate::canonical_checkpoint::Scan::default(),
            projected_history,
        }
    }

    pub(crate) fn set_visible_length(&mut self, length: u64) {
        self.length = length;
    }

    /// The next complete turn, or nothing when the log is exhausted.
    ///
    /// # Errors
    ///
    /// Returns [`ConversationHistoryError`] when a frame is invalid.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<HistoryTurn>, ConversationHistoryError> {
        if self.projected_history {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        while self.offset < self.length {
            let line = match read_line_at(&self.source, self.offset, self.length)? {
                Some(line) => line,
                None => return Ok(None),
            };
            self.canonical.observe(line.bytes)?;
            let decoded = decode_conversation_envelope(line.bytes)?;
            if crate::logical_read::is_projection_schema(decoded.schema_version) {
                return Err(ConversationHistoryError::InvalidFrame);
            }
            let completed = self.builder.observe(decoded.event)?;
            self.offset = line.next_offset;
            if let Some(turn) = completed {
                return Ok(Some(turn));
            }
        }
        if self.length == self.source.len() as u64 {
            self.canonical.finish()?;
        }
        Ok(None)
    }
}

async fn read_log_text(session_dir: &PrivateStore, length: u64) -> Result<String, ConversationHistoryError> {
    let dir = session_dir.handle().as_ref();
    let Some(file) = open_session_file(dir, EVENTS_FILE, OpenMode::ReadOnly)
        .await
        .map_err(|error| match error {
            crate::authority::AuthorityError::NotFound => ConversationHistoryError::Open(SessionOpenError::NotFound),
            crate::authority::AuthorityError::PathUnsafe => {
                ConversationHistoryError::Open(SessionOpenError::PathUnsafe)
            }
            _ => ConversationHistoryError::Open(SessionOpenError::NotFound),
        })?
    else {
        return Err(ConversationHistoryError::Open(SessionOpenError::NotFound));
    };
    let bytes = file
        .read_all(usize::try_from(length).map_err(|_| ConversationHistoryError::InvalidFrame)?)
        .await
        .map_err(|failure| ConversationHistoryError::Open(SessionOpenError::Host(failure)))?;
    String::from_utf8(bytes).map_err(|_| ConversationHistoryError::InvalidFrame)
}

/// Reads one bounded slice of conversation history.
///
/// # Errors
///
/// Returns [`ConversationHistoryError::InvalidHistoryPageCursor`] when `start`
/// is past `end`, and the other variants when the log will not read back.
pub async fn load_conversation_history_range(
    session_dir: &PrivateStore,
    start: usize,
    end: usize,
) -> Result<Vec<HistoryTurn>, ConversationHistoryError> {
    if start > end {
        return Err(ConversationHistoryError::InvalidHistoryPageCursor);
    }
    let dir = session_dir.handle().as_ref();
    let stat = event_file_stat(dir, EVENTS_FILE)
        .await
        .map_err(|_| ConversationHistoryError::Open(SessionOpenError::NotFound))?;
    let text = read_log_text(session_dir, stat.size).await?;
    let mut reader = ConversationHistoryReader::over(&text);
    let mut turns = Vec::new();
    let mut turn_index = 0usize;
    while turn_index < end {
        let Some(turn) = reader.next()? else {
            break;
        };
        if turn_index >= start {
            turns.push(turn);
        }
        turn_index += 1;
    }
    Ok(turns)
}

/// Reads every complete turn in a conversation log.
///
/// # Errors
///
/// Returns [`ConversationHistoryError`] when the log will not read back.
pub async fn load_conversation_archive(
    session_dir: &PrivateStore,
) -> Result<Vec<HistoryTurn>, ConversationHistoryError> {
    load_conversation_history_range(session_dir, 0, usize::MAX).await
}

#[derive(Default)]
pub(crate) struct ConversationTurnBuilder {
    user: Option<UserTurn>,
    pending_assistant: Option<String>,
    pending_replay: Option<ProviderReplay>,
    calls: Vec<ToolCall>,
    results: Vec<PersistedToolResult>,
    projected_results: Vec<crate::logical_read::PendingReadResult>,
    steps: Vec<ToolExecutionStep>,
    steering: Vec<trogonai_harness_types::execution::PersistedSteering>,
    context: Option<crate::conversation_event::ConversationContextState>,
    legacy_external: bool,
    external: Option<Vec<trogonai_harness_types::external_observation::PersistedExternalObservation>>,
}

impl ConversationTurnBuilder {
    pub(crate) fn observe(
        &mut self,
        event: ConversationEvent,
    ) -> Result<Option<HistoryTurn>, ConversationHistoryError> {
        match event {
            ConversationEvent::ExternalObservation(observation) => {
                if self.user.is_none()
                    || self.legacy_external
                    || self.pending_assistant.is_some()
                    || !self.calls.is_empty()
                    || !self.results.is_empty()
                {
                    return Err(ConversationHistoryError::InvalidFrame);
                }
                let observations = self.external.get_or_insert_with(Vec::new);
                observations.push(
                    trogonai_harness_types::external_observation::PersistedExternalObservation {
                        observation,
                        after_tool_steps: self.steps.len(),
                    },
                );
                trogonai_harness_types::external_observation::validate_external_observations(
                    observations,
                    self.steps.len(),
                )
                .map_err(|_| ConversationHistoryError::InvalidFrame)?;
                Ok(None)
            }
            ConversationEvent::ExternalObservations(observations) => {
                if self.user.is_none() || self.external.is_some() || !self.calls.is_empty() || !self.results.is_empty()
                {
                    return Err(ConversationHistoryError::InvalidFrame);
                }
                self.legacy_external = true;
                self.external = Some(observations);
                Ok(None)
            }
            ConversationEvent::ComponentPublication
            | ConversationEvent::ReplyUsage(_)
            | ConversationEvent::TaskContract(_)
            | ConversationEvent::TranscriptAdopted(_) => {
                if self.user.is_some() {
                    return Err(ConversationHistoryError::InvalidFrame);
                }
                Ok(None)
            }
            ConversationEvent::ContextState(context) => {
                if self.user.is_none() || self.context.is_some() || !self.calls.is_empty() || !self.results.is_empty() {
                    return Err(ConversationHistoryError::InvalidFrame);
                }
                self.context = Some(context);
                Ok(None)
            }
            ConversationEvent::User(value) => {
                self.begin(value)?;
                Ok(None)
            }
            ConversationEvent::Assistant(value) => {
                self.append_assistant(value)?;
                Ok(None)
            }
            ConversationEvent::ToolCall(value) => {
                self.append_tool_call(value)?;
                Ok(None)
            }
            ConversationEvent::ToolResult(value) => {
                self.append_tool_result(*value)?;
                Ok(None)
            }
            ConversationEvent::Steering(value) => {
                self.append_steering(value.text)?;
                Ok(None)
            }
            ConversationEvent::TurnCompleted(value) => self.finish_assistant(value).map(Some),
            ConversationEvent::Interrupted(value) => self.finish_interrupted(value).map(Some),
            ConversationEvent::ContextCheckpoint(_) => {
                if !self.calls.is_empty() || !self.results.is_empty() {
                    return Err(ConversationHistoryError::InvalidFrame);
                }
                self.finish_standalone()?;
                Ok(None)
            }
        }
    }

    pub(crate) fn begin(&mut self, value: ConversationUser) -> Result<(), ConversationHistoryError> {
        if !self.is_idle() {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        self.user = Some(user_turn(value)?);
        Ok(())
    }

    pub(crate) fn append_assistant(&mut self, value: ConversationAssistant) -> Result<(), ConversationHistoryError> {
        if self.calls.is_empty() && self.results.is_empty() {
            self.finish_standalone()?;
        }
        if self.user.is_none() || self.pending_assistant.is_some() || !self.calls.is_empty() {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        self.pending_assistant = Some(value.text);
        self.pending_replay = value.provider_replay;
        if value.standalone_response {
            self.finish_step()?;
        }
        Ok(())
    }

    pub(crate) fn append_tool_call(&mut self, value: ConversationToolCall) -> Result<(), ConversationHistoryError> {
        if self.user.is_none() || !self.results.is_empty() {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        let call = tool_call(value)?;
        if self.calls.iter().any(|existing| existing.id == call.id) {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        self.calls.push(call);
        Ok(())
    }

    pub(crate) fn append_tool_result(&mut self, value: ConversationToolResult) -> Result<(), ConversationHistoryError> {
        self.append_tool_result_inner(value, None)
    }

    pub(crate) fn append_projected_tool_result(
        &mut self,
        value: ConversationToolResult,
        projection: crate::logical_read::ReadResultProjection,
    ) -> Result<(), ConversationHistoryError> {
        self.append_tool_result_inner(value, Some(projection))
    }

    fn append_tool_result_inner(
        &mut self,
        value: ConversationToolResult,
        projection: Option<crate::logical_read::ReadResultProjection>,
    ) -> Result<(), ConversationHistoryError> {
        if self.user.is_none() || self.calls.is_empty() {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        let matching = self
            .calls
            .iter()
            .find(|call| call.id.as_str() == value.call_id && call.name.as_str() == value.tool_name)
            .ok_or(ConversationHistoryError::InvalidFrame)?;
        let _ = matching;
        if self.results.iter().any(|result| result.call.as_str() == value.call_id) {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        if let Some(projection) = projection {
            self.projected_results.push(crate::logical_read::PendingReadResult {
                turn: 0,
                step: self.steps.len(),
                result: self.results.len(),
                descriptor: value.clone(),
                projection,
            });
        }
        self.results.push(persisted_tool_result(value)?);
        if self.results.len() == self.calls.len() {
            self.finish_step()?;
        }
        Ok(())
    }

    pub(crate) fn finish_standalone(&mut self) -> Result<(), ConversationHistoryError> {
        if !self.calls.is_empty() || !self.results.is_empty() {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        let Some(text) = self.pending_assistant.take() else {
            return Ok(());
        };
        if text.is_empty() && self.pending_replay.is_none() {
            return Ok(());
        }
        self.finish_step()
    }

    fn finish_step(&mut self) -> Result<(), ConversationHistoryError> {
        let calls = std::mem::take(&mut self.calls);
        let results = std::mem::take(&mut self.results);
        self.steps.push(ToolExecutionStep {
            assistant: self.pending_assistant.take(),
            tool_calls: calls,
            tool_results: results,
            provider_replay: self.pending_replay.take(),
        });
        Ok(())
    }

    pub(crate) fn append_steering(&mut self, text: String) -> Result<(), ConversationHistoryError> {
        if self.user.is_none() || !self.calls.is_empty() || !self.results.is_empty() {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        if self.pending_replay.is_some() {
            self.finish_step()?;
        }
        let prefix = self.pending_assistant.take();
        self.steering.push(
            trogonai_harness_types::execution::PersistedSteering::new(text, self.steps.len())
                .interrupting(prefix.unwrap_or_default()),
        );
        Ok(())
    }

    pub(crate) fn finish_assistant(
        &mut self,
        completed: ConversationTurnCompleted,
    ) -> Result<HistoryTurn, ConversationHistoryError> {
        if self.user.is_none() || !self.calls.is_empty() || !self.results.is_empty() {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        let assistant = self.pending_assistant.take().unwrap_or_default();
        let execution = self.take_execution(completed.files, completed.turn_summary)?;
        let Some(user) = self.user.take() else {
            return Err(ConversationHistoryError::InvalidFrame);
        };
        let replay = self.pending_replay.take();
        Ok(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
            definition: completed.definition,
            user,
            assistant,
            execution,
            provider_replay: replay,
        })))
    }

    pub(crate) fn finish_interrupted(
        &mut self,
        value: ConversationInterruption,
    ) -> Result<HistoryTurn, ConversationHistoryError> {
        if self.user.is_none() || !self.results.is_empty() || self.calls.len() > 1 {
            return Err(ConversationHistoryError::InvalidFrame);
        }
        if self.calls.is_empty() {
            self.finish_standalone()?;
        }
        let tool_call = if self.calls.len() == 1 {
            Some(self.calls.remove(0))
        } else {
            None
        };
        let retained_assistant = self.pending_assistant.take();
        self.pending_replay = None;
        let assistant = value.partial_text.or(retained_assistant);
        let cancelled_command = interrupted_command(
            value.command_replay_ref,
            value.command_replay_bytes,
            value.command_artifact_ref,
        )?;
        let execution = self.take_execution(value.files, value.turn_summary)?;
        let Some(user) = self.user.take() else {
            return Err(ConversationHistoryError::InvalidFrame);
        };
        Ok(HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
            definition: value.definition,
            user,
            assistant,
            tool_call,
            completed_tool_names: Vec::new(),
            execution,
            cancelled_command,
            terminal_reason: value.reason,
            cancellation_origin: value.cancellation_origin,
        })))
    }

    fn take_execution(
        &mut self,
        files: Vec<trogonai_harness_types::execution::FileEvidence>,
        turn_summary: Option<TurnSummary>,
    ) -> Result<ExecutionMemory, ConversationHistoryError> {
        let context = self.context.take();
        let notes = context.as_ref().map_or_else(Vec::new, |context| context.notes.clone());
        let mut prior = 0;
        for note in &notes {
            if note.after_tool_steps > self.steps.len() || note.after_tool_steps < prior {
                return Err(ConversationHistoryError::InvalidFrame);
            }
            prior = note.after_tool_steps;
        }
        let external_observations = self.external.take().unwrap_or_default();
        self.legacy_external = false;
        trogonai_harness_types::external_observation::validate_external_observations(
            &external_observations,
            self.steps.len(),
        )
        .map_err(|_| ConversationHistoryError::InvalidFrame)?;
        Ok(ExecutionMemory {
            external_observations,
            context_notes: notes,
            initial_runtime_context: context.and_then(|context| context.initial_runtime_context),
            tool_steps: std::mem::take(&mut self.steps),
            files,
            steering: std::mem::take(&mut self.steering),
            turn_summary,
        })
    }

    fn is_idle(&self) -> bool {
        self.user.is_none()
            && self.external.is_none()
            && self.pending_assistant.is_none()
            && self.pending_replay.is_none()
            && self.calls.is_empty()
            && self.results.is_empty()
            && self.steps.is_empty()
            && self.steering.is_empty()
            && self.projected_results.is_empty()
    }

    pub(crate) fn take_projected_results(&mut self, turn: usize) -> Vec<crate::logical_read::PendingReadResult> {
        let mut results = std::mem::take(&mut self.projected_results);
        for result in &mut results {
            result.turn = turn;
        }
        results
    }

    pub(crate) fn has_projected_results(&self) -> bool {
        !self.projected_results.is_empty()
    }

    pub(crate) const fn has_open_user(&self) -> bool {
        self.user.is_some()
    }

    pub(crate) fn take_open_work_id(&mut self) -> Option<WorkId> {
        self.user.take().and_then(|user| user.work_id)
    }

    pub(crate) fn tool_batch_empty(&self) -> bool {
        self.calls.is_empty() && self.results.is_empty()
    }
}

fn user_turn(value: ConversationUser) -> Result<UserTurn, ConversationHistoryError> {
    let work_id = match value.work_id {
        Some(raw) => Some(WorkId::new(raw)?),
        None => None,
    };
    let message_id = match value.message_id {
        Some(raw) => Some(MessageId::new(raw)?),
        None => None,
    };
    Ok(UserTurn {
        text: value.text,
        images: value.images,
        work_id,
        message_id,
        operations: value.operations,
    })
}

fn tool_call(value: ConversationToolCall) -> Result<ToolCall, ConversationHistoryError> {
    let provisional_id = match value.provisional_id {
        Some(raw) => Some(ToolCallId::new(raw)?),
        None => None,
    };
    Ok(ToolCall {
        id: ToolCallId::new(value.call_id)?,
        name: ToolName::new(value.tool_name)?,
        arguments_json: value.arguments_json,
        provenance: match value.provenance {
            ToolExecutionProvenance::TrogonaiLocal => Provenance::Local,
            ToolExecutionProvenance::ProviderExecuted => Provenance::ProviderExecuted {
                result: value.provider_result.unwrap_or_default(),
            },
        },
        provisional_id,
        resolved_display_target: None,
    })
}

fn persisted_tool_result(value: ConversationToolResult) -> Result<PersistedToolResult, ConversationHistoryError> {
    let output = value.preview.unwrap_or_default();
    let output_bytes = usize::try_from(value.output_bytes.unwrap_or(value.stored_bytes))
        .map_err(|_| ConversationHistoryError::InvalidFrame)?;
    let stored_bytes = usize::try_from(value.stored_bytes).map_err(|_| ConversationHistoryError::InvalidFrame)?;
    let truncated = matches!(
        value.completeness,
        crate::conversation_event::ArtifactCompleteness::Partial
    );
    let mut memory =
        ToolResultMemory::inline(output_bytes, stored_bytes, truncated).stored(value.artifact_ref, output.clone());
    if let Some(handle) = value.tool_image_handle {
        memory = memory.saving_images(handle);
    }
    memory = memory.carrying_output_fragments(value.output_fragments);
    if let Some(presentation) = value.committed_file_presentation {
        memory = memory.committing(presentation);
    }
    if let (Some(replay_ref), Some(replay_bytes)) = (value.command_replay_ref, value.command_replay_bytes) {
        let framed_bytes = usize::try_from(replay_bytes).map_err(|_| ConversationHistoryError::InvalidFrame)?;
        memory = memory.replayable(CommandOutputReplay::Available(CommandOutputReplayDescriptor {
            handle: replay_ref,
            framed_bytes,
        }));
    }
    if let Some(outcome) = value.command_process_presentation {
        memory = memory.ending(outcome);
    }
    if let Some(presentation) = value.terminal_action_presentation {
        memory = memory.terminating(presentation);
    }
    let created_at = (value.created_at_ms > 0).then(|| UnixMillis::new(value.created_at_ms));
    Ok(PersistedToolResult {
        call: ToolCallId::new(value.call_id)?,
        tool_name: ToolName::new(value.tool_name)?,
        status: value.status,
        output,
        memory,
        provider_native: value.provider_native,
        review_feedback: value.review_feedback,
        created_at,
        permission_feedback: value.permission_feedback,
    })
}

fn interrupted_command(
    replay_ref: Option<String>,
    replay_bytes: Option<u64>,
    artifact_ref: Option<String>,
) -> Result<Option<CancelledCommandPresentation>, ConversationHistoryError> {
    let output_replay = match (replay_ref, replay_bytes) {
        (Some(handle), Some(bytes)) => Some(CommandOutputReplay::Available(CommandOutputReplayDescriptor {
            handle,
            framed_bytes: usize::try_from(bytes).map_err(|_| ConversationHistoryError::InvalidFrame)?,
        })),
        (None, None) => None,
        _ => return Err(ConversationHistoryError::InvalidFrame),
    };
    if output_replay.is_none() && artifact_ref.is_none() {
        return Ok(None);
    }
    Ok(Some(CancelledCommandPresentation {
        output_replay,
        command_artifact_handle: artifact_ref,
    }))
}

#[cfg(test)]
#[path = "conversation_history_tests.rs"]
mod tests;
