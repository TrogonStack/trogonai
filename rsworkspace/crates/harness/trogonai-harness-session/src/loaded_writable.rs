//! A conversation-format session this run holds open for writing.

use crate::constants::LOADED_WRITABLE_TRACE_SCOPE as TRACE_SCOPE;
use std::num::NonZeroU64;
use std::path::Path;

use trogonai_harness_host::Entropy;
use trogonai_harness_host::private_state::{DurableError, PrivateStore};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_types::ModelRecoveryCause;
use trogonai_harness_types::config::ConversationLanguage;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::time::UnixMillis;

use crate::child_store::SessionChildCapability;
use crate::conversation_event::ConversationEvent;
use crate::conversation_recovery::OpenTurnFate;
use crate::conversation_replay::ConversationReplayScan;
use crate::conversation_storage::{
    ConversationStorageError, create_conversation_storage, load_conversation_state_at_boundary, metadata_from_state,
    replace_session_metadata, write_conversation_control_state, write_conversation_metadata,
    write_conversation_recovery_state,
};
use crate::conversation_writer::{ConversationWriter, ConversationWriterError};
use crate::display_metadata::DisplayMetadata;
use crate::durable_state::DurableSessionState;
use crate::event_log::{HistoryTurnCommitted, PreferencesChanged, RecoveryCheckpointSet, WorkspaceRebound};
use crate::execution_externalization::{ExternalizationError, externalize_conversation_turn_results};
use crate::layout;
use crate::log::{WritableSessionDir, managed_leaf, open_managed_file};
use crate::log_markers::{EVENTS_FILE, MANIFEST_FILE, OpenMode};
use crate::migration::SourceLength;
use crate::replay::CommitPosition;
use crate::resume_view::{Capture, View, WriteViewError};
use crate::session_metadata::{SessionMetadataError, TitleOrigin};
use crate::writable::{ChildCapabilityUnavailableError, ExternalPrompt, MigrationSource};

/// What this run knows about the prompt it is answering.
pub use crate::writable::ExternalPromptOrigin;

/// Why a loaded session could not be written to.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoadedWritableError {
    /// The writer lock was released.
    #[error("this session's writer lock was released")]
    WriterParked,
    /// A prior sticky writer failure blocks further appends.
    #[error(transparent)]
    Writer(#[from] ConversationWriterError),
    /// The session has no hold on what sits beside its log.
    #[error(transparent)]
    ChildCapability(#[from] ChildCapabilityUnavailableError),
    /// Metadata could not be written.
    #[error(transparent)]
    Metadata(#[from] SessionMetadataError),
    /// A sidecar could not be written.
    #[error(transparent)]
    Storage(#[from] ConversationStorageError),
    /// Tool results could not be filed beside the log.
    #[error(transparent)]
    Externalize(#[from] ExternalizationError),
    /// The host refused a durable write.
    #[error(transparent)]
    Durable(#[from] DurableError),
    /// A workspace rebound would change immutable identity.
    #[error("the session's workspace identity cannot be changed that way")]
    ImmutableSessionIdentity,
}

/// What a commit appends to the conversation log or its sidecars.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum SessionUpdate {
    /// A completed reply retained independently of history publication.
    ReplyUsageRecorded(crate::reply_usage::ReplyUsage),
    /// A snapshot of the task contract the session is held to.
    TaskContractRecorded(Box<crate::task_contract::TaskContractRecord>),
    /// The transcript an accepted model call was sent in place of the assembled one.
    TranscriptAdopted(Box<crate::adopted_transcript::AdoptedTranscriptRecord>),
    /// Preferences changed beside the log.
    PreferencesChanged(PreferencesChanged),
    /// The session moved to another project.
    WorkspaceRebound(WorkspaceRebound),
    /// A turn finished.
    HistoryTurnCommitted(HistoryTurnCommitted),
    /// A recovery checkpoint was set.
    RecoveryCheckpointSet(RecoveryCheckpointSet),
    /// A recovery checkpoint was cleared.
    RecoveryCheckpointCleared,
}

/// A turn the caller kept live after this session definitely refused to save it.
///
/// It is written again, in order, before the next commit or at close. A turn is
/// never held after an uncertain refusal, because the log may already name it.
#[derive(Debug, Clone)]
struct RefusedHistoryTurn {
    timestamp_ms: i64,
    payload: HistoryTurnCommitted,
}

/// A conversation-format session held open for writing.
pub struct LoadedWritableSession {
    log: WritableSessionDir,
    active_id: SessionId,
    state: DurableSessionState,
    conversation_writer: ConversationWriter,
    freshly_started: bool,
    child_capability: Option<SessionChildCapability>,
    position: CommitPosition,
    migration_source: Option<MigrationSource>,
    external_prompt: ExternalPrompt,
    resume_view_stale: bool,
    refused_tail: Vec<RefusedHistoryTurn>,
}

impl std::fmt::Debug for LoadedWritableSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedWritableSession")
            .field("active_id", &self.active_id)
            .field("position", &self.position)
            .field("freshly_started", &self.freshly_started)
            .field("refused_tail", &self.refused_tail.len())
            .finish_non_exhaustive()
    }
}

impl LoadedWritableSession {
    /// A conversation session after import or resume opened it for writing.
    pub(crate) fn imported(
        log: WritableSessionDir,
        state: DurableSessionState,
        conversation_writer: ConversationWriter,
        position: CommitPosition,
        child_capability: SessionChildCapability,
        migration_source: MigrationSource,
    ) -> Self {
        let active_id = log.session_id().clone();
        Self {
            log,
            active_id,
            state,
            conversation_writer,
            position,
            freshly_started: false,
            child_capability: Some(child_capability),
            migration_source: Some(migration_source),
            external_prompt: ExternalPrompt::default(),
            resume_view_stale: false,
            refused_tail: Vec::new(),
        }
    }

    /// A conversation session created or opened for writing.
    pub(crate) fn opened(
        log: WritableSessionDir,
        state: DurableSessionState,
        conversation_writer: ConversationWriter,
        position: CommitPosition,
        freshly_started: bool,
        child_capability: Option<SessionChildCapability>,
        migration_source: Option<MigrationSource>,
    ) -> Self {
        let active_id = log.session_id().clone();
        Self {
            log,
            active_id,
            state,
            conversation_writer,
            position,
            freshly_started,
            child_capability,
            migration_source,
            external_prompt: ExternalPrompt::default(),
            resume_view_stale: false,
            refused_tail: Vec::new(),
        }
    }

    /// The directory the session is written into.
    #[must_use]
    pub const fn log(&self) -> &WritableSessionDir {
        &self.log
    }

    /// The directory the session is written into, to be changed.
    pub const fn log_mut(&mut self) -> &mut WritableSessionDir {
        &mut self.log
    }

    /// The session this run is speaking as.
    #[must_use]
    pub const fn active_id(&self) -> &SessionId {
        &self.active_id
    }

    /// The session as it now stands.
    #[must_use]
    pub const fn state(&self) -> &DurableSessionState {
        &self.state
    }

    /// The session state this run may rewrite before committing.
    pub(crate) fn state_mut(&mut self) -> &mut DurableSessionState {
        &mut self.state
    }

    /// Whether this session was started under the sessions directory it names.
    #[must_use]
    pub fn stands_in(&self, sessions_dir: &Path) -> bool {
        self.child_capability.as_ref().is_some_and(|capability| {
            Path::new(capability.display_session_path()) == layout::session_dir(sessions_dir, &self.active_id)
        })
    }

    /// How far the log is committed.
    #[must_use]
    pub const fn position(&self) -> CommitPosition {
        self.position
    }

    /// What this session was carried over from, when it was carried over.
    #[must_use]
    pub const fn migration_source(&self) -> Option<&MigrationSource> {
        self.migration_source.as_ref()
    }

    /// Whether this run is the one that brought the session into being.
    #[must_use]
    pub const fn freshly_started(&self) -> bool {
        self.freshly_started
    }

    /// What this run knows about the prompt it is answering.
    #[must_use]
    pub const fn external_prompt(&self) -> &ExternalPrompt {
        &self.external_prompt
    }

    /// What this run knows about the prompt it is answering, to be said.
    pub const fn external_prompt_mut(&mut self) -> &mut ExternalPrompt {
        &mut self.external_prompt
    }

    /// The directory this session is written in.
    #[must_use]
    pub const fn store(&self) -> &PrivateStore {
        self.log.store()
    }

    /// Whether nothing has happened in this session since it was started.
    #[must_use]
    pub fn is_pristine_started(&self) -> bool {
        self.freshly_started
            && self.active_id == self.state.id
            && self.log.session_id() == &self.state.id
            && self.state.history.is_empty()
            && self.state.history.context_start() == 0
            && self.state.total_input_tokens == 0
            && self.state.total_output_tokens == 0
            && self.state.recovery_checkpoint.is_none()
            && self.migration_source.is_none()
    }

    /// Whether the view a resume is offered from no longer matches the log.
    #[must_use]
    pub const fn resume_view_stale(&self) -> bool {
        self.resume_view_stale
    }

    /// Marks that the next complete frame should replace the cached view.
    pub const fn mark_resume_view_stale(&mut self) {
        self.resume_view_stale = true;
    }

    /// Marks that the cached view now describes the current committed boundary.
    pub const fn mark_resume_view_current(&mut self) {
        self.resume_view_stale = false;
    }

    /// Caches the screen a person is looking at beside the session, keyed to
    /// the log's publication instance and committed length.
    ///
    /// # Errors
    ///
    /// Returns [`WriteViewError::Unanchored`] when this run can no longer say
    /// where the log stands, because a write failed or the lock was released,
    /// or the log has no publication instance; otherwise whatever storing the
    /// screen refuses.
    pub async fn write_resume_view(&self, capture: Capture, text: String) -> Result<(), WriteViewError> {
        if self.require_writable().is_err() {
            return Err(WriteViewError::Unanchored);
        }
        let boundary = crate::conversation_storage::resume_view_boundary(
            self.log.store(),
            Some(self.conversation_writer.committed_bytes()),
        )
        .await
        .ok()
        .flatten()
        .ok_or(WriteViewError::Unanchored)?;
        View {
            session_id: self.active_id.clone(),
            boundary,
            capture,
            text,
        }
        .write(self.log.store())
        .await
    }

    /// Gives this session the hold it writes what sits beside its log through.
    pub fn install_child_capability(&mut self, capability: SessionChildCapability) {
        self.child_capability = Some(capability);
    }

    /// The hold on what this session keeps beside its log.
    pub fn child_capability(&mut self) -> Result<&mut SessionChildCapability, ChildCapabilityUnavailableError> {
        self.child_capability.as_mut().ok_or(ChildCapabilityUnavailableError)
    }

    /// Refuses further writes when the session is parked or already failed.
    pub fn require_writable(&self) -> Result<(), LoadedWritableError> {
        if self.log.is_parked() {
            return Err(LoadedWritableError::WriterParked);
        }
        if let Some(failure) = self.conversation_writer.failure() {
            return Err(failure.as_error().into());
        }
        Ok(())
    }

    /// [`Self::require_writable`], plus the check a write makes that no other
    /// writer changed the log, without writing.
    pub async fn confirm_writer(&mut self) -> Result<(), LoadedWritableError> {
        self.require_writable()?;
        self.conversation_writer.confirm_unchanged().await?;
        Ok(())
    }

    /// Externalizes tool results in a turn before it is committed.
    pub async fn prepare_history_turn_for_commit(&mut self, turn: &mut HistoryTurn) -> Result<(), LoadedWritableError> {
        self.require_writable()?;
        externalize_conversation_turn_results(turn, self.child_capability.as_mut(), false).await?;
        Ok(())
    }

    /// Holds a turn the caller kept live after this session definitely refused to save it.
    ///
    /// Only a definite refusal may be retained: an uncertain write may already be in
    /// the log, and writing it again would save the turn twice. The caller must include
    /// retained turns in any whole-state replacement it commits, which retires the tail.
    pub(crate) fn retain_refused_history_turn(&mut self, payload: HistoryTurnCommitted, timestamp_ms: i64) {
        self.refused_tail.push(RefusedHistoryTurn { timestamp_ms, payload });
    }

    /// Whether turns this session refused are still owed to the log.
    #[must_use]
    pub fn has_refused_history_turns(&self) -> bool {
        !self.refused_tail.is_empty()
    }

    /// Writes the turns this session refused, in order, so a later commit keeps them ahead of it.
    ///
    /// # Errors
    ///
    /// Returns the refusal that stopped the tail; the entry it stopped on stays at
    /// the front, with any sidecar filing it finished, for a later attempt.
    pub(crate) async fn flush_refused_history_turns(&mut self, tracer: &Tracer) -> Result<(), LoadedWritableError> {
        self.require_writable()?;
        self.write_refused_tail(tracer).await
    }

    /// Writes each refused turn once, dropping it as soon as the log commits it.
    async fn write_refused_tail(&mut self, tracer: &Tracer) -> Result<(), LoadedWritableError> {
        while let Some(mut refused) = self.refused_tail.first().cloned() {
            if let Err(error) = self.prepare_history_turn_for_commit(&mut refused.payload.turn).await {
                self.refused_tail[0] = refused;
                return Err(error);
            }
            if let Err(error) = self
                .append_conversation_history_event(refused.payload.clone(), refused.timestamp_ms, tracer)
                .await
            {
                self.refused_tail[0] = refused;
                return Err(error);
            }
            self.refused_tail.remove(0);
        }
        Ok(())
    }

    /// Appends one session update and returns the new commit position when the log moved.
    pub async fn append_event(
        &mut self,
        event: SessionUpdate,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<CommitPosition, LoadedWritableError> {
        self.require_writable()?;
        self.write_refused_tail(tracer).await?;
        match event {
            SessionUpdate::ReplyUsageRecorded(reply) => {
                let mut next = self.state.reply_usage.clone();
                if !next
                    .record(reply.clone())
                    .map_err(|_| ConversationWriterError::InvalidConversationEvent("conflicting-reply-usage"))?
                {
                    return Ok(self.position);
                }
                crate::conversation_storage::ensure_conversation_format_requirement(
                    self.log.store(),
                    crate::format_requirement::FormatRequirement::ExtendedExecution,
                )
                .await?;
                self.conversation_writer
                    .append(timestamp_ms, ConversationEvent::ReplyUsage(reply.clone()))
                    .await?;
                self.state.reply_usage = next;
                self.state.total_input_tokens = self
                    .state
                    .total_input_tokens
                    .saturating_add(reply.usage.input_tokens.unwrap_or(0));
                self.state.total_output_tokens = self
                    .state
                    .total_output_tokens
                    .saturating_add(reply.usage.output_tokens.unwrap_or(0));
                self.state.updated_at = UnixMillis::new(timestamp_ms);
                self.position.through_seq =
                    NonZeroU64::new(self.conversation_writer.last_seq()).unwrap_or(NonZeroU64::MIN);
                self.position.through_event_log_bytes =
                    NonZeroU64::new(self.conversation_writer.committed_bytes()).unwrap_or(NonZeroU64::MIN);
                self.freshly_started = false;
                Ok(self.position)
            }
            SessionUpdate::TaskContractRecorded(record) => {
                let mut next = self.state.task_contract.clone();
                if !next
                    .record((*record).clone())
                    .map_err(|_| ConversationWriterError::InvalidConversationEvent("conflicting-task-contract"))?
                {
                    return Ok(self.position);
                }
                crate::conversation_storage::ensure_conversation_format_requirement(
                    self.log.store(),
                    crate::format_requirement::FormatRequirement::ExtendedExecution,
                )
                .await?;
                self.conversation_writer
                    .append(timestamp_ms, ConversationEvent::TaskContract(record))
                    .await?;
                self.state.task_contract = next;
                self.state.updated_at = UnixMillis::new(timestamp_ms);
                self.position.through_seq =
                    NonZeroU64::new(self.conversation_writer.last_seq()).unwrap_or(NonZeroU64::MIN);
                self.position.through_event_log_bytes =
                    NonZeroU64::new(self.conversation_writer.committed_bytes()).unwrap_or(NonZeroU64::MIN);
                self.freshly_started = false;
                Ok(self.position)
            }
            SessionUpdate::TranscriptAdopted(record) => {
                let mut next = self.state.adopted_transcript.clone();
                if !next.record((*record).clone()) {
                    return Ok(self.position);
                }
                crate::conversation_storage::ensure_conversation_format_requirement(
                    self.log.store(),
                    crate::format_requirement::FormatRequirement::ExtendedExecution,
                )
                .await?;
                self.conversation_writer
                    .append(timestamp_ms, ConversationEvent::TranscriptAdopted(record))
                    .await?;
                self.state.adopted_transcript = next;
                self.state.updated_at = UnixMillis::new(timestamp_ms);
                self.position.through_seq =
                    NonZeroU64::new(self.conversation_writer.last_seq()).unwrap_or(NonZeroU64::MIN);
                self.position.through_event_log_bytes =
                    NonZeroU64::new(self.conversation_writer.committed_bytes()).unwrap_or(NonZeroU64::MIN);
                self.freshly_started = false;
                Ok(self.position)
            }
            SessionUpdate::HistoryTurnCommitted(payload) => {
                self.append_conversation_history_event(payload, timestamp_ms, tracer)
                    .await
            }
            SessionUpdate::PreferencesChanged(patch) => {
                self.append_conversation_metadata_event(SessionUpdate::PreferencesChanged(patch), timestamp_ms)
                    .await
            }
            SessionUpdate::WorkspaceRebound(rebound) => {
                self.append_conversation_metadata_event(SessionUpdate::WorkspaceRebound(rebound), timestamp_ms)
                    .await
            }
            SessionUpdate::RecoveryCheckpointSet(payload) => {
                self.append_conversation_recovery_event(SessionUpdate::RecoveryCheckpointSet(payload), timestamp_ms)
                    .await
            }
            SessionUpdate::RecoveryCheckpointCleared => {
                self.append_conversation_recovery_event(SessionUpdate::RecoveryCheckpointCleared, timestamp_ms)
                    .await
            }
        }
    }

    /// Commits a context compaction checkpoint to the log.
    pub async fn commit_context_compaction(
        &mut self,
        summary: CompactedSummaryHistoryTurn,
        active_prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<CommitPosition, LoadedWritableError> {
        self.require_writable()?;
        if summary.summary.trim().is_empty() {
            return Err(ConversationWriterError::InvalidConversationEvent("compaction-summary").into());
        }
        self.write_refused_tail(tracer).await?;
        if let Some(prefix) = active_prefix {
            if !prefix.assistant.is_empty() {
                return Err(ConversationWriterError::InvalidConversationEvent("compaction-active-prefix").into());
            }
            let mut turn = HistoryTurn::Assistant(Box::new(prefix));
            self.prepare_history_turn_for_commit(&mut turn).await?;
            let spilled_prefix = match &turn {
                HistoryTurn::Assistant(assistant) => (**assistant).clone(),
                HistoryTurn::Interrupted(_) | HistoryTurn::CompactedSummary(_) => {
                    unreachable!("commit_context_compaction only ever builds an assistant turn")
                }
            };
            let language = self.state.conversation_language.clone();
            self.publish_turn_metadata(&turn, false, &language, timestamp_ms, tracer)
                .await?;
            self.conversation_writer
                .append_context_compaction(timestamp_ms, summary, Some(spilled_prefix), retained_from)
                .await?;
        } else {
            self.conversation_writer
                .append_context_compaction(timestamp_ms, summary, None, retained_from)
                .await?;
        }
        if let Some(failure) = self.conversation_writer.failure() {
            return Err(failure.as_error().into());
        }
        self.state.adopted_transcript = Default::default();
        Ok(self.finish_conversation_commit(timestamp_ms))
    }

    /// Renames the conversation in metadata.
    pub async fn rename_conversation(&mut self, title: &str) -> Result<bool, LoadedWritableError> {
        self.write_conversation_title(title, crate::session_metadata::TitleOrigin::User)
            .await
    }

    pub(crate) async fn rename_generated_conversation(&mut self, title: &str) -> Result<bool, LoadedWritableError> {
        self.write_conversation_title(title, crate::session_metadata::TitleOrigin::Generated)
            .await
    }

    async fn write_conversation_title(
        &mut self,
        title: &str,
        origin: crate::session_metadata::TitleOrigin,
    ) -> Result<bool, LoadedWritableError> {
        self.require_writable()?;
        let bytes = read_metadata_bytes(self.log.store()).await?;
        let existing = crate::session_metadata::decode_session_metadata(&bytes)?;
        let mut metadata = metadata_from_state(&self.state, Some(title.to_owned()));
        metadata.schema_version = metadata.schema_version.max(existing.schema_version);
        metadata.read_projection = existing.read_projection;
        metadata.tool_memory = metadata.tool_memory.or(existing.tool_memory);
        metadata.title_origin = Some(origin);
        replace_session_metadata(self.log.store(), &metadata).await?;
        Ok(true)
    }

    /// Reads the conversation title from metadata, when one is set.
    pub async fn conversation_title(&self) -> Result<Option<String>, LoadedWritableError> {
        let bytes = read_metadata_bytes(self.log.store()).await?;
        let metadata = crate::session_metadata::decode_session_metadata(&bytes)?;
        Ok(metadata.title)
    }

    pub(crate) async fn conversation_title_metadata(
        &self,
    ) -> Result<(Option<String>, Option<crate::session_metadata::TitleOrigin>), LoadedWritableError> {
        let bytes = read_metadata_bytes(self.log.store()).await?;
        let metadata = crate::session_metadata::decode_session_metadata(&bytes)?;
        Ok((metadata.title, metadata.title_origin))
    }

    /// Replaces the permission state sidecar.
    pub async fn replace_permission_state(
        &mut self,
        permission_state: trogonai_harness_permissions::session_state::SessionPermissions,
        timestamp_ms: i64,
    ) -> Result<(), LoadedWritableError> {
        self.require_writable()?;
        let bytes = crate::durable_state_codec::encode_permission_state(&permission_state)?;
        let bytes = crate::conversation_storage::tag_component_control(self.log.store(), &bytes).await?;
        self.log
            .store()
            .replace(
                &managed_leaf(crate::session_metadata::PERMISSION_STATE_FILE)
                    .map_err(|_| LoadedWritableError::Metadata(SessionMetadataError::Invalid))?,
                bytes.as_bytes(),
            )
            .await?;
        self.state.permission_state = permission_state;
        self.state.updated_at = UnixMillis::new(timestamp_ms);
        self.freshly_started = false;
        Ok(())
    }

    async fn append_conversation_history_event(
        &mut self,
        payload: HistoryTurnCommitted,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<CommitPosition, LoadedWritableError> {
        let compatibility_totals = (self.state.reply_usage.is_empty()
            && (payload.total_input_tokens != 0
                || payload.total_output_tokens != 0
                || self.state.total_input_tokens != 0
                || self.state.total_output_tokens != 0))
            .then_some(crate::conversation_event::CompatibilityUsageTotals {
                input_tokens: payload.total_input_tokens,
                output_tokens: payload.total_output_tokens,
            });
        self.publish_turn_metadata(
            &payload.turn,
            compatibility_totals.is_some(),
            &payload.conversation_language,
            timestamp_ms,
            tracer,
        )
        .await?;
        self.conversation_writer
            .append_history_turn_with_usage_totals(timestamp_ms, &payload.turn, compatibility_totals)
            .await?;
        if let Some(failure) = self.conversation_writer.failure() {
            return Err(failure.as_error().into());
        }
        if matches!(payload.turn, HistoryTurn::CompactedSummary(_)) {
            self.state.adopted_transcript = Default::default();
        }
        if let Some(work_id) = payload.work_id {
            self.state.last_subagent_work_id = Some(work_id);
        }
        self.state.conversation_language = payload.conversation_language;
        if self.state.reply_usage.is_empty() {
            self.state.total_input_tokens = payload.total_input_tokens;
            self.state.total_output_tokens = payload.total_output_tokens;
        }
        Ok(self.finish_conversation_commit(timestamp_ms))
    }

    /// The one manifest replace a history turn or a compaction's spilled prefix
    /// makes, ahead of its events.
    ///
    /// The reader requirement must be durable before the events that need it.
    /// The first title and a changed language ride on the same replace, so a
    /// crash before the events land leaves them describing the turn being
    /// committed. A title alone never fails the commit. The display sidecar is
    /// written when this call titled the session.
    async fn publish_turn_metadata(
        &mut self,
        turn: &HistoryTurn,
        compatibility_totals: bool,
        language: &ConversationLanguage,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<(), LoadedWritableError> {
        let store = self.log.store();
        let existing = crate::conversation_storage::read_conversation_metadata(store)
            .await?
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        let derived = self.first_title(turn, existing.title.as_deref(), existing.title_origin);
        let mut metadata = existing.clone();
        if self.state.conversation_language.as_str() != language.as_str() {
            metadata.conversation_language = language.clone();
            metadata.updated_at_ms = timestamp_ms;
        }
        let requirement = crate::format_requirement::FormatRequirement::turn(turn);
        if requirement != crate::format_requirement::FormatRequirement::Base {
            metadata.require_schema(requirement.metadata_schema());
        }
        if compatibility_totals {
            metadata.require_schema(crate::session_metadata::COMPATIBILITY_TOTALS_METADATA_SCHEMA_VERSION);
        }
        let needed_by_events = metadata != existing;
        if let Some(derived) = &derived {
            metadata.title = Some(derived.title().to_owned());
            metadata.title_origin = Some(TitleOrigin::Derived);
        }
        if metadata != existing
            && let Err(error) = replace_session_metadata(self.log.store(), &metadata).await
        {
            if needed_by_events {
                return Err(error.into());
            }
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "derived session title not persisted session={} err={error}",
                self.active_id.as_str()
            );
            return Ok(());
        }
        if let Some(derived) = &derived {
            self.write_title_sidecar(derived, tracer).await;
        }
        Ok(())
    }

    /// The display metadata `turn` gives a session that has no title yet.
    fn first_title(
        &self,
        turn: &HistoryTurn,
        title: Option<&str>,
        origin: Option<TitleOrigin>,
    ) -> Option<DisplayMetadata> {
        if origin.is_some() || title.is_some_and(|title| !title.trim().is_empty()) {
            return None;
        }
        let mut derived = DisplayMetadata::derive_from_history(std::slice::from_ref(turn));
        if !derived.has_usable_title() {
            return None;
        }
        if let DisplayMetadata::Present {
            origin_workspace_root, ..
        } = &mut derived
        {
            *origin_workspace_root = Some(self.state.origin_workspace_root.as_str().to_owned());
        }
        Some(derived)
    }

    async fn write_title_sidecar(&self, derived: &DisplayMetadata, tracer: &Tracer) {
        if let Err(error) = derived.write_sidecar(self.log.store()).await {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "derived session title sidecar not persisted session={} err={error}",
                self.active_id.as_str()
            );
        }
    }

    /// Moves the in-memory position past events already committed.
    ///
    /// A recovery checkpoint on disk stays where it is. It is bound to a
    /// sequence the log has now passed, so no reader selects it, and clearing it
    /// would cost another sync. Replacing the whole log publishes a newer
    /// canonical checkpoint, which retires it. Anything else that lowers the
    /// sequence below a commit must clear or rebind it.
    fn finish_conversation_commit(&mut self, timestamp_ms: i64) -> CommitPosition {
        self.state.recovery_checkpoint = None;
        self.state.updated_at = UnixMillis::new(timestamp_ms);
        self.position = CommitPosition {
            log_generation: self.position.log_generation,
            through_seq: NonZeroU64::new(self.conversation_writer.last_seq()).unwrap_or(NonZeroU64::MIN),
            through_event_id: self.position.through_event_id,
            through_event_log_bytes: NonZeroU64::new(self.conversation_writer.committed_bytes())
                .unwrap_or(NonZeroU64::MIN),
        };
        self.freshly_started = false;
        self.position
    }

    async fn append_conversation_metadata_event(
        &mut self,
        event: SessionUpdate,
        timestamp_ms: i64,
    ) -> Result<CommitPosition, LoadedWritableError> {
        match event {
            SessionUpdate::PreferencesChanged(patch) => {
                let mut preferences = self.state.preferences.clone();
                if let Some(model) = patch.model {
                    preferences.model = model;
                }
                if let Some(effort) = patch.effort {
                    preferences.effort = effort;
                }
                if let Some(fast_mode) = patch.fast_mode {
                    preferences.fast_mode = fast_mode;
                }
                if let Some(service_tier) = patch.service_tier {
                    preferences.service_tier = service_tier;
                }
                if let Some(provider) = patch.provider {
                    preferences.provider = Some(provider);
                }
                let mut proposed = self.state.clone();
                proposed.preferences = preferences.clone();
                proposed.updated_at = UnixMillis::new(timestamp_ms);
                proposed
                    .validate()
                    .map_err(|_| LoadedWritableError::Metadata(SessionMetadataError::Invalid))?;
                write_conversation_metadata(self.log.store(), &proposed).await?;
                self.state.preferences = preferences;
            }
            SessionUpdate::WorkspaceRebound(rebound) => {
                if rebound.previous_workspace_root != self.state.workspace_root
                    || rebound.workspace_root == self.state.workspace_root
                {
                    return Err(LoadedWritableError::ImmutableSessionIdentity);
                }
                let mut proposed = self.state.clone();
                proposed.workspace_root = rebound.workspace_root.clone();
                proposed.updated_at = UnixMillis::new(timestamp_ms);
                proposed
                    .validate()
                    .map_err(|_| LoadedWritableError::Metadata(SessionMetadataError::Invalid))?;
                write_conversation_metadata(self.log.store(), &proposed).await?;
                self.state.workspace_root = rebound.workspace_root;
            }
            _ => {
                return Err(ConversationWriterError::InvalidConversationEvent("metadata-event-kind").into());
            }
        }
        self.state.updated_at = UnixMillis::new(timestamp_ms);
        self.freshly_started = false;
        Ok(self.position)
    }

    async fn append_conversation_recovery_event(
        &mut self,
        event: SessionUpdate,
        timestamp_ms: i64,
    ) -> Result<CommitPosition, LoadedWritableError> {
        match event {
            SessionUpdate::RecoveryCheckpointSet(payload) => {
                write_conversation_recovery_state(
                    self.log.store(),
                    Some(&payload.checkpoint),
                    self.conversation_writer.last_seq(),
                )
                .await?;
                self.state.recovery_checkpoint = Some(payload.checkpoint);
            }
            SessionUpdate::RecoveryCheckpointCleared => {
                write_conversation_recovery_state(self.log.store(), None, self.conversation_writer.last_seq()).await?;
                self.state.recovery_checkpoint = None;
            }
            _ => {
                return Err(ConversationWriterError::InvalidConversationEvent("recovery-event-kind").into());
            }
        }
        self.state.updated_at = UnixMillis::new(timestamp_ms);
        Ok(self.position)
    }

    /// Writes the whole session down again through conversation sidecars.
    ///
    /// Once replacement starts, any error or cancellation requires dropping
    /// this session and reopening it. A failed replacement may be published.
    pub async fn commit_durable_state_replacement(
        &mut self,
        state: DurableSessionState,
        timestamp_ms: i64,
    ) -> Result<(), LoadedWritableError> {
        self.commit_durable_state_replacement_inner(state, None, None, timestamp_ms)
            .await
    }

    pub(crate) async fn commit_durable_state_replacement_inner(
        &mut self,
        state: DurableSessionState,
        physical: Option<&crate::durable_state::DurableHistory>,
        revision_source: Option<&DurableSessionState>,
        timestamp_ms: i64,
    ) -> Result<(), LoadedWritableError> {
        self.require_writable()?;
        if physical.is_none()
            && crate::conversation_storage::read_conversation_metadata(self.log.store())
                .await?
                .is_some_and(|metadata| metadata.needs_logical_reader())
        {
            return Err(LoadedWritableError::Metadata(SessionMetadataError::UnsupportedSchema));
        }
        if !state.reply_usage.retains(&self.state.reply_usage)
            || !state.task_contract.retains(&self.state.task_contract)
        {
            return Err(LoadedWritableError::Metadata(SessionMetadataError::Invalid));
        }
        if !self.state.adopted_transcript.is_empty() {
            // The history loaded at open can predate subsequent appends. The embed
            // writer already read the authoritative archive under this lock for CAS.
            let loaded;
            let prior = if let Some(current) = revision_source {
                current
            } else {
                loaded = crate::conversation_storage::load_conversation_archive_state_if_present(
                    self.log.store(),
                    &self.active_id,
                )
                .await?
                .ok_or(LoadedWritableError::Metadata(SessionMetadataError::Invalid))?;
                &loaded
            };
            if prior.adopted_transcript != self.state.adopted_transcript
                || !crate::context_history::valid_adoption_replacement(prior, &state)
            {
                return Err(LoadedWritableError::Metadata(SessionMetadataError::Invalid));
            }
        }
        state
            .validate()
            .map_err(|_| LoadedWritableError::Metadata(SessionMetadataError::Invalid))?;
        crate::conversation_event::CompatibilityUsageTotals::from_state(&state)
            .map_err(|_| LoadedWritableError::Metadata(SessionMetadataError::Invalid))?;
        // Rename can detach this handle before a later await fails or is cancelled.
        self.conversation_writer.set_commit_failed();
        let conversation_writer = match physical {
            Some(physical) => {
                crate::conversation_storage::rewrite_projected_conversation_archive(self.log.store(), &state, physical)
                    .await?
            }
            None => crate::conversation_storage::rewrite_conversation_archive(self.log.store(), &state).await?,
        };
        write_conversation_metadata(self.log.store(), &state).await?;
        write_conversation_control_state(self.log.store(), &state, conversation_writer.last_seq()).await?;
        self.conversation_writer = conversation_writer;
        self.state = state;
        self.state.updated_at = UnixMillis::new(timestamp_ms);
        self.freshly_started = false;
        self.resume_view_stale = true;
        // The replacement state carries the refused turns, so the log no longer owes them.
        self.refused_tail.clear();
        Ok(())
    }
}

async fn read_metadata_bytes(store: &PrivateStore) -> Result<String, LoadedWritableError> {
    let bytes = crate::authority::read_optional_session_file(
        store.handle().as_ref(),
        MANIFEST_FILE,
        crate::session_metadata::MAX_SESSION_METADATA_BYTES,
    )
    .await
    .map_err(|_| LoadedWritableError::Metadata(SessionMetadataError::Invalid))?
    .ok_or(LoadedWritableError::Metadata(SessionMetadataError::Invalid))?;
    String::from_utf8(bytes).map_err(|_| LoadedWritableError::Metadata(SessionMetadataError::Invalid))
}

/// Opens a conversation session that is already on disk.
pub async fn open_conversation_writable_session(
    writable: WritableSessionDir,
    timestamp_ms: i64,
    entropy: &dyn Entropy,
    tracer: &Tracer,
) -> Result<LoadedWritableSession, ConversationStorageError> {
    open_conversation_writable_session_settling(writable, timestamp_ms, entropy, tracer)
        .await
        .map(|(session, _)| session)
}

/// Opens a conversation session that is already on disk, and says whether
/// the open settled anything: an import that stopped part way, a torn tail it
/// cut back, a turn it closed, or a compaction source it restored.
pub(crate) async fn open_conversation_writable_session_settling(
    writable: WritableSessionDir,
    timestamp_ms: i64,
    entropy: &dyn Entropy,
    tracer: &Tracer,
) -> Result<(LoadedWritableSession, bool), ConversationStorageError> {
    let mut settled = crate::conversation_storage::recover_interrupted_legacy_import_with_source_length(
        &writable,
        SourceLength::OpenedOnItsOwn,
    )
    .await?;
    let store = writable.store().clone();
    let metadata = crate::conversation_storage::read_conversation_metadata(&store)
        .await?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    if &metadata.id != writable.session_id() {
        return Err(ConversationStorageError::InvalidMetadata);
    }
    let event_file = open_managed_file(store.handle().as_ref(), EVENTS_FILE, OpenMode::Writable).await?;
    let mut replay_scan = ConversationReplayScan::default();
    let mut conversation_writer =
        ConversationWriter::open_with_replay_scan(event_file, Some(&mut replay_scan), &store).await?;
    settled |= conversation_writer.cut_back_tail();
    if conversation_writer.turn_open() {
        let recovery =
            crate::conversation_storage::load_conversation_recovery_checkpoint(&store, conversation_writer.last_seq())
                .await?;
        if OpenTurnFate::of(recovery.as_ref()) == OpenTurnFate::Close {
            let offset = conversation_writer.committed_bytes();
            let interrupted = ConversationEvent::Interrupted(crate::conversation_event::ConversationInterruption {
                reason: trogonai_harness_types::history::InterruptedTerminalReason::Failed,
                partial_text: None,
                command_replay_ref: None,
                command_replay_bytes: None,
                command_artifact_ref: None,
                files: Vec::new(),
                turn_summary: None,
                cancellation_origin: trogonai_harness_types::CancellationOrigin::Turn,
                definition: None,
            });
            let seq = conversation_writer.append(timestamp_ms, interrupted.clone()).await?;
            replay_scan
                .observe(offset, seq, &interrupted)
                .map_err(|_| ConversationStorageError::InvalidMetadata)?;
            settled = true;
        }
    }
    let event_bytes = conversation_writer
        .read_committed()
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let event_text = String::from_utf8(event_bytes).map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let replay_window = replay_scan
        .finish(&event_text, conversation_writer.committed_bytes())
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let mut state = load_conversation_state_at_boundary(&store, writable.session_id(), None, Some(replay_window))
        .await?
        .ok_or(ConversationStorageError::InvalidMetadata)?;
    if let Some(checkpoint) = state
        .recovery_checkpoint
        .as_ref()
        .filter(|checkpoint| checkpoint.cause == ModelRecoveryCause::CompactionPrepared)
    {
        let mut turn = checkpoint.interrupted_turn();
        let mut capability = SessionChildCapability::init(
            store.handle().clone(),
            ".".to_owned(),
            crate::child_store::Mode::Writable,
        )
        .await
        .map_err(ExternalizationError::from)?;
        externalize_conversation_turn_results(&mut turn, Some(&mut capability), false).await?;
        crate::conversation_storage::ensure_conversation_format_requirement(
            &store,
            crate::format_requirement::FormatRequirement::turn(&turn),
        )
        .await?;
        conversation_writer
            .append_history_turn(timestamp_ms, &turn)
            .await
            .map_err(|_| ConversationStorageError::InvalidMetadata)?;
        if let Err(error) = write_conversation_recovery_state(&store, None, conversation_writer.last_seq()).await {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "compaction source committed but recovery cleanup failed err={error:?}"
            );
        }
        state = load_conversation_state_at_boundary(&store, writable.session_id(), None, None)
            .await?
            .ok_or(ConversationStorageError::InvalidMetadata)?;
        state.updated_at = UnixMillis::new(timestamp_ms);
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "event=compaction_source_restored session={} through_seq={}",
            writable.session_id().as_str(),
            conversation_writer.last_seq()
        );
        settled = true;
    }
    let position = CommitPosition {
        log_generation: EventIdentifier::generate(entropy),
        through_seq: NonZeroU64::new(conversation_writer.last_seq()).unwrap_or(NonZeroU64::MIN),
        through_event_id: EventIdentifier::generate(entropy),
        through_event_log_bytes: NonZeroU64::new(conversation_writer.committed_bytes()).unwrap_or(NonZeroU64::MIN),
    };
    let session = LoadedWritableSession::opened(writable, state, conversation_writer, position, false, None, None);
    Ok((session, settled))
}

use crate::event_log::EventIdentifier;

/// Creates a new conversation-format session in an already-open directory.
pub async fn create_conversation_session(
    writable: WritableSessionDir,
    initial_state: DurableSessionState,
    entropy: &dyn Entropy,
) -> Result<LoadedWritableSession, ConversationStorageError> {
    create_conversation_session_inner(writable, initial_state, entropy, false).await
}

pub(crate) async fn create_projected_conversation_session(
    writable: WritableSessionDir,
    initial_state: DurableSessionState,
    entropy: &dyn Entropy,
) -> Result<LoadedWritableSession, ConversationStorageError> {
    create_conversation_session_inner(writable, initial_state, entropy, true).await
}

async fn create_conversation_session_inner(
    writable: WritableSessionDir,
    initial_state: DurableSessionState,
    entropy: &dyn Entropy,
    projected: bool,
) -> Result<LoadedWritableSession, ConversationStorageError> {
    let initial_totals = crate::conversation_event::CompatibilityUsageTotals::from_state(&initial_state)
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let display = DisplayMetadata::derive_from_history(initial_state.history.turns());
    let title = match display {
        DisplayMetadata::Present { title, .. } => Some(title),
        DisplayMetadata::Missing => None,
    };
    let mut metadata = metadata_from_state(&initial_state, title);
    metadata.schema_version = metadata
        .schema_version
        .max(crate::session_metadata::CANONICAL_CHECKPOINT_METADATA_SCHEMA_VERSION);
    if projected {
        if crate::logical_read::requires_current_projection(&initial_state) {
            metadata.require_image_projection();
        } else if crate::logical_read::requires_text_projection(&initial_state)
            .map_err(|_| ConversationStorageError::InvalidMetadata)?
        {
            metadata.require_text_projection();
        } else {
            metadata.require_read_projection();
        }
    }
    let store = writable.store().clone();
    crate::conversation_import::audit_old_sentinel(&store).await?;
    crate::conversation_import::require_settled(&store).await?;
    let mut physical = initial_state.history.clone();
    let mut image_bindings = crate::logical_read::ImageBindings::new();
    if projected {
        let mut capability = SessionChildCapability::init(
            store.handle().clone(),
            ".".to_owned(),
            crate::child_store::Mode::Writable,
        )
        .await
        .map_err(ExternalizationError::from)?;
        for turn in physical.turns_mut() {
            externalize_conversation_turn_results(turn, Some(&mut capability), false).await?;
        }
        crate::logical_read::verify_stored(&store, &physical).await?;
        image_bindings = crate::logical_read::image_bindings(&store, &initial_state.history).await?;
        if let Some(checkpoint) = &initial_state.recovery_checkpoint
            && crate::logical_read::requires_current_projection(&initial_state)
        {
            crate::logical_read::verify_checkpoint(&store, checkpoint).await?;
        }
    }
    crate::native_embed::stage_component_snapshots(&store, &initial_state)
        .await
        .map_err(|_| ConversationStorageError::InvalidMetadata)?;
    let mut conversation_writer = create_conversation_storage(&store, &metadata).await?;
    for reply in initial_state.reply_usage.receipts() {
        conversation_writer
            .append(
                initial_state.updated_at.as_millis(),
                ConversationEvent::ReplyUsage(reply.clone()),
            )
            .await?;
    }
    if let Some(record) = initial_state.task_contract.current() {
        conversation_writer
            .append(
                initial_state.updated_at.as_millis(),
                ConversationEvent::TaskContract(Box::new(record.clone())),
            )
            .await?;
    }
    for (index, turn) in initial_state.history.turns().iter().enumerate() {
        if projected && !matches!(turn, HistoryTurn::CompactedSummary(_)) {
            conversation_writer
                .append_projected_history_turn(
                    initial_state.updated_at.as_millis(),
                    turn,
                    &physical.turns()[index],
                    &image_bindings,
                )
                .await?;
        } else {
            conversation_writer
                .append_history_turn(initial_state.updated_at.as_millis(), turn)
                .await?;
        }
    }
    // Restoring history can emit checkpoints that supersede earlier adoptions.
    if let Some(record) = initial_state.adopted_transcript.current() {
        conversation_writer
            .append(
                initial_state.updated_at.as_millis(),
                ConversationEvent::TranscriptAdopted(Box::new(record.clone())),
            )
            .await?;
    }
    let reported = initial_state.reply_usage.total();
    if initial_totals.input_tokens != reported.input_tokens.unwrap_or(0)
        || initial_totals.output_tokens != reported.output_tokens.unwrap_or(0)
    {
        conversation_writer
            .append_with_usage_totals(
                initial_state.updated_at.as_millis(),
                ConversationEvent::ComponentPublication,
                Some(initial_totals),
            )
            .await?;
    }
    let checkpoint = crate::conversation_storage::canonical_checkpoint_bytes(&store, &initial_state).await?;
    let instance = crate::conversation_storage::reserve_publication_instance(&store).await?;
    conversation_writer
        .append_canonical_checkpoint(&initial_state, instance, checkpoint.as_deref())
        .await?;
    write_conversation_control_state(&store, &initial_state, conversation_writer.last_seq()).await?;
    let position = CommitPosition {
        log_generation: EventIdentifier::generate(entropy),
        through_seq: NonZeroU64::new(conversation_writer.last_seq()).unwrap_or(NonZeroU64::MIN),
        through_event_id: EventIdentifier::generate(entropy),
        through_event_log_bytes: NonZeroU64::new(conversation_writer.committed_bytes()).unwrap_or(NonZeroU64::MIN),
    };
    Ok(LoadedWritableSession::opened(
        writable,
        initial_state,
        conversation_writer,
        position,
        true,
        None,
        None,
    ))
}
