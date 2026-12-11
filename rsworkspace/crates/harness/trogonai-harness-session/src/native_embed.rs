//! Whole-state session storage for native component embedders.

use crate::constants::NATIVE_EMBED_LOCK_DEADLINE as LOCK_DEADLINE;
use std::sync::Arc;

use trogonai_harness_host::private_state::{LeafName, LockError, PrivateStore};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, FileKind, Timer};
use trogonai_harness_types::{ContentHash, SessionId, UnixMillis};

use crate::conversation_storage::{has_conversation_metadata, load_conversation_archive_state_if_present};
use crate::durable_state::{DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState};
use crate::durable_state_codec::{decode_state, encode_state};
use crate::latest_publish::HeldCommitWait;
use crate::layout::WorkspaceRoot;
use crate::log::{Options, SessionOpenError, session_lock_name};
use crate::resume::{NoImageRepair, WritableResumeError};
use crate::store::{ReadError, SessionStore};
use crate::store_types::{MAX_SESSION_BYTES, ResumeOptions};
use crate::writable::{SessionHost, SessionStartError};

/// The exact binding required when retaining a completed raw session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedRawAdmission {
    workspace: WorkspaceRoot,
    preferences: DurableSessionPreferences,
}

impl CompletedRawAdmission {
    /// Requires the stored workspace and preferences without rebinding them.
    #[must_use]
    pub const fn new(workspace: WorkspaceRoot, preferences: DurableSessionPreferences) -> Self {
        Self { workspace, preferences }
    }
}

/// Why an otherwise readable session cannot enter the completed-only path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompletedRawRefusalError {
    /// The physical journal still contains an unfinished turn.
    #[error("the session has active work")]
    ActiveWork,
    /// The selected durable state requires recovery.
    #[error("the session requires recovery")]
    RecoveryRequired,
    /// Opening the session would require normalization or migration.
    #[error("the session requires normalization")]
    NormalizationRequired,
    /// The workspace or preferences differ from the requested binding.
    #[error("the session binding differs")]
    BindingMismatch,
}

/// The former name of [`CompletedRawRefusalError`].
pub type CompletedRawRefusal = CompletedRawRefusalError;

/// Completed-only policy refusals remain separate from native storage errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompletedRawWriterError {
    /// The native store could not admit or read the requested revision.
    #[error(transparent)]
    Store(#[from] NativeEmbedSessionStoreError),
    /// The session cannot be retained without normalizing existing work.
    #[error(transparent)]
    Refused(#[from] CompletedRawRefusalError),
}

fn completed_storage_error(error: crate::conversation_storage::ConversationStorageError) -> CompletedRawWriterError {
    match error {
        crate::conversation_storage::ConversationStorageError::MigrationIncomplete => {
            CompletedRawRefusalError::NormalizationRequired.into()
        }
        error => map_read_error(error.into()).into(),
    }
}

fn require_completed_binding(
    state: &DurableSessionState,
    admission: &CompletedRawAdmission,
) -> Result<(), CompletedRawRefusalError> {
    if state.workspace_root != admission.workspace || state.preferences != admission.preferences {
        return Err(CompletedRawRefusalError::BindingMismatch);
    }
    if state.recovery_checkpoint.is_some() {
        return Err(CompletedRawRefusalError::RecoveryRequired);
    }
    if state.permission_state.schema_version()
        != trogonai_harness_permissions::session_state::SessionPermissions::new().schema_version()
    {
        return Err(CompletedRawRefusalError::NormalizationRequired);
    }
    Ok(())
}

/// A runtime-lifetime owner of one canonical raw session writer.
pub struct NativeRawWriter {
    loaded: crate::loaded_writable::LoadedWritableSession,
    lease: crate::log::SessionWriterLease,
    stopped: bool,
}

impl NativeRawWriter {
    fn new(loaded: crate::loaded_writable::LoadedWritableSession) -> Result<Self, NativeEmbedSessionStoreError> {
        let lease = loaded
            .log()
            .writer_lease()
            .ok_or(NativeEmbedSessionStoreError::Unavailable)?;
        let writer = Self {
            loaded,
            lease,
            stopped: false,
        };
        writer.require_active()?;
        Ok(writer)
    }

    fn require_active(&self) -> Result<(), NativeEmbedSessionStoreError> {
        if self.stopped
            || self.loaded.require_writable().is_err()
            || self
                .loaded
                .log()
                .writer_lease()
                .is_none_or(|current| !self.lease.same_generation(&current))
            || self.lease.with_writer(|| ()).is_none()
        {
            return Err(NativeEmbedSessionStoreError::Unavailable);
        }
        Ok(())
    }

    /// Reads the raw durable representation under the retained native owner.
    pub async fn load(&self) -> Result<NativeEmbedStoredSession, NativeEmbedSessionStoreError> {
        self.require_active()?;
        let state = load_raw_conversation_state(self.loaded.log().store(), self.loaded.active_id())
            .await
            .map_err(map_read_error)?;
        encode_raw_loaded(&state)
    }

    /// Commits an exact raw revision; failure or cancellation stops activity
    /// while retaining native exclusion until this writer is dropped.
    pub async fn commit(
        &mut self,
        encoded: &[u8],
        expected: &ContentHash,
    ) -> Result<ContentHash, NativeEmbedSessionStoreError> {
        self.require_active()?;
        self.stopped = true;
        let state = decode_replacement(encoded, false)?;
        let revision = commit_loaded(&mut self.loaded, state, Some(expected), false).await?;
        self.stopped = false;
        Ok(revision)
    }

    /// Confirms activity and the canonical append boundary without writing.
    pub async fn confirm_active(&mut self) -> Result<(), NativeEmbedSessionStoreError> {
        self.require_active()?;
        self.stopped = true;
        self.loaded
            .confirm_writer()
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        self.stopped = false;
        Ok(())
    }
}

/// Component writes under one retained native writer lock.
pub struct NativeEmbedWriter {
    loaded: crate::loaded_writable::LoadedWritableSession,
    stopped: bool,
}
impl NativeEmbedWriter {
    /// Identity held by this writer.
    pub fn id(&self) -> &SessionId {
        self.loaded.active_id()
    }

    /// Read the component envelope without reacquiring the writer lock.
    pub async fn load(&self) -> Result<NativeEmbedStoredSession, NativeEmbedSessionStoreError> {
        let state = self.loaded.state();
        component_record(self.loaded.log().store(), state, encode_loaded(state)?).await
    }
    /// Commit through the canonical journal; any error stops this resource.
    pub async fn commit(
        &mut self,
        encoded: &[u8],
        expected: &ContentHash,
    ) -> Result<ContentHash, NativeEmbedSessionStoreError> {
        if self.stopped {
            return Err(NativeEmbedSessionStoreError::Unavailable);
        }
        let result = match decode_replacement(encoded, true) {
            Ok(state) => commit_loaded(&mut self.loaded, state, Some(expected), true).await,
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.stopped = true;
        }
        result
    }
}

fn decode_replacement(encoded: &[u8], component: bool) -> Result<DurableSessionState, NativeEmbedSessionStoreError> {
    if encoded.len() > MAX_SESSION_BYTES {
        return Err(NativeEmbedSessionStoreError::TooLarge);
    }
    let original = std::str::from_utf8(encoded).map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
    let (text, images) = if component {
        parse_component(original)?
    } else {
        (original.to_owned(), Default::default())
    };
    let mut state = decode_state(
        &text,
        DecodeLimits {
            max_value_bytes: MAX_SESSION_BYTES,
            ..DecodeLimits::default()
        },
    )
    .map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
    state.component_images = images;
    if component {
        for image in state.image_attachments() {
            if let Some(path) = &image.snapshot_path
                && !crate::SnapshotLeaf::of(image).is_ok_and(|leaf| leaf.is_written_as(path))
            {
                return Err(NativeEmbedSessionStoreError::Malformed);
            }
        }
    }
    validate_component(&state)?;
    if !component {
        encode_raw_loaded(&state)?;
        crate::logical_read::validate_state(&state).map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
    }
    Ok(state)
}

async fn commit_loaded(
    session: &mut crate::loaded_writable::LoadedWritableSession,
    mut state: DurableSessionState,
    expected_revision: Option<&ContentHash>,
    component: bool,
) -> Result<ContentHash, NativeEmbedSessionStoreError> {
    if session.active_id() != &state.id {
        return Err(NativeEmbedSessionStoreError::InvalidSessionId);
    }
    let current = if component {
        load_conversation_state(session.log().store(), session.active_id()).await
    } else {
        load_raw_conversation_state(session.log().store(), session.active_id()).await
    }
    .map_err(map_read_error)?;
    match expected_revision {
        Some(expected)
            if (if component {
                component_record(session.log().store(), &current, encode_loaded(&current)?)
                    .await?
                    .revision
            } else {
                encode_raw_loaded(&current)?.revision
            }) == *expected => {}
        _ => return Err(NativeEmbedSessionStoreError::RevisionConflict),
    }
    let retained_reader = crate::conversation_storage::read_conversation_metadata(session.log().store())
        .await
        .map_err(|_| NativeEmbedSessionStoreError::Malformed)?
        .and_then(|metadata| metadata.read_projection);
    let retained_projection = retained_reader.is_some();
    if component && retained_projection {
        return Err(NativeEmbedSessionStoreError::Malformed);
    }
    let mut physical: Option<DurableHistory> = None;
    if component {
        for turn in state.history.turns_mut() {
            session
                .prepare_history_turn_for_commit(turn)
                .await
                .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        }
    } else if crate::logical_read::validate_state(&state).map_err(|_| NativeEmbedSessionStoreError::Malformed)?
        || retained_projection
    {
        if !state.reply_usage.retains(&current.reply_usage)
            || !state.task_contract.retains(&current.task_contract)
            || !state.adopted_transcript.retains(&current.adopted_transcript)
        {
            return Err(NativeEmbedSessionStoreError::Malformed);
        }
        crate::conversation_storage::admit_raw_result_bodies(
            session.log().store(),
            state.history.turns(),
            state.recovery_checkpoint.as_ref(),
        )
        .await
        .map_err(|error| map_read_error(error.into()))?;
        crate::logical_read::verify_stored(session.log().store(), &state.history)
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
        if let Some(checkpoint) = &state.recovery_checkpoint
            && (crate::logical_read::requires_current_projection(&state)
                || retained_reader.is_some_and(|reader| reader.supports_images()))
        {
            crate::logical_read::verify_checkpoint(session.log().store(), checkpoint)
                .await
                .map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
        }
        let mut prepared = state.history.clone();
        for turn in prepared.turns_mut() {
            session
                .prepare_history_turn_for_commit(turn)
                .await
                .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        }
        crate::logical_read::verify_stored(session.log().store(), &prepared)
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        physical = Some(prepared);
    }
    stage_component_snapshots(session.log().store(), &state).await?;
    let committed = match physical.as_ref() {
        Some(physical) => {
            session
                .commit_projected_durable_state_replacement(state.clone(), physical, state.updated_at.as_millis())
                .await
        }
        None => {
            session
                .commit_durable_state_replacement(state.clone(), state.updated_at.as_millis())
                .await
        }
    };
    committed.map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
    published_revision(session.log().store(), &state.id, component).await
}

/// Encoded durable state and the content revision it was read under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeEmbedStoredSession {
    /// Canonical durable-state bytes, or a component envelope from `load_component`.
    pub value: Vec<u8>,
    /// Raw APIs hash `value`; component APIs also bind the authoritative journal.
    pub revision: ContentHash,
}

/// The metadata an embedder needs to list a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeEmbedSessionMetadata {
    /// The session identifier.
    pub id: SessionId,
    /// The workspace currently owning the session.
    pub workspace_root: Option<WorkspaceRoot>,
    /// When the session was last updated.
    pub updated_at: UnixMillis,
}

/// Why the native embed session adapter could not complete an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NativeEmbedSessionStoreError {
    /// Native private storage was unavailable.
    #[error("the native session store is unavailable")]
    Unavailable,
    /// The encoded state exceeds the native whole-state boundary.
    #[error("the encoded session is too large")]
    TooLarge,
    /// The stored content revision differs from the expected revision.
    #[error("the session changed since it was loaded")]
    RevisionConflict,
    /// The encoded state names a different session.
    #[error("the encoded state names a different session")]
    InvalidSessionId,
    /// The session bytes or native record are malformed.
    #[error("the native session record is malformed")]
    Malformed,
    /// A previous native storage format must be migrated by the native runtime.
    #[error("the session must be migrated before whole-state commits")]
    MigrationRequired,
}

/// A whole-state adapter over native `~/.trogonai-agent/sessions` storage.
#[derive(Clone)]
pub struct NativeEmbedSessionStore {
    store: SessionStore,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl NativeEmbedSessionStore {
    /// The canonical store used by this embedding, including child records.
    #[must_use]
    pub const fn session_store(&self) -> &SessionStore {
        &self.store
    }

    /// Builds an adapter over an already-open native session store.
    #[must_use]
    pub fn new(
        store: SessionStore,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        cancel: CancelToken,
        tracer: Arc<Tracer>,
    ) -> Self {
        Self {
            store,
            clock,
            timer,
            cancel,
            tracer,
        }
    }

    /// Reads canonical durable-state bytes and their content-hash revision.
    pub async fn load_encoded(
        &self,
        id: &SessionId,
    ) -> Result<Option<NativeEmbedStoredSession>, NativeEmbedSessionStoreError> {
        let state = match self.load_state(id, true).await {
            Ok(state) => state,
            Err(ReadError::Open(SessionOpenError::NotFound)) => return Ok(None),
            Err(error) => return Err(map_read_error(error)),
        };
        encode_raw_loaded(&state).map(Some)
    }

    /// Commits canonical durable-state bytes using content-hash CAS.
    ///
    /// `None` creates a session and conflicts if it already exists. A supplied
    /// revision updates only the exact state returned by [`Self::load_encoded`].
    /// The target identifier is always decoded from `state.id`; there is no
    /// separate target argument that could disagree with the durable state.
    pub async fn commit_encoded(
        &self,
        encoded: &[u8],
        expected_revision: Option<&ContentHash>,
    ) -> Result<ContentHash, NativeEmbedSessionStoreError> {
        self.commit_inner(encoded, expected_revision, false).await
    }

    /// Retains a conversation-format raw writer after exact admission before repair.
    /// Pre-conversation layouts return [`NativeEmbedSessionStoreError::MigrationRequired`].
    pub async fn open_raw_writer(
        &self,
        id: &SessionId,
        expected: &ContentHash,
    ) -> Result<NativeRawWriter, NativeEmbedSessionStoreError> {
        let resume = ResumeOptions::default();
        let host = self.host();
        let writable = self
            .store
            .root()
            .open_writable_session_dir(id, resume.log.session_lock_deadline, &host)
            .await
            .map_err(|error| map_resume_error(error.into()))?;
        crate::conversation_import::require_settled(writable.store())
            .await
            .map_err(|error| map_read_error(error.into()))?;
        let prospective = crate::conversation_storage::load_raw_resume_state(writable.store(), id)
            .await
            .map_err(|error| map_read_error(error.into()))?
            .ok_or(NativeEmbedSessionStoreError::MigrationRequired)?;
        encode_raw_loaded(&prospective)?;
        crate::conversation_storage::admit_raw_conversation_resume_encoding(&prospective, self.store.workspace_root())
            .map_err(|error| map_read_error(error.into()))?;
        let admitted = load_raw_conversation_state(writable.store(), id)
            .await
            .map_err(map_read_error)?;
        if encode_raw_loaded(&admitted)?.revision != *expected {
            return Err(NativeEmbedSessionStoreError::RevisionConflict);
        }
        let timestamp = UnixMillis::from_system_time(self.clock.now())
            .unwrap_or(UnixMillis::new(0))
            .as_millis()
            .max(admitted.updated_at.as_millis())
            .max(prospective.updated_at.as_millis());
        drop(admitted);
        drop(prospective);
        let loaded =
            crate::loaded_writable::open_conversation_writable_session(writable, timestamp, host.entropy, host.tracer)
                .await
                .map_err(|error| map_resume_error(error.into()))?;
        let loaded = self
            .store
            .finish_workspace_resume(loaded, crate::resume::Rebind::Allowed, &resume, &NoImageRepair, &host)
            .await
            .map_err(map_resume_error)?;
        let loaded = self
            .store
            .finish_resumed_for_write(loaded, &resume, &host)
            .await
            .map_err(map_resume_error)?;
        NativeRawWriter::new(loaded)
    }

    /// Retains a completed raw session without repairing or rebinding its state.
    pub async fn open_completed_raw_writer(
        &self,
        id: &SessionId,
        expected: &ContentHash,
        admission: &CompletedRawAdmission,
    ) -> Result<NativeRawWriter, CompletedRawWriterError> {
        let resume = ResumeOptions::default();
        let host = self.host();
        let writable = self
            .store
            .root()
            .open_writable_session_dir(id, resume.log.session_lock_deadline, &host)
            .await
            .map_err(|error| map_resume_error(error.into()))?;
        crate::conversation_import::preflight(&writable)
            .await
            .map_err(completed_storage_error)?;
        let prospective = crate::conversation_storage::load_raw_resume_state(writable.store(), id)
            .await
            .map_err(completed_storage_error)?
            .ok_or(CompletedRawRefusalError::NormalizationRequired)?;
        encode_raw_loaded(&prospective)?;
        crate::conversation_storage::admit_raw_conversation_resume_encoding(&prospective, self.store.workspace_root())
            .map_err(completed_storage_error)?;
        let admitted = load_raw_conversation_state(writable.store(), id)
            .await
            .map_err(map_read_error)?;
        if encode_raw_loaded(&admitted)?.revision != *expected {
            return Err(NativeEmbedSessionStoreError::RevisionConflict.into());
        }
        if self.store.workspace_root() != &admission.workspace {
            return Err(CompletedRawRefusalError::BindingMismatch.into());
        }
        for state in [&admitted, &prospective] {
            require_completed_binding(state, admission)?;
        }
        let mut replay_scan = crate::conversation_replay::ConversationReplayScan::default();
        let file = crate::log::open_managed_file(
            writable.store().handle().as_ref(),
            crate::log_markers::EVENTS_FILE,
            crate::log_markers::OpenMode::Writable,
        )
        .await
        .map_err(|error| completed_storage_error(error.into()))?;
        let (conversation_writer, physical) = crate::conversation_writer::ConversationWriter::open_without_repair(
            file,
            &mut replay_scan,
            writable.store(),
        )
        .await
        .map_err(completed_storage_error)?;
        match physical.state {
            crate::conversation_writer::ConversationPhysicalState::Completed => {}
            crate::conversation_writer::ConversationPhysicalState::ActiveWork => {
                return Err(CompletedRawRefusalError::ActiveWork.into());
            }
            crate::conversation_writer::ConversationPhysicalState::IncompleteTail => {
                return Err(CompletedRawRefusalError::NormalizationRequired.into());
            }
        }
        let event_bytes = conversation_writer
            .read_committed()
            .await
            .map_err(|error| completed_storage_error(error.into()))?;
        let event_text = std::str::from_utf8(&event_bytes).map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
        let replay_window = replay_scan
            .finish(event_text, conversation_writer.committed_bytes())
            .map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
        let mut state = crate::conversation_storage::load_conversation_state_at_boundary(
            writable.store(),
            id,
            None,
            Some(replay_window),
        )
        .await
        .map_err(completed_storage_error)?
        .ok_or(NativeEmbedSessionStoreError::Malformed)?;
        require_completed_binding(&state, admission)?;
        let current = load_raw_conversation_state(writable.store(), id)
            .await
            .map_err(map_read_error)?;
        if encode_raw_loaded(&current)?.revision != *expected {
            return Err(NativeEmbedSessionStoreError::RevisionConflict.into());
        }
        conversation_writer
            .confirm_read_only_admission(&physical, writable.store(), event_text)
            .await
            .map_err(completed_storage_error)?;
        crate::store::resolve_snapshot_locators(state.history.turns_mut(), self.store.root().display_root(), id)
            .map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
        let position = crate::replay::CommitPosition {
            log_generation: crate::event_log::EventIdentifier::generate(host.entropy),
            through_seq: std::num::NonZeroU64::new(conversation_writer.last_seq()).unwrap_or(std::num::NonZeroU64::MIN),
            through_event_id: crate::event_log::EventIdentifier::generate(host.entropy),
            through_event_log_bytes: std::num::NonZeroU64::new(conversation_writer.committed_bytes())
                .unwrap_or(std::num::NonZeroU64::MIN),
        };
        let mut loaded = crate::loaded_writable::LoadedWritableSession::opened(
            writable,
            state,
            conversation_writer,
            position,
            false,
            None,
            None,
        );
        loaded
            .confirm_writer()
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        crate::start::attach_loaded_writable_child_capability(self.store.root().display_root(), &mut loaded)
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        NativeRawWriter::new(loaded).map_err(Into::into)
    }

    /// Creates raw state and retains its initial owner without reopening it.
    pub async fn create_raw_writer(&self, encoded: &[u8]) -> Result<NativeRawWriter, NativeEmbedSessionStoreError> {
        let state = decode_replacement(encoded, false)?;
        let sessions = self
            .store
            .require_writable()
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        if sessions
            .handle()
            .stat_child(&leaf(state.id.as_str())?)
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?
            .is_some()
        {
            return Err(NativeEmbedSessionStoreError::RevisionConflict);
        }
        let projected =
            crate::logical_read::validate_state(&state).map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
        if projected
            && state
                .history
                .turns()
                .iter()
                .filter_map(trogonai_harness_types::HistoryTurn::execution)
                .flat_map(|execution| &execution.tool_steps)
                .flat_map(|step| &step.tool_results)
                .chain(
                    state
                        .recovery_checkpoint
                        .iter()
                        .flat_map(|checkpoint| &checkpoint.execution.tool_steps)
                        .flat_map(|step| &step.tool_results),
                )
                .any(|result| result.memory.output().handle().is_some() || result.memory.image_handle().is_some())
        {
            return Err(NativeEmbedSessionStoreError::Malformed);
        }
        let mut loaded = if projected {
            self.store
                .root()
                .start_projected_conversation_session(state, &Options::default(), &self.host())
                .await
        } else {
            self.store
                .root()
                .start_conversation_session(state, &Options::default(), &self.host())
                .await
        }
        .map_err(map_start_error)?;
        crate::start::attach_loaded_writable_child_capability(self.store.root().display_root(), &mut loaded)
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        let writer = NativeRawWriter::new(loaded)?;
        writer.load().await?;
        Ok(writer)
    }

    async fn commit_inner(
        &self,
        encoded: &[u8],
        expected_revision: Option<&ContentHash>,
        component: bool,
    ) -> Result<ContentHash, NativeEmbedSessionStoreError> {
        let state = decode_replacement(encoded, component)?;
        let sessions = self
            .store
            .require_writable()
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        let session_leaf = leaf(state.id.as_str())?;
        let existed = sessions
            .handle()
            .stat_child(&session_leaf)
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?
            .is_some();
        if !existed {
            if expected_revision.is_some() {
                return Err(NativeEmbedSessionStoreError::RevisionConflict);
            }
            let projected = !component
                && crate::logical_read::validate_state(&state).map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
            if projected
                && state
                    .history
                    .turns()
                    .iter()
                    .filter_map(trogonai_harness_types::HistoryTurn::execution)
                    .flat_map(|execution| &execution.tool_steps)
                    .flat_map(|step| &step.tool_results)
                    .chain(
                        state
                            .recovery_checkpoint
                            .iter()
                            .flat_map(|checkpoint| &checkpoint.execution.tool_steps)
                            .flat_map(|step| &step.tool_results),
                    )
                    .any(|result| result.memory.output().handle().is_some() || result.memory.image_handle().is_some())
            {
                return Err(NativeEmbedSessionStoreError::Malformed);
            }
            let session = if projected {
                self.store
                    .root()
                    .start_projected_conversation_session(state.clone(), &Options::default(), &self.host())
                    .await
            } else {
                self.store
                    .root()
                    .start_conversation_session(state.clone(), &Options::default(), &self.host())
                    .await
            }
            .map_err(map_start_error)?;
            published_revision(session.log().store(), &state.id, component).await
        } else {
            let mut session = if component {
                self.store
                    .resume_for_write(
                        &state.id,
                        &ResumeOptions::default(),
                        &NoImageRepair,
                        &self.wait(),
                        &self.host(),
                    )
                    .await
                    .map_err(map_resume_error)?
            } else {
                self.resume_raw_for_write(&state.id).await?
            };
            commit_loaded(&mut session, state, expected_revision, component).await
        }
    }

    async fn resume_raw_for_write(
        &self,
        id: &SessionId,
    ) -> Result<crate::loaded_writable::LoadedWritableSession, NativeEmbedSessionStoreError> {
        let resume = ResumeOptions::default();
        let host = self.host();
        let writable = self
            .store
            .root()
            .open_writable_session_dir(id, resume.log.session_lock_deadline, &host)
            .await
            .map_err(|error| map_resume_error(error.into()))?;
        crate::conversation_storage::recover_interrupted_legacy_import(&writable)
            .await
            .map_err(|error| map_read_error(error.into()))?;
        let loaded = match crate::conversation_storage::load_raw_resume_state(writable.store(), id)
            .await
            .map_err(|error| map_read_error(error.into()))?
        {
            Some(current) => {
                encode_raw_loaded(&current)?;
                crate::conversation_storage::admit_raw_conversation_resume_encoding(
                    &current,
                    self.store.workspace_root(),
                )
                .map_err(|error| map_read_error(error.into()))?;
                drop(current);
                // Admission and eager resume share this owner, so a writer cannot grow the archive between them.
                crate::loaded_writable::open_conversation_writable_session(
                    writable,
                    UnixMillis::from_system_time(self.clock.now())
                        .unwrap_or(UnixMillis::new(0))
                        .as_millis(),
                    host.entropy,
                    host.tracer,
                )
                .await
                .map_err(|error| map_resume_error(error.into()))?
            }
            None => self
                .store
                .resume_raw_held_for_write(writable, &resume, &NoImageRepair, &host)
                .await
                .map_err(map_resume_error)?,
        };
        let loaded = self
            .store
            .finish_workspace_resume(loaded, crate::resume::Rebind::Allowed, &resume, &NoImageRepair, &host)
            .await
            .map_err(map_resume_error)?;
        self.store
            .finish_resumed_for_write(loaded, &resume, &host)
            .await
            .map_err(map_resume_error)
    }

    /// Reads the component envelope and its availability-sensitive revision.
    pub async fn load_component(
        &self,
        id: &SessionId,
    ) -> Result<Option<NativeEmbedStoredSession>, NativeEmbedSessionStoreError> {
        let dir = match self.store.open_session_dir(id).await {
            Ok(dir) => dir,
            Err(SessionOpenError::NotFound) => return Ok(None),
            Err(error) => return Err(map_read_error(ReadError::Open(error))),
        };
        let private = PrivateStore::new(dir);
        let _lock = private
            .lock(
                &session_lock_name(),
                LOCK_DEADLINE,
                self.clock.as_ref(),
                self.timer.as_ref(),
                &self.cancel,
            )
            .await
            .map_err(map_lock_error)?;
        let state = match self.load_state(id, false).await {
            Ok(state) => state,
            Err(ReadError::Open(SessionOpenError::NotFound)) => return Ok(None),
            Err(error) => return Err(map_read_error(error)),
        };
        let raw = encode_loaded(&state)?;
        component_record(&private, &state, raw).await.map(Some)
    }

    /// Publishes a component envelope through the native writer and journal.
    pub async fn commit_component(
        &self,
        encoded: &[u8],
        expected: Option<&ContentHash>,
    ) -> Result<ContentHash, NativeEmbedSessionStoreError> {
        self.commit_inner(encoded, expected, true).await
    }

    /// Start a child using this embedding's canonical publication policy.
    pub async fn start_component_child(
        &self,
        state: DurableSessionState,
    ) -> Result<crate::writable::WritableSession, crate::start::StartError> {
        crate::start::start_writable_session(&self.store, state, &Options::default(), self.wait(), &self.host()).await
    }

    /// Retain the canonical native writer for a component turn.
    pub async fn open_component_writer(
        &self,
        id: &SessionId,
    ) -> Result<NativeEmbedWriter, NativeEmbedSessionStoreError> {
        let loaded = self
            .store
            .resume_for_write(
                id,
                &ResumeOptions::default(),
                &NoImageRepair,
                &self.wait(),
                &self.host(),
            )
            .await
            .map_err(map_resume_error)?;
        Ok(NativeEmbedWriter { loaded, stopped: false })
    }

    /// Lists native session metadata newest first.
    pub async fn list(&self) -> Result<Vec<NativeEmbedSessionMetadata>, NativeEmbedSessionStoreError> {
        let Some(sessions) = self.store.root().sessions() else {
            return Ok(Vec::new());
        };
        let children = sessions
            .handle()
            .children()
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        let mut metadata = Vec::new();
        for child in children {
            if !matches!(
                sessions.handle().stat_child(&child).await,
                Ok(Some(stat)) if stat.kind == FileKind::Directory
            ) {
                continue;
            }
            let Ok(id) = SessionId::new(child.as_str()) else {
                continue;
            };
            let Ok(state) = self.load_state(&id, false).await else {
                continue;
            };
            metadata.push(NativeEmbedSessionMetadata {
                id,
                workspace_root: Some(state.workspace_root),
                updated_at: state.updated_at,
            });
        }
        metadata.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| right.id.as_str().cmp(left.id.as_str()))
        });
        Ok(metadata)
    }

    /// Removes a session directory. Removing an absent session succeeds.
    pub async fn remove(&self, id: &SessionId) -> Result<(), NativeEmbedSessionStoreError> {
        let sessions = self
            .store
            .require_writable()
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        let name = leaf(id.as_str())?;
        let Some(session) = sessions
            .existing_child(&name)
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?
        else {
            return Ok(());
        };
        let _lock = session
            .lock(
                &session_lock_name(),
                LOCK_DEADLINE,
                self.clock.as_ref(),
                self.timer.as_ref(),
                &self.cancel,
            )
            .await
            .map_err(map_lock_error)?;
        sessions
            .handle()
            .remove_child_tree(&name)
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
        sessions
            .sync()
            .await
            .map_err(|_| NativeEmbedSessionStoreError::Unavailable)
    }

    async fn load_state(&self, id: &SessionId, raw: bool) -> Result<DurableSessionState, ReadError> {
        let dir = self.store.open_session_dir(id).await?;
        let private = PrivateStore::new(dir);
        if has_conversation_metadata(&private).await? {
            return if raw {
                load_raw_conversation_state(&private, id).await
            } else {
                load_conversation_state(&private, id).await
            };
        }
        self.store
            .load_read_only(id, &ResumeOptions::default(), &self.host())
            .await
    }

    /// Borrow the canonical embedding clock, cancellation and timer.
    pub fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &NoEntropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    /// Canonical commit wait for component child issuance.
    pub fn wait(&self) -> HeldCommitWait {
        HeldCommitWait {
            within: LOCK_DEADLINE,
            clock: Arc::clone(&self.clock),
            timer: Arc::clone(&self.timer),
            cancel: self.cancel.clone(),
        }
    }
}

async fn load_conversation_state(store: &PrivateStore, id: &SessionId) -> Result<DurableSessionState, ReadError> {
    let state = load_conversation_archive_state_if_present(store, id)
        .await?
        .ok_or(ReadError::MigrationRequired)?;
    Ok(state)
}

async fn load_raw_conversation_state(store: &PrivateStore, id: &SessionId) -> Result<DurableSessionState, ReadError> {
    crate::conversation_storage::load_raw_conversation_state_if_present(store, id)
        .await?
        .ok_or(ReadError::MigrationRequired)
}

fn encode_raw_loaded(state: &DurableSessionState) -> Result<NativeEmbedStoredSession, NativeEmbedSessionStoreError> {
    let encoded = encode_loaded(state)?;
    if encoded.value.len() > MAX_SESSION_BYTES {
        return Err(NativeEmbedSessionStoreError::TooLarge);
    }
    Ok(encoded)
}

fn encode_loaded(state: &DurableSessionState) -> Result<NativeEmbedStoredSession, NativeEmbedSessionStoreError> {
    let mut value = String::new();
    let summary = encode_state(&mut value, state).map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
    Ok(NativeEmbedStoredSession {
        value: value.into_bytes(),
        revision: summary.digest,
    })
}

fn leaf(value: &str) -> Result<LeafName, NativeEmbedSessionStoreError> {
    LeafName::new(value).map_err(|_| NativeEmbedSessionStoreError::InvalidSessionId)
}

fn map_start_error(error: SessionStartError) -> NativeEmbedSessionStoreError {
    match error {
        SessionStartError::AlreadyExists => NativeEmbedSessionStoreError::RevisionConflict,
        SessionStartError::Invalid(_) => NativeEmbedSessionStoreError::Malformed,
        _ => NativeEmbedSessionStoreError::Unavailable,
    }
}

fn map_lock_error(_: LockError) -> NativeEmbedSessionStoreError {
    NativeEmbedSessionStoreError::Unavailable
}

fn map_resume_error(error: WritableResumeError) -> NativeEmbedSessionStoreError {
    match error {
        WritableResumeError::Conversation(crate::conversation_storage::ConversationStorageError::RawStateTooLarge)
        | WritableResumeError::Migration(crate::writable::migrate::MigrationError::TooLarge) => {
            NativeEmbedSessionStoreError::TooLarge
        }
        WritableResumeError::Open(SessionOpenError::NotFound) | WritableResumeError::TargetChanged => {
            NativeEmbedSessionStoreError::RevisionConflict
        }
        WritableResumeError::Format(_) => NativeEmbedSessionStoreError::Malformed,
        _ => NativeEmbedSessionStoreError::Unavailable,
    }
}

fn map_read_error(error: ReadError) -> NativeEmbedSessionStoreError {
    match error {
        ReadError::TooLarge => NativeEmbedSessionStoreError::TooLarge,
        ReadError::MigrationRequired => NativeEmbedSessionStoreError::MigrationRequired,
        ReadError::Open(SessionOpenError::NotFound) => NativeEmbedSessionStoreError::Unavailable,
        _ => NativeEmbedSessionStoreError::Malformed,
    }
}

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(0);
    }
}

fn parse_component(
    text: &str,
) -> Result<(String, crate::durable_state::ComponentImageAvailability), NativeEmbedSessionStoreError> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
    let Some(state) = value.get("state") else {
        return Ok((text.to_owned(), Default::default()));
    };
    let state = state.as_str().ok_or(NativeEmbedSessionStoreError::Malformed)?;
    let entries = value
        .get("images")
        .and_then(serde_json::Value::as_object)
        .ok_or(NativeEmbedSessionStoreError::Malformed)?;
    if value.as_object().map(|v| v.len()) != Some(2) {
        return Err(NativeEmbedSessionStoreError::Malformed);
    }
    let mut images = std::collections::BTreeMap::new();
    for (digest, value) in entries {
        let bytes = if value.is_null() {
            None
        } else {
            Some(
                trogonai_harness_text::base64::decode(value.as_str().ok_or(NativeEmbedSessionStoreError::Malformed)?)
                    .map_err(|_| NativeEmbedSessionStoreError::Malformed)?,
            )
        };
        images.insert(digest.clone(), bytes);
    }
    Ok((state.to_owned(), images))
}

fn validate_component(state: &DurableSessionState) -> Result<(), NativeEmbedSessionStoreError> {
    for (digest, bytes) in &state.component_images {
        let attachments: Vec<_> = state
            .image_attachments()
            .filter(|image| image.snapshot_sha256.as_ref() == Some(digest))
            .collect();
        if attachments.is_empty()
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(NativeEmbedSessionStoreError::Malformed);
        }
        for attachment in attachments {
            if !attachment
                .snapshot_path
                .as_deref()
                .is_some_and(|path| crate::SnapshotLeaf::of(attachment).is_ok_and(|leaf| leaf.is_written_as(path)))
            {
                return Err(NativeEmbedSessionStoreError::Malformed);
            }
            if let Some(bytes) = bytes {
                if ContentHash::of(bytes).to_string() != *digest {
                    return Err(NativeEmbedSessionStoreError::Malformed);
                }
                trogonai_harness_images::VerifiedSnapshot::verify(attachment, bytes.clone())
                    .map_err(|_| NativeEmbedSessionStoreError::Malformed)?;
            }
        }
    }
    Ok(())
}

async fn component_record(
    store: &PrivateStore,
    state: &DurableSessionState,
    raw: NativeEmbedStoredSession,
) -> Result<NativeEmbedStoredSession, NativeEmbedSessionStoreError> {
    let referenced: std::collections::BTreeSet<_> = state
        .image_attachments()
        .filter_map(|image| image.snapshot_sha256.clone())
        .collect();
    if state.component_images.is_empty() && referenced.is_empty() {
        return Ok(raw);
    }
    validate_component(state)?;
    let images = state
        .component_images
        .iter()
        .filter_map(|(digest, bytes)| bytes.as_ref().map(|bytes| (digest.clone(), bytes.clone())))
        .collect();
    let dropped = referenced
        .into_iter()
        .filter(|digest| !state.component_images.get(digest).is_some_and(Option::is_some))
        .collect::<Vec<_>>();
    let value = crate::session_envelope::encode_session_envelope(
        std::str::from_utf8(&raw.value).map_err(|_| NativeEmbedSessionStoreError::Malformed)?,
        &images,
        &dropped,
    )
    .into_bytes();
    let (journal_digest, _) = crate::conversation_storage::journal_publication(store)
        .await
        .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
    let mut revision_input = trogonai_harness_types::ContentHasher::new();
    revision_input.update(&value);
    revision_input.update(journal_digest.as_bytes());
    Ok(NativeEmbedStoredSession {
        revision: revision_input.finish(),
        value,
    })
}

pub(crate) async fn stage_component_snapshots(
    store: &PrivateStore,
    state: &DurableSessionState,
) -> Result<(), NativeEmbedSessionStoreError> {
    if state.component_images.is_empty() {
        return Ok(());
    }
    validate_component(state)?;
    let dir = trogonai_harness_images::SnapshotDirectory::open_or_create(store.handle(), "", "images")
        .await
        .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
    for image in state.image_attachments() {
        let Some(digest) = &image.snapshot_sha256 else {
            continue;
        };
        let Some(Some(bytes)) = state.component_images.get(digest) else {
            continue;
        };
        dir.capture_bytes(
            &mut image.clone(),
            bytes,
            &trogonai_harness_images::CaptureBudget::unbounded(),
        )
        .await
        .map_err(|_| NativeEmbedSessionStoreError::Unavailable)?;
    }
    Ok(())
}

async fn published_revision(
    store: &PrivateStore,
    id: &SessionId,
    component: bool,
) -> Result<ContentHash, NativeEmbedSessionStoreError> {
    let state = if component {
        load_conversation_state(store, id).await
    } else {
        load_raw_conversation_state(store, id).await
    }
    .map_err(map_read_error)?;
    let raw = if component {
        encode_loaded(&state)?
    } else {
        encode_raw_loaded(&state)?
    };
    Ok(if component {
        component_record(store, &state, raw).await?.revision
    } else {
        raw.revision
    })
}

#[cfg(test)]
#[path = "native_embed_tests.rs"]
mod tests;
