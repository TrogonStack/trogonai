//! Appending conversation frames to a session log.

use serde::Serialize;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

use trogonai_harness_host::HostFailureError;
use trogonai_harness_host::private_state::PrivateFileHandle;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};

use crate::context_history::{self, ContextHistoryError};
use crate::conversation_event::{
    ConversationCheckpoint, ConversationContextState, ConversationEnvelope, ConversationEvent, ConversationEventError,
    append_history_turn_conversation_events, decode_conversation_envelope, encode_conversation_frame,
    validate_envelope_transition,
};
use crate::conversation_replay::ConversationReplayScan;
use crate::conversation_transition::{ConversationStateView, ConversationTransitionError, PendingToolCall};
use crate::replay::{ReplayError, read_line_at};
use crate::turn::project_snapshot_locator;

/// A sticky failure that stops further appends until the session is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationWriterFailure {
    /// Somebody else changed the log outside this writer.
    SessionWriterChanged,
    /// A write may or may not have reached storage.
    SessionPersistenceUncertain,
    /// A commit the runtime owns failed and must not continue.
    SessionCommitFailed,
}

impl ConversationWriterFailure {
    pub(crate) fn as_error(self) -> ConversationWriterError {
        match self {
            Self::SessionWriterChanged => ConversationWriterError::SessionWriterChanged,
            Self::SessionPersistenceUncertain => ConversationWriterError::SessionPersistenceUncertain,
            Self::SessionCommitFailed => ConversationWriterError::SessionCommitFailed,
        }
    }
}

/// Why a conversation log could not be written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConversationWriterError {
    /// A frame breaks the rules a conversation log must obey.
    #[error("the conversation log holds a frame this trogonai does not read")]
    InvalidConversationFrame,
    /// The log's sequence would overflow.
    #[error("the conversation sequence would overflow")]
    ConversationSequenceOverflow,
    /// The log would grow past what one session may hold.
    #[error("the conversation log would grow too large")]
    ConversationSizeOverflow,
    /// A tool call was left open when the turn ended.
    #[error("a tool call was left open when the turn ended")]
    UnresolvedToolCall,
    /// What was appended is not a conversation record.
    #[error("what was appended is not a conversation record (rule={0})")]
    InvalidConversationEvent(&'static str),
    /// A context cut does not fit the history it names.
    #[error("a context cut does not fit the history it names")]
    InvalidContextHistoryStart,
    /// A tool result names a call the log is not waiting on.
    #[error("a tool result names a call the log is not waiting on")]
    OrphanToolResult,
    /// Somebody else changed the log outside this writer.
    #[error("somebody else changed the log outside this writer")]
    SessionWriterChanged,
    /// A write may or may not have reached storage.
    #[error("a write may or may not have reached storage")]
    SessionPersistenceUncertain,
    /// A commit the runtime owns failed and must not continue.
    #[error("a commit the runtime owns failed and must not continue")]
    SessionCommitFailed,
    /// The host refused an I/O operation.
    #[error(transparent)]
    Host(#[from] HostFailureError),
}

impl From<ConversationEventError> for ConversationWriterError {
    fn from(error: ConversationEventError) -> Self {
        match error {
            ConversationEventError::InvalidEvent(rule) => Self::InvalidConversationEvent(rule),
            ConversationEventError::ArtifactRequired => Self::InvalidConversationEvent("tool-result-artifact-ref"),
            ConversationEventError::CheckpointRequiresSequence => Self::InvalidConversationEvent("checkpoint-sequence"),
            ConversationEventError::InvalidFrame | ConversationEventError::FrameTooLarge => {
                Self::InvalidConversationFrame
            }
        }
    }
}

impl From<ConversationTransitionError> for ConversationWriterError {
    fn from(error: ConversationTransitionError) -> Self {
        match error {
            ConversationTransitionError::OrphanToolResult => Self::OrphanToolResult,
            ConversationTransitionError::UnresolvedToolCall => Self::UnresolvedToolCall,
            ConversationTransitionError::InvalidConversationEvent => Self::InvalidConversationEvent("transition"),
            _ => Self::InvalidConversationFrame,
        }
    }
}

impl From<ReplayError> for ConversationWriterError {
    fn from(error: ReplayError) -> Self {
        match error {
            ReplayError::TruncatedEventFrame => Self::InvalidConversationFrame,
            _ => Self::InvalidConversationFrame,
        }
    }
}

impl From<ContextHistoryError> for ConversationWriterError {
    fn from(error: ContextHistoryError) -> Self {
        match error {
            ContextHistoryError::InvalidContextHistoryStart => Self::InvalidContextHistoryStart,
        }
    }
}

/// How far a context cut has progressed through a log scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ConversationProgress {
    point: ContextHistoryCut,
    pub(crate) pending: usize,
    coverage: u64,
    reached: bool,
    pending_assistant: Option<PendingAssistant>,
}

#[derive(Serialize)]
struct ComponentPublication<'a> {
    instance: NonZeroU64,
    state: &'a str,
    images: &'a crate::durable_state::ComponentImageAvailability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingAssistant {
    seq: u64,
    has_replay: bool,
}

#[derive(Default)]
struct OpenTurnContext {
    covered: ConversationProgress,
    written: Option<ConversationContextState>,
}

impl OpenTurnContext {
    fn prepare(&self, original: &HistoryTurn, unwritten: &mut HistoryTurn) -> Result<(), ConversationWriterError> {
        let original = original
            .execution()
            .ok_or(ConversationWriterError::InvalidConversationFrame)?;
        let target = unwritten
            .execution_mut()
            .ok_or(ConversationWriterError::InvalidConversationFrame)?;
        // The journal has one ContextState per physical turn. A late record
        // needs absolute offsets, even when the model sees just a suffix.
        if let Some(written) = &self.written {
            let mut retained = written.clone();
            context_history::retain_context_suffix(
                &mut retained.notes,
                &mut retained.initial_runtime_context,
                self.covered.point,
            );
            if retained.notes != original.context_notes
                || retained.initial_runtime_context != original.initial_runtime_context
            {
                return Err(ConversationWriterError::InvalidConversationEvent(
                    "context-state-changed",
                ));
            }
            target.context_notes.clear();
            target.initial_runtime_context = None;
        } else {
            target
                .initial_runtime_context
                .clone_from(&original.initial_runtime_context);
            target.context_notes.clone_from(&original.context_notes);
            for note in &mut target.context_notes {
                note.after_tool_steps = note
                    .after_tool_steps
                    .checked_add(self.covered.point.tool_steps)
                    .ok_or(ConversationWriterError::InvalidContextHistoryStart)?;
            }
        }
        Ok(())
    }
}

impl ConversationProgress {
    pub(crate) fn current_cut(&self) -> ContextHistoryCut {
        self.point
    }

    pub(crate) fn observe(
        &mut self,
        seq: u64,
        event: &ConversationEvent,
        cut: Option<ContextHistoryCut>,
    ) -> Result<(), ConversationWriterError> {
        if let Some(assistant) = self.pending_assistant {
            let standalone = matches!(
                event,
                ConversationEvent::Assistant(_)
                    | ConversationEvent::ContextCheckpoint(_)
                    | ConversationEvent::Interrupted(_)
            ) || matches!(event, ConversationEvent::Steering(_)) && assistant.has_replay;
            if standalone {
                self.point.tool_steps += 1;
                if let Some(target) = cut
                    && !self.reached
                    && self.point == target
                {
                    self.coverage = assistant.seq;
                    self.reached = true;
                }
            }
            self.pending_assistant = None;
        }
        if let Some(target) = cut
            && self.point == target
            && self.pending == 0
        {
            self.reached = true;
        }
        match event {
            ConversationEvent::Assistant(value) => {
                if value.standalone_response {
                    self.point.tool_steps += 1;
                } else if !value.text.is_empty() || value.provider_replay.is_some() {
                    self.pending_assistant = Some(PendingAssistant {
                        seq,
                        has_replay: value.provider_replay.is_some(),
                    });
                }
            }
            ConversationEvent::ToolCall(_) => self.pending += 1,
            ConversationEvent::ToolResult(_) => {
                if self.pending == 0 {
                    return Err(ConversationWriterError::InvalidConversationFrame);
                }
                self.pending -= 1;
                if self.pending == 0 {
                    self.point.tool_steps += 1;
                }
            }
            ConversationEvent::ExternalObservation(_) => self.point.external_observations += 1,
            ConversationEvent::ExternalObservations(values) => {
                let next = self.point.external_observations + values.len();
                if let Some(target) = cut
                    && target.turns == self.point.turns
                    && ((target.external_observations > self.point.external_observations
                        && target.external_observations < next)
                        || (target.external_observations == next
                            && values.iter().any(|value| value.after_tool_steps > target.tool_steps)))
                {
                    return Err(ConversationWriterError::InvalidContextHistoryStart);
                }
                self.point.external_observations = next;
            }
            ConversationEvent::Steering(_) => self.point.steering += 1,
            ConversationEvent::TurnCompleted(_) | ConversationEvent::Interrupted(_) => {
                self.point.turns += 1;
                self.point.tool_steps = 0;
                self.point.steering = 0;
                self.point.external_observations = 0;
                self.pending = 0;
            }
            _ => {}
        }
        if let Some(target) = cut
            && !self.reached
            && self.point == target
            && self.pending == 0
        {
            self.coverage = seq;
            self.reached = true;
        }
        Ok(())
    }
}

/// Optional sync hook for tests that inject storage faults.
#[async_trait::async_trait]
pub trait ConversationWriterSync: Send + Sync {
    /// Flushes appended bytes, or refuses to simulate a sync failure.
    async fn sync(&self, file: &mut dyn PrivateFileHandle) -> Result<(), HostFailureError>;
}

struct DefaultSync;

#[async_trait::async_trait]
impl ConversationWriterSync for DefaultSync {
    async fn sync(&self, file: &mut dyn PrivateFileHandle) -> Result<(), HostFailureError> {
        file.sync().await
    }
}

/// Owns the append-only tail of a conversation log.
pub struct ConversationWriter {
    file: Box<dyn PrivateFileHandle>,
    committed_bytes: u64,
    last_seq: u64,
    latest_checkpoint_coverage: u64,
    turn_open: bool,
    pending_tool_calls: Vec<PendingToolCall>,
    failure: Option<ConversationWriterFailure>,
    sync_hook: Arc<dyn ConversationWriterSync>,
    /// Whether opening cut bytes off the log's tail.
    cut_back_tail: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConversationPhysicalState {
    Completed,
    ActiveWork,
    IncompleteTail,
}

pub(crate) struct ConversationPhysicalAdmission {
    pub(crate) state: ConversationPhysicalState,
    opened: trogonai_harness_host::Stat,
}

impl ConversationWriter {
    pub(crate) async fn append_canonical_checkpoint(
        &mut self,
        state: &crate::durable_state::DurableSessionState,
        instance: NonZeroU64,
        checkpoint: Option<&str>,
    ) -> Result<(), ConversationWriterError> {
        self.append_canonical_checkpoint_with_predecessor(state, instance, checkpoint, None)
            .await
    }

    pub(crate) async fn append_canonical_checkpoint_with_predecessor(
        &mut self,
        state: &crate::durable_state::DurableSessionState,
        instance: NonZeroU64,
        checkpoint: Option<&str>,
        predecessor: Option<&crate::canonical_checkpoint::Predecessor>,
    ) -> Result<(), ConversationWriterError> {
        if let Some(failure) = self.failure {
            return Err(failure.as_error());
        }
        if self.turn_open {
            return Err(ConversationWriterError::InvalidConversationFrame);
        }
        let bytes = checkpoint.unwrap_or("").as_bytes();
        if bytes.len() > crate::session_metadata::MAX_RECOVERY_CHECKPOINT_BYTES {
            return Err(ConversationWriterError::InvalidConversationFrame);
        }
        let mut controls = crate::durable_state::DurableSessionState::new(
            state.id.clone(),
            state.workspace_root.clone(),
            state.created_at,
            state.preferences.clone(),
        );
        controls.origin_workspace_root = state.origin_workspace_root.clone();
        controls.updated_at = state.updated_at;
        controls.conversation_language = state.conversation_language.clone();
        controls.subagent_child = state.subagent_child;
        controls.permission_state = state.permission_state.clone();
        let mut encoded = String::new();
        crate::durable_state_codec::encode_state(&mut encoded, &controls)
            .map_err(|_| ConversationWriterError::InvalidConversationFrame)?;
        let publication = serde_json::to_value(ComponentPublication {
            instance,
            state: &encoded,
            images: &state.component_images,
        })
        .map_err(|_| ConversationWriterError::InvalidConversationFrame)?;
        let first_seq = self
            .last_seq
            .checked_add(1)
            .ok_or(ConversationWriterError::ConversationSequenceOverflow)?;
        let descriptor = crate::canonical_checkpoint::Record::Descriptor {
            instance,
            first_seq,
            chunks: bytes.len().div_ceil(crate::canonical_checkpoint::CHUNK_BYTES),
            total_bytes: bytes.len(),
            checksum: trogonai_harness_types::ContentHash::of(bytes),
            predecessor: predecessor.cloned(),
            presence: if checkpoint.is_some() {
                crate::canonical_checkpoint::Presence::Present
            } else {
                crate::canonical_checkpoint::Presence::Absent
            },
        };
        let final_seq = first_seq
            .checked_add(bytes.len().div_ceil(crate::canonical_checkpoint::CHUNK_BYTES) as u64)
            .ok_or(ConversationWriterError::ConversationSequenceOverflow)?;
        let final_frame = crate::canonical_checkpoint::frame(
            final_seq,
            state.updated_at.as_millis(),
            &descriptor,
            if state.component_images.is_empty() {
                None
            } else {
                Some(&publication)
            },
        )?;
        for (index, chunk) in bytes.chunks(crate::canonical_checkpoint::CHUNK_BYTES).enumerate() {
            let record = crate::canonical_checkpoint::chunk(instance, index, chunk, bytes.len());
            let seq = first_seq
                .checked_add(index as u64)
                .ok_or(ConversationWriterError::ConversationSequenceOverflow)?;
            let frame = crate::canonical_checkpoint::frame(seq, state.updated_at.as_millis(), &record, None)?;
            self.write_prepared(&frame).await?;
            self.last_seq = seq;
        }
        self.write_prepared(&final_frame).await?;
        self.last_seq = final_seq;
        Ok(())
    }

    /// Opens a writer over an empty or partially written log.
    ///
    /// On success the caller's handle is owned by the writer.
    ///
    /// # Errors
    ///
    /// Returns [`ConversationWriterError`] when the existing log cannot be
    /// replayed or repaired.
    pub async fn open(file: Box<dyn PrivateFileHandle>) -> Result<Self, ConversationWriterError> {
        Self::open_with_sync(file, Arc::new(DefaultSync)).await
    }

    async fn open_with_sync(
        file: Box<dyn PrivateFileHandle>,
        sync_hook: Arc<dyn ConversationWriterSync>,
    ) -> Result<Self, ConversationWriterError> {
        let length = file_length(&*file).await.map_err(ConversationWriterError::Host)?;
        let text = if length == 0 {
            String::new()
        } else {
            let bytes = file
                .read_all(usize::try_from(length).unwrap_or(usize::MAX))
                .await
                .map_err(ConversationWriterError::Host)?;
            String::from_utf8(bytes).map_err(|_| ConversationWriterError::InvalidConversationFrame)?
        };
        let mut writer = Self {
            file,
            committed_bytes: 0,
            last_seq: 0,
            latest_checkpoint_coverage: 0,
            turn_open: false,
            pending_tool_calls: Vec::new(),
            failure: None,
            sync_hook,
            cut_back_tail: false,
        };
        writer.replay_existing(&text, length).await?;
        Ok(writer)
    }

    pub(crate) async fn open_with_replay_scan(
        file: Box<dyn PrivateFileHandle>,
        replay_scan: Option<&mut ConversationReplayScan>,
        store: &trogonai_harness_host::PrivateStore,
    ) -> Result<Self, crate::conversation_storage::ConversationStorageError> {
        Self::open_with_sync_and_scan(file, Arc::new(DefaultSync), replay_scan, store).await
    }

    pub(crate) async fn open_without_repair(
        file: Box<dyn PrivateFileHandle>,
        replay_scan: &mut ConversationReplayScan,
        store: &trogonai_harness_host::PrivateStore,
    ) -> Result<(Self, ConversationPhysicalAdmission), crate::conversation_storage::ConversationStorageError> {
        let opened = file.stat().await.map_err(ConversationWriterError::Host)?;
        let length = opened.size;
        let bytes = file
            .read_all(usize::try_from(length).unwrap_or(usize::MAX))
            .await
            .map_err(ConversationWriterError::Host)?;
        let text = String::from_utf8(bytes).map_err(|_| ConversationWriterError::InvalidConversationFrame)?;
        if text.len() as u64 != length {
            return Err(crate::conversation_storage::ConversationStorageError::InvalidMetadata);
        }
        let mut writer = Self {
            file,
            committed_bytes: 0,
            last_seq: 0,
            latest_checkpoint_coverage: 0,
            turn_open: false,
            pending_tool_calls: Vec::new(),
            failure: None,
            sync_hook: Arc::new(DefaultSync),
            cut_back_tail: false,
        };
        let physical = writer
            .replay_existing_with_scan(&text, length, Some(replay_scan), false)
            .await?;
        let admission = ConversationPhysicalAdmission {
            state: physical,
            opened,
        };
        if physical == ConversationPhysicalState::Completed {
            writer.confirm_read_only_admission(&admission, store, &text).await?;
        }
        Ok((writer, admission))
    }

    pub(crate) async fn confirm_read_only_admission(
        &self,
        admission: &ConversationPhysicalAdmission,
        store: &trogonai_harness_host::PrivateStore,
        text: &str,
    ) -> Result<(), crate::conversation_storage::ConversationStorageError> {
        let scan = crate::canonical_checkpoint::Scan::text(text)
            .map_err(|_| crate::conversation_storage::ConversationStorageError::InvalidMetadata)?;
        crate::conversation_storage::validate_opened_writer_admission(
            store,
            &scan,
            &scan,
            self.file.as_ref(),
            admission.opened,
        )
        .await
    }

    async fn open_with_sync_and_scan(
        file: Box<dyn PrivateFileHandle>,
        sync_hook: Arc<dyn ConversationWriterSync>,
        replay_scan: Option<&mut ConversationReplayScan>,
        store: &trogonai_harness_host::PrivateStore,
    ) -> Result<Self, crate::conversation_storage::ConversationStorageError> {
        let opened = file.stat().await.map_err(ConversationWriterError::Host)?;
        let length = opened.size;
        let text = if length == 0 {
            String::new()
        } else {
            let bytes = file
                .read_all(usize::try_from(length).unwrap_or(usize::MAX))
                .await
                .map_err(ConversationWriterError::Host)?;
            String::from_utf8(bytes).map_err(|_| ConversationWriterError::InvalidConversationFrame)?
        };
        let mut writer = Self {
            file,
            committed_bytes: 0,
            last_seq: 0,
            latest_checkpoint_coverage: 0,
            turn_open: false,
            pending_tool_calls: Vec::new(),
            failure: None,
            sync_hook,
            cut_back_tail: false,
        };
        if text.len() as u64 != length {
            return Err(crate::conversation_storage::ConversationStorageError::InvalidMetadata);
        }
        writer.replay_existing_with_scan(&text, length, None, false).await?;
        let complete = text.rfind('\n').map(|index| &text[..=index]).unwrap_or("");
        let scan = crate::canonical_checkpoint::Scan::text(complete)
            .map_err(|_| crate::conversation_storage::ConversationStorageError::InvalidMetadata)?;
        let retained_bytes = usize::try_from(writer.committed_bytes)
            .map_err(|_| crate::conversation_storage::ConversationStorageError::InvalidMetadata)?;
        let retained_text = text
            .get(..retained_bytes)
            .ok_or(crate::conversation_storage::ConversationStorageError::InvalidMetadata)?;
        let retained = crate::canonical_checkpoint::Scan::text(retained_text)
            .map_err(|_| crate::conversation_storage::ConversationStorageError::InvalidMetadata)?;
        if retained.bytes != writer.committed_bytes || retained.last_seq != writer.last_seq {
            return Err(crate::conversation_storage::ConversationStorageError::InvalidMetadata);
        }
        crate::conversation_storage::validate_opened_writer_admission(
            store,
            &scan,
            &retained,
            writer.file.as_ref(),
            opened,
        )
        .await?;
        drop(retained);
        drop(scan);
        writer = Self {
            file: writer.file,
            committed_bytes: 0,
            last_seq: 0,
            latest_checkpoint_coverage: 0,
            turn_open: false,
            pending_tool_calls: Vec::new(),
            failure: None,
            sync_hook: writer.sync_hook,
            cut_back_tail: false,
        };
        writer
            .replay_existing_with_scan(&text, length, replay_scan, true)
            .await?;
        Ok(writer)
    }

    async fn replay_existing(&mut self, text: &str, length: u64) -> Result<(), ConversationWriterError> {
        self.replay_existing_with_scan(text, length, None, true)
            .await
            .map(|_| ())
    }

    async fn replay_existing_with_scan(
        &mut self,
        text: &str,
        length: u64,
        mut replay_scan: Option<&mut ConversationReplayScan>,
        repair: bool,
    ) -> Result<ConversationPhysicalState, ConversationWriterError> {
        let tail = text.rsplit_once('\n').map_or(text, |(_, tail)| tail);
        if !tail.is_empty() && crate::canonical_checkpoint::recognizable_canonical_tail(tail)? {
            return Err(ConversationWriterError::InvalidConversationFrame);
        }
        let complete = text.rfind('\n').map(|index| &text[..=index]).unwrap_or("");
        crate::canonical_checkpoint::Scan::text(complete)?;
        let mut offset = 0u64;
        let mut open_turn_offset: Option<u64> = None;
        let mut open_turn_prior_seq = 0u64;
        let mut checkpointed_turn = false;
        while offset < length {
            let line = match read_line_at(text, offset, length) {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(ReplayError::TruncatedEventFrame) => {
                    if repair {
                        self.cut_back_tail = true;
                        self.file
                            .set_length(offset)
                            .await
                            .map_err(ConversationWriterError::Host)?;
                        self.sync_hook
                            .sync(self.file.as_mut())
                            .await
                            .map_err(ConversationWriterError::Host)?;
                    }
                    self.committed_bytes = offset;
                    break;
                }
                Err(error) => return Err(error.into()),
            };
            let decoded = decode_conversation_envelope(line.bytes)?;
            validate_envelope_transition(&self.state_view(), &decoded)?;
            match &decoded.event {
                ConversationEvent::ComponentPublication
                | ConversationEvent::ReplyUsage(_)
                | ConversationEvent::TaskContract(_)
                | ConversationEvent::TranscriptAdopted(_) => {
                    if open_turn_offset.is_some() {
                        return Err(ConversationWriterError::InvalidConversationFrame);
                    }
                }
                ConversationEvent::User(_) => {
                    if open_turn_offset.is_some() {
                        return Err(ConversationWriterError::InvalidConversationFrame);
                    }
                    open_turn_offset = Some(offset);
                    open_turn_prior_seq = self.last_seq;
                }
                ConversationEvent::TurnCompleted(_) | ConversationEvent::Interrupted(_) => {
                    if open_turn_offset.is_none() {
                        return Err(ConversationWriterError::InvalidConversationFrame);
                    }
                    open_turn_offset = None;
                    checkpointed_turn = false;
                }
                ConversationEvent::ContextCheckpoint(_) => {
                    if open_turn_offset.is_some() {
                        open_turn_offset = Some(line.next_offset);
                        open_turn_prior_seq = decoded.seq;
                        checkpointed_turn = true;
                    }
                }
                ConversationEvent::Assistant(_)
                | ConversationEvent::ToolCall(_)
                | ConversationEvent::ToolResult(_)
                | ConversationEvent::ContextState(_)
                | ConversationEvent::ExternalObservation(_)
                | ConversationEvent::ExternalObservations(_)
                | ConversationEvent::Steering(_) => {
                    if open_turn_offset.is_none() {
                        return Err(ConversationWriterError::InvalidConversationFrame);
                    }
                }
            }
            self.apply_replayed_event(decoded.seq, &decoded.event)?;
            if let Some(scan) = replay_scan.as_deref_mut() {
                scan.observe(offset, decoded.seq, &decoded.event)
                    .map_err(|_| ConversationWriterError::InvalidConversationFrame)?;
            }
            offset = line.next_offset;
            self.committed_bytes = offset;
        }
        let physical = if offset < length {
            ConversationPhysicalState::IncompleteTail
        } else if open_turn_offset.is_some() {
            ConversationPhysicalState::ActiveWork
        } else {
            ConversationPhysicalState::Completed
        };
        if let Some(truncate_from) = open_turn_offset {
            if repair {
                self.cut_back_tail |= truncate_from < length;
                self.file
                    .set_length(truncate_from)
                    .await
                    .map_err(ConversationWriterError::Host)?;
                self.sync_hook
                    .sync(self.file.as_mut())
                    .await
                    .map_err(ConversationWriterError::Host)?;
            }
            self.clear_pending_tool_calls();
            self.committed_bytes = truncate_from;
            self.last_seq = open_turn_prior_seq;
            self.turn_open = checkpointed_turn;
            if let Some(scan) = replay_scan {
                scan.reset_after_truncate(self.last_seq, self.turn_open);
            }
        }
        Ok(physical)
    }

    /// The last sequence number written.
    #[must_use]
    pub const fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// How many bytes of the log this writer owns.
    #[must_use]
    pub const fn committed_bytes(&self) -> u64 {
        self.committed_bytes
    }

    /// Whether opening the log cut bytes off its tail: a torn frame, or a turn
    /// open past its last context checkpoint.
    #[must_use]
    pub(crate) const fn cut_back_tail(&self) -> bool {
        self.cut_back_tail
    }

    /// Whether a turn is still open in the log.
    #[must_use]
    pub const fn turn_open(&self) -> bool {
        self.turn_open
    }

    /// The furthest checkpoint coverage already on disk.
    #[must_use]
    pub const fn latest_checkpoint_coverage(&self) -> u64 {
        self.latest_checkpoint_coverage
    }

    /// A sticky failure that stops further appends, if one was recorded.
    #[must_use]
    pub const fn failure(&self) -> Option<ConversationWriterFailure> {
        self.failure
    }

    /// Records a sticky failure the runtime owns.
    pub const fn set_commit_failed(&mut self) {
        self.failure = Some(ConversationWriterFailure::SessionCommitFailed);
    }

    /// How many tool calls are still waiting for a result.
    #[must_use]
    pub fn pending_tool_call_count(&self) -> usize {
        self.pending_tool_calls.len()
    }

    /// Appends one conversation frame and returns its sequence number.
    ///
    /// # Errors
    ///
    /// Returns [`ConversationWriterError`] when the frame would break the log,
    /// or when a prior sticky failure is recorded.
    pub async fn append(
        &mut self,
        timestamp_ms: i64,
        event: ConversationEvent,
    ) -> Result<u64, ConversationWriterError> {
        self.append_with_usage_totals(timestamp_ms, event, None).await
    }

    pub(crate) async fn append_with_usage_totals(
        &mut self,
        timestamp_ms: i64,
        event: ConversationEvent,
        totals: Option<crate::conversation_event::CompatibilityUsageTotals>,
    ) -> Result<u64, ConversationWriterError> {
        if let Some(failure) = self.failure {
            return Err(failure.as_error());
        }
        let seq = self
            .last_seq
            .checked_add(1)
            .ok_or(ConversationWriterError::ConversationSequenceOverflow)?;
        let event_schema = crate::conversation_event::conversation_event_schema(&event);
        let envelope = ConversationEnvelope {
            compatibility_usage_totals: totals,
            schema_version: if totals.is_some() {
                event_schema.max(crate::conversation_frame::ACCOUNTING_CONVERSATION_SCHEMA_VERSION)
            } else {
                event_schema
            },
            seq,
            timestamp_ms,
            event: event.clone(),
        };
        validate_envelope_transition(&self.state_view(), &envelope)?;
        let turn_open = next_conversation_turn_open(self.turn_open, &event)?;
        let completed_index = match &event {
            ConversationEvent::ToolCall(call) => {
                self.pending_tool_calls.push(PendingToolCall {
                    call_id: call.call_id.clone(),
                    tool_name: call.tool_name.clone(),
                    seq,
                });
                None
            }
            ConversationEvent::ToolResult(result) => self.pending_index(&result.call_id),
            _ => None,
        };
        let frame = encode_conversation_frame(&envelope)?;
        self.write_prepared(&frame).await?;
        self.last_seq = seq;
        self.turn_open = turn_open;
        if let Some(index) = completed_index {
            self.pending_tool_calls.remove(index);
        }
        if matches!(event, ConversationEvent::Interrupted(_)) {
            self.clear_pending_tool_calls();
        }
        if let ConversationEvent::ContextCheckpoint(checkpoint) = event {
            self.latest_checkpoint_coverage = checkpoint.covers_through_seq;
        }
        Ok(seq)
    }

    /// Appends the conversation events one history turn projects to.
    pub async fn append_history_turn(
        &mut self,
        timestamp_ms: i64,
        turn: &HistoryTurn,
    ) -> Result<(), ConversationWriterError> {
        self.append_history_turn_with_usage_totals(timestamp_ms, turn, None)
            .await
    }

    pub(crate) async fn append_history_turn_with_usage_totals(
        &mut self,
        timestamp_ms: i64,
        turn: &HistoryTurn,
        totals: Option<crate::conversation_event::CompatibilityUsageTotals>,
    ) -> Result<(), ConversationWriterError> {
        if matches!(turn, HistoryTurn::CompactedSummary(_)) {
            let summary = match turn {
                HistoryTurn::CompactedSummary(entry) => entry,
                _ => unreachable!(),
            };
            _ = self
                .append_with_usage_totals(
                    timestamp_ms,
                    ConversationEvent::ContextCheckpoint(ConversationCheckpoint {
                        covers_through_seq: self.last_seq,
                        summary: summary.summary.clone(),
                    }),
                    totals,
                )
                .await?;
            return Ok(());
        }
        self.append_turn_batch(timestamp_ms, turn, None, None, totals).await
    }

    pub(crate) async fn append_projected_history_turn(
        &mut self,
        timestamp_ms: i64,
        logical: &HistoryTurn,
        physical: &HistoryTurn,
        images: &crate::logical_read::ImageBindings,
    ) -> Result<(), ConversationWriterError> {
        if self.turn_open || matches!(logical, HistoryTurn::CompactedSummary(_)) {
            return Err(ConversationWriterError::InvalidConversationFrame);
        }
        let (events, projections) = crate::logical_read::projected_events(logical, physical, images)?;
        self.append_batch(timestamp_ms, &events, None, Some(&projections)).await
    }

    /// Appends a compaction checkpoint, optionally with a retained prefix turn.
    pub async fn append_context_compaction(
        &mut self,
        timestamp_ms: i64,
        summary: CompactedSummaryHistoryTurn,
        prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
    ) -> Result<(), ConversationWriterError> {
        if let Some(entry) = prefix {
            if !entry.assistant.is_empty() {
                return Err(ConversationWriterError::InvalidConversationEvent("compaction-sequence"));
            }
            self.append_turn_batch(
                timestamp_ms,
                &HistoryTurn::Assistant(Box::new(entry)),
                Some(summary.summary.as_str()),
                retained_from,
                None,
            )
            .await
        } else {
            let coverage = if let Some(cut) = retained_from {
                self.context_coverage(cut, &[]).await?
            } else {
                self.last_seq
            };
            _ = self
                .append(
                    timestamp_ms,
                    ConversationEvent::ContextCheckpoint(ConversationCheckpoint {
                        covers_through_seq: coverage,
                        summary: summary.summary,
                    }),
                )
                .await?;
            Ok(())
        }
    }

    /// Reads everything this writer has committed so far.
    pub(crate) async fn read_committed(&self) -> Result<Vec<u8>, ConversationWriterError> {
        let size =
            usize::try_from(self.committed_bytes).map_err(|_| ConversationWriterError::ConversationSizeOverflow)?;
        let bytes = self.file.read_all(size).await.map_err(ConversationWriterError::Host)?;
        if bytes.len() != size {
            return Err(ConversationWriterError::InvalidConversationFrame);
        }
        Ok(bytes)
    }

    async fn append_turn_batch(
        &mut self,
        timestamp_ms: i64,
        turn: &HistoryTurn,
        checkpoint_summary: Option<&str>,
        retained_from: Option<ContextHistoryCut>,
        totals: Option<crate::conversation_event::CompatibilityUsageTotals>,
    ) -> Result<(), ConversationWriterError> {
        let unwritten = if self.turn_open {
            let mut progress = ConversationProgress::default();
            let context = self.scan_context(&mut progress, None).await?;
            let view = context_history::context_history_range(
                std::slice::from_ref(turn),
                ContextHistoryCut {
                    tool_steps: progress.point.tool_steps,
                    steering: progress.point.steering,
                    external_observations: progress.point.external_observations,
                    ..ContextHistoryCut::default()
                },
                None,
            )?;
            let mut turns = view.into_iter();
            let (Some(mut only), None) = (turns.next(), turns.next()) else {
                return Err(ConversationWriterError::InvalidConversationEvent("compaction-history"));
            };
            context.prepare(turn, &mut only)?;
            only
        } else {
            turn.clone()
        };
        let mut events = Vec::new();
        append_history_turn_conversation_events(&mut events, &unwritten)?;
        let start = usize::from(self.turn_open);
        if let Some(summary) = checkpoint_summary {
            events.pop();
            let covers_through_seq = if let Some(cut) = retained_from {
                self.context_coverage(cut, &events[start..]).await?
            } else {
                self.last_seq
                    .checked_add(
                        u64::try_from(events.len().saturating_sub(start))
                            .map_err(|_| ConversationWriterError::ConversationSequenceOverflow)?,
                    )
                    .ok_or(ConversationWriterError::ConversationSequenceOverflow)?
            };
            events.push(ConversationEvent::ContextCheckpoint(ConversationCheckpoint {
                covers_through_seq,
                summary: summary.to_owned(),
            }));
        }
        for event in &mut events[start..] {
            if let ConversationEvent::User(user) = event {
                for image in &mut user.images {
                    if let Some(saved) = image.snapshot_path.as_deref()
                        && Path::new(saved).is_absolute()
                    {
                        image.snapshot_path = Some(project_snapshot_locator(Path::new(saved)).into_owned());
                    }
                }
            }
        }
        self.append_batch(timestamp_ms, &events[start..], totals, None).await
    }

    async fn scan_context(
        &self,
        progress: &mut ConversationProgress,
        cut: Option<ContextHistoryCut>,
    ) -> Result<OpenTurnContext, ConversationWriterError> {
        let mut context = OpenTurnContext::default();
        progress.coverage = self.latest_checkpoint_coverage;
        let text = self.read_committed_text().await?;
        let mut offset = 0u64;
        while offset < self.committed_bytes {
            let line = read_line_at(&text, offset, self.committed_bytes)?
                .ok_or(ConversationWriterError::InvalidConversationFrame)?;
            let decoded = decode_conversation_envelope(line.bytes)?;
            if decoded.seq > self.latest_checkpoint_coverage {
                progress.observe(decoded.seq, &decoded.event, cut)?;
            } else if cut.is_none() {
                context.covered.observe(decoded.seq, &decoded.event, None)?;
            }
            if cut.is_none() {
                match decoded.event {
                    ConversationEvent::User(_) => {
                        context.written = None;
                        if decoded.seq > self.latest_checkpoint_coverage {
                            context.covered = ConversationProgress::default();
                        }
                    }
                    ConversationEvent::ContextState(value) => context.written = Some(value),
                    _ => {}
                }
            }
            offset = line.next_offset;
        }
        Ok(context)
    }

    pub(crate) async fn context_coverage(
        &self,
        cut: ContextHistoryCut,
        upcoming: &[ConversationEvent],
    ) -> Result<u64, ConversationWriterError> {
        let mut progress = ConversationProgress::default();
        self.scan_context(&mut progress, Some(cut)).await?;
        for (index, event) in upcoming.iter().enumerate() {
            let seq = self
                .last_seq
                .checked_add(index as u64 + 1)
                .ok_or(ConversationWriterError::ConversationSequenceOverflow)?;
            progress.observe(seq, event, Some(cut))?;
        }
        if !progress.reached && cut != ContextHistoryCut::default() {
            return Err(ConversationWriterError::InvalidContextHistoryStart);
        }
        Ok(progress.coverage)
    }

    async fn append_batch(
        &mut self,
        timestamp_ms: i64,
        events: &[ConversationEvent],
        totals: Option<crate::conversation_event::CompatibilityUsageTotals>,
        projections: Option<&[Option<crate::logical_read::ReadResultProjection>]>,
    ) -> Result<(), ConversationWriterError> {
        if let Some(failure) = self.failure {
            return Err(failure.as_error());
        }
        if events.is_empty() {
            return Ok(());
        }
        if projections.is_some_and(|projections| projections.len() != events.len()) {
            return Err(ConversationWriterError::InvalidConversationFrame);
        }
        if !self.pending_tool_calls.is_empty() {
            return Err(ConversationWriterError::UnresolvedToolCall);
        }
        let mut pending = Vec::new();
        let mut out = String::new();
        let mut seq = self.last_seq;
        let mut checkpoint_coverage = self.latest_checkpoint_coverage;
        let mut turn_open = self.turn_open;
        for (event_index, event) in events.iter().enumerate() {
            seq = seq
                .checked_add(1)
                .ok_or(ConversationWriterError::ConversationSequenceOverflow)?;
            let projection = projections.and_then(|projections| projections[event_index].as_ref());
            let event_schema = if let Some(projection) = projection {
                projection.frame_schema()
            } else {
                crate::conversation_event::conversation_event_schema(event)
            };
            let last = event_index + 1 == events.len();
            let envelope = ConversationEnvelope {
                compatibility_usage_totals: if last { totals } else { None },
                schema_version: if totals.is_some() && last {
                    event_schema.max(crate::conversation_frame::ACCOUNTING_CONVERSATION_SCHEMA_VERSION)
                } else {
                    event_schema
                },
                seq,
                timestamp_ms,
                event: event.clone(),
            };
            validate_envelope_transition(
                &ConversationStateView {
                    last_seq: seq - 1,
                    latest_checkpoint_coverage: checkpoint_coverage,
                    pending_tool_calls: pending.clone(),
                },
                &envelope,
            )?;
            turn_open = next_conversation_turn_open(turn_open, event)?;
            match event {
                ConversationEvent::ToolCall(call) => pending.push(PendingToolCall {
                    call_id: call.call_id.clone(),
                    tool_name: call.tool_name.clone(),
                    seq,
                }),
                ConversationEvent::ToolResult(result) => {
                    if let Some(index) = pending.iter().position(|call| call.call_id == result.call_id) {
                        pending.remove(index);
                    }
                }
                ConversationEvent::Interrupted(_) => pending.clear(),
                ConversationEvent::ContextCheckpoint(checkpoint) => {
                    checkpoint_coverage = checkpoint.covers_through_seq;
                }
                _ => {}
            }
            let frame = match projection {
                Some(projection) => crate::logical_read::encode_frame(&envelope, projection)?,
                None => encode_conversation_frame(&envelope)?,
            };
            out.push_str(&frame);
        }
        if !pending.is_empty() {
            return Err(ConversationWriterError::UnresolvedToolCall);
        }
        self.write_prepared(&out).await?;
        self.last_seq = seq;
        self.latest_checkpoint_coverage = checkpoint_coverage;
        self.turn_open = turn_open;
        Ok(())
    }

    async fn write_prepared(&mut self, bytes: &str) -> Result<(), ConversationWriterError> {
        if let Some(failure) = self.failure {
            return Err(failure.as_error());
        }
        let next_bytes = self
            .committed_bytes
            .checked_add(u64::try_from(bytes.len()).map_err(|_| ConversationWriterError::ConversationSizeOverflow)?)
            .ok_or(ConversationWriterError::ConversationSizeOverflow)?;
        self.confirm_unchanged().await?;
        if let Err(error) = self.file.write_at(self.committed_bytes, bytes.as_bytes()).await {
            return self.rollback_append(error).await;
        }
        if let Err(error) = self.sync_hook.sync(self.file.as_mut()).await {
            return self.rollback_append(error).await;
        }
        self.committed_bytes = next_bytes;
        Ok(())
    }

    /// Fails, and stays failed, once the log no longer ends where this writer
    /// last committed: another writer changed it.
    pub(crate) async fn confirm_unchanged(&mut self) -> Result<(), ConversationWriterError> {
        let current_length = file_length(self.file.as_ref())
            .await
            .map_err(ConversationWriterError::Host)?;
        if current_length == self.committed_bytes {
            return Ok(());
        }
        self.failure = Some(ConversationWriterFailure::SessionWriterChanged);
        Err(ConversationWriterError::SessionWriterChanged)
    }

    async fn rollback_append(&mut self, original: HostFailureError) -> Result<(), ConversationWriterError> {
        self.failure = Some(ConversationWriterFailure::SessionPersistenceUncertain);
        if self.file.set_length(self.committed_bytes).await.is_err() {
            return Err(ConversationWriterError::SessionPersistenceUncertain);
        }
        if self.sync_hook.sync(self.file.as_mut()).await.is_err() {
            return Err(ConversationWriterError::SessionPersistenceUncertain);
        }
        self.failure = None;
        Err(map_host_to_writer(original))
    }

    fn apply_replayed_event(&mut self, seq: u64, event: &ConversationEvent) -> Result<(), ConversationWriterError> {
        let turn_open = next_conversation_turn_open(self.turn_open, event)?;
        match event {
            ConversationEvent::ToolCall(call) => {
                self.pending_tool_calls.push(PendingToolCall {
                    call_id: call.call_id.clone(),
                    tool_name: call.tool_name.clone(),
                    seq,
                });
            }
            ConversationEvent::ToolResult(result) => {
                let index = self
                    .pending_index(&result.call_id)
                    .ok_or(ConversationWriterError::OrphanToolResult)?;
                self.pending_tool_calls.remove(index);
            }
            ConversationEvent::ContextCheckpoint(checkpoint) => {
                self.latest_checkpoint_coverage = checkpoint.covers_through_seq;
            }
            ConversationEvent::Interrupted(_) => self.clear_pending_tool_calls(),
            ConversationEvent::ComponentPublication
            | ConversationEvent::ReplyUsage(_)
            | ConversationEvent::TaskContract(_)
            | ConversationEvent::TranscriptAdopted(_)
            | ConversationEvent::User(_)
            | ConversationEvent::Assistant(_)
            | ConversationEvent::ContextState(_)
            | ConversationEvent::ExternalObservation(_)
            | ConversationEvent::ExternalObservations(_)
            | ConversationEvent::Steering(_)
            | ConversationEvent::TurnCompleted(_) => {}
        }
        self.last_seq = seq;
        self.turn_open = turn_open;
        Ok(())
    }

    fn pending_index(&self, call_id: &str) -> Option<usize> {
        self.pending_tool_calls
            .iter()
            .position(|pending| pending.call_id == call_id)
    }

    fn clear_pending_tool_calls(&mut self) {
        self.pending_tool_calls.clear();
    }

    fn state_view(&self) -> ConversationStateView {
        ConversationStateView {
            last_seq: self.last_seq,
            latest_checkpoint_coverage: self.latest_checkpoint_coverage,
            pending_tool_calls: self.pending_tool_calls.clone(),
        }
    }

    async fn read_committed_text(&self) -> Result<String, ConversationWriterError> {
        let size =
            usize::try_from(self.committed_bytes).map_err(|_| ConversationWriterError::ConversationSizeOverflow)?;
        let bytes = self.file.read_all(size).await.map_err(ConversationWriterError::Host)?;
        String::from_utf8(bytes).map_err(|_| ConversationWriterError::InvalidConversationFrame)
    }
}

pub(crate) fn next_conversation_turn_open(
    open: bool,
    event: &ConversationEvent,
) -> Result<bool, ConversationWriterError> {
    Ok(match event {
        ConversationEvent::ComponentPublication
        | ConversationEvent::ReplyUsage(_)
        | ConversationEvent::TaskContract(_)
        | ConversationEvent::TranscriptAdopted(_) => {
            if open {
                return Err(ConversationWriterError::InvalidConversationFrame);
            }
            false
        }
        ConversationEvent::User(_) => {
            if open {
                return Err(ConversationWriterError::InvalidConversationFrame);
            }
            true
        }
        ConversationEvent::TurnCompleted(_) | ConversationEvent::Interrupted(_) => {
            if open {
                false
            } else {
                return Err(ConversationWriterError::InvalidConversationFrame);
            }
        }
        ConversationEvent::Assistant(_)
        | ConversationEvent::ToolCall(_)
        | ConversationEvent::ToolResult(_)
        | ConversationEvent::ContextState(_)
        | ConversationEvent::ExternalObservation(_)
        | ConversationEvent::ExternalObservations(_)
        | ConversationEvent::Steering(_) => {
            if open {
                true
            } else {
                return Err(ConversationWriterError::InvalidConversationFrame);
            }
        }
        ConversationEvent::ContextCheckpoint(_) => open,
    })
}

fn map_host_to_writer(error: HostFailureError) -> ConversationWriterError {
    ConversationWriterError::Host(error)
}

async fn file_length(file: &dyn PrivateFileHandle) -> Result<u64, HostFailureError> {
    Ok(file.stat().await?.size)
}

#[cfg(test)]
#[path = "conversation_writer_tests.rs"]
mod tests;
