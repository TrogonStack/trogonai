//! A session's durable state lives in [`WasmSession`] and is written back
//! whole by [`commit_wasm_session`], under the same lock the native arm
//! takes for a log write.

mod constants;
mod volatile;
pub use volatile::VolatileStore;

use std::rc::Rc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use thiserror::Error;

use trogonai_harness_session::WorkspaceRoot as SessionWorkspaceRoot;
use trogonai_harness_session::durable_state::{DurableHistory, DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::runtime::{RestoredSession, SessionRuntime};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{ModelId, ProviderUsage, SessionId, UnixMillis};

use crate::active_session::{ActiveSessionState, WasmSession};
use crate::history_turn_committer::{HistoryTurnCommitError, HistoryTurnCommitter};
use crate::jsonrpc::Message;
use crate::native_sessions::{
    connection_facts, fresh_acp_state, internal, invalid_params, not_initialized, now, send_active_history_updates,
    send_active_session_info_update, session_settings, session_store_failed, write_load_session_response,
    write_new_session_response, write_response, write_session_list,
};
use crate::server::{ServerHost, ServerState};
use crate::session_backend::{ModelCommitError, SessionBackend, SessionBackendError};
use crate::sessions::{RestoreKind, format_iso8601, same_session_id};
use crate::wire::SessionSummary;
use crate::wire::v1::requests::required_session_id;

/// The result of a successful session load: `{"sessionId": ...}`.
#[derive(Serialize)]
struct SessionIdResult<'a> {
    #[serde(rename = "sessionId")]
    session_id: &'a str,
}

pub(crate) fn session_id_result(id: &SessionId) -> Result<Value, SessionBackendError> {
    serde_json::to_value(SessionIdResult {
        session_id: id.as_str(),
    })
    .map_err(|error| SessionBackendError::Write(error.to_string()))
}

/// A turn writer borrowing the existing portable session and its CAS store.
pub struct WasmTurnWriter<'a, S> {
    session: &'a mut WasmSession,
    store: &'a S,
    failed: bool,
}

impl<'a, S: WasmSessionStore> WasmTurnWriter<'a, S> {
    /// Borrow a session exclusively for one ordinary turn.
    pub fn new(session: &'a mut WasmSession, store: &'a S) -> Self {
        Self {
            session,
            store,
            failed: false,
        }
    }

    async fn persist(&mut self, next: DurableSessionState) -> Result<(), TurnWriteError> {
        if self.failed {
            return Err(TurnWriteError::Unavailable);
        }
        match self.store.commit(&next, self.session.revision.as_deref()).await {
            Ok(revision) => {
                self.session.state = next;
                self.session.revision = Some(revision);
                Ok(())
            }
            Err(error) => {
                self.failed = true;
                Err(match error {
                    StoreError::RevisionConflict => TurnWriteError::Conflict,
                    _ => TurnWriteError::Unavailable,
                })
            }
        }
    }
}

use trogonai_harness_agent::subagent_execution::turn_context::writer::{TurnWriteError, TurnWriter};
use trogonai_harness_session::event_log::{Event, apply_event_to_state};
use trogonai_harness_session::loaded_writable::SessionUpdate;
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut};

#[async_trait(?Send)]
impl<S: WasmSessionStore> TurnWriter for WasmTurnWriter<'_, S> {
    fn state(&self) -> &DurableSessionState {
        &self.session.state
    }

    async fn prepare_history_turn_for_commit(&mut self, _turn: &mut HistoryTurn) -> Result<(), TurnWriteError> {
        if self.failed {
            return Err(TurnWriteError::Unavailable);
        }
        Ok(())
    }

    async fn append_event(
        &mut self,
        update: SessionUpdate,
        timestamp_ms: i64,
        _tracer: &trogonai_harness_host::trace::Tracer,
    ) -> Result<(), TurnWriteError> {
        if self.failed {
            return Err(TurnWriteError::Unavailable);
        }
        if let SessionUpdate::ReplyUsageRecorded(reply) = &update {
            let mut receipts = self.session.state.reply_usage.clone();
            if !receipts.record(reply.clone()).map_err(|_| TurnWriteError::Invalid)? {
                return Ok(());
            }
        }
        if let SessionUpdate::TaskContractRecorded(record) = &update {
            let mut contract = self.session.state.task_contract.clone();
            if !contract
                .record((**record).clone())
                .map_err(|_| TurnWriteError::Invalid)?
            {
                return Ok(());
            }
        }
        let event = match update {
            SessionUpdate::HistoryTurnCommitted(value) => Event::HistoryTurnCommitted(value),
            SessionUpdate::ReplyUsageRecorded(value) => Event::ReplyUsageRecorded(value),
            SessionUpdate::TaskContractRecorded(value) => Event::TaskContractRecorded(value),
            SessionUpdate::TranscriptAdopted(value) => Event::TranscriptAdopted(value),
            SessionUpdate::PreferencesChanged(value) => Event::PreferencesChanged(value),
            SessionUpdate::WorkspaceRebound(value) => Event::WorkspaceRebound(value),
            SessionUpdate::RecoveryCheckpointSet(value) => Event::RecoveryCheckpointSet(Box::new(value)),
            SessionUpdate::RecoveryCheckpointCleared => Event::RecoveryCheckpointCleared,
        };
        let mut next = self.session.state.clone();
        apply_event_to_state(&mut next, event, timestamp_ms).map_err(|_| TurnWriteError::Invalid)?;
        self.persist(next).await
    }

    async fn commit_context_compaction(
        &mut self,
        summary: CompactedSummaryHistoryTurn,
        prefix: Option<AssistantHistoryTurn>,
        cut: Option<ContextHistoryCut>,
        timestamp_ms: i64,
        _tracer: &trogonai_harness_host::trace::Tracer,
    ) -> Result<(), TurnWriteError> {
        if summary.summary.trim().is_empty() || prefix.as_ref().is_some_and(|p| !p.assistant.is_empty()) {
            return Err(TurnWriteError::Invalid);
        }
        let mut next = self.session.state.clone();
        next.history
            .compact(summary, prefix, cut)
            .map_err(|_| TurnWriteError::Invalid)?;
        if !next.adopted_transcript.is_empty()
            && !trogonai_harness_session::context_history::is_context_compaction(
                &self.session.state.history,
                &next.history,
            )
        {
            return Err(TurnWriteError::Invalid);
        }
        next.adopted_transcript = Default::default();
        next.updated_at = UnixMillis::new(timestamp_ms);
        self.persist(next).await
    }
}

/// A session as the embedder stored it, and the revision it stored it under.
///
/// The revision is opaque: the embedder wrote it, and only the embedder ever
/// compares it, on the next commit, to what it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSession {
    /// The session.
    pub state: DurableSessionState,
    /// What to hand back when replacing it.
    pub revision: String,
}

/// What a listing says about one session without reading it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    /// What the session is called.
    pub id: SessionId,
    /// When it was last written.
    pub updated_at: UnixMillis,
}

/// Why the embedder's store could not do what it was asked.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The store did not answer.
    #[error("the session store did not answer")]
    Unavailable,
    /// The record is past what the store will carry.
    #[error("the session is larger than the store will carry")]
    TooLarge,
    /// Something else replaced the session since it was read.
    #[error("the session was changed by someone else since it was read")]
    RevisionConflict,
    /// The record read back is not the session that was asked for.
    #[error("the stored session is named something other than what was asked for")]
    InvalidSessionId,
    /// The record bytes are not UTF-8 JSON text.
    #[error("the stored session is not UTF-8")]
    InvalidUtf8,
    /// The record text does not decode as durable session state.
    #[error("the stored session state is malformed")]
    InvalidDurableState,
    /// The optimistic-concurrency revision is not the expected encoding.
    #[error("the stored session revision is malformed")]
    InvalidRevision,
    /// The bytes read back are not a session record, or a listing.
    #[error("the session store answered with something that is not a session")]
    Malformed,
}

impl From<&StoreError> for crate::jsonrpc::SessionStoreFailure {
    fn from(error: &StoreError) -> Self {
        match error {
            StoreError::Unavailable => Self::Unavailable,
            StoreError::TooLarge => Self::TooLarge,
            StoreError::RevisionConflict => Self::RevisionConflict,
            // Each of these is a store answering with bytes that are not the
            // session asked for; a client can do nothing different between them.
            StoreError::InvalidSessionId
            | StoreError::InvalidUtf8
            | StoreError::InvalidDurableState
            | StoreError::InvalidRevision
            | StoreError::Malformed => Self::Malformed,
        }
    }
}

/// The session store the embedder provides.
#[async_trait(?Send)]
pub trait WasmSessionStore {
    /// Optional trusted transcript storage for this session. Keep accepted
    /// content separate from any file the agent can edit and pin it on reload.
    fn adopted_transcripts(
        &self,
        _id: &SessionId,
    ) -> Option<Rc<dyn trogonai_harness_agent::model_call_hook::AdoptedTranscripts>> {
        None
    }

    /// Reads the session named `id`, or `None` when the store does not have it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store did not answer, or answered with something
    /// other than the session asked for.
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError>;

    /// Writes `state` back, replacing the version stamped `expected`, and
    /// answers the revision the store put on what was just written.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store did not answer, will not carry the
    /// record, or holds a version other than `expected`.
    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError>;

    /// Reads what the store holds, without reading any session.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store did not answer, or answered with
    /// something that is not a listing.
    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError>;

    /// Forgets the session named `id`.
    ///
    /// # Errors
    ///
    /// [`StoreError::Unavailable`] when the store did not answer.
    async fn remove(&self, id: &SessionId) -> Result<(), StoreError>;
}

/// Why a session's durable state did not reach the embedder's store.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WasmCommitError {
    /// The session holds no wasm state to write.
    #[error("the session has no durable state to write")]
    PersistenceUnavailable,
    /// The clock could not say when the write happened.
    #[error("the clock could not date the write")]
    Clock,
    /// The runtime's history and its context start disagree.
    #[error("the session's context start is past the end of its history")]
    InvalidHistory,
    /// The store refused the write.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<WasmCommitError> for ModelCommitError {
    fn from(_: WasmCommitError) -> Self {
        Self::PersistenceUnavailable
    }
}

/// The [`SessionBackend`] of the web core: sessions held whole in memory and
/// committed through the embedder's store.
#[derive(Debug, Clone)]
pub struct WasmSessionBackend<S> {
    store: S,
    subagent_factory: Option<Rc<dyn crate::subagent_backend::SubagentBackendFactory>>,
}

impl<S> WasmSessionBackend<S> {
    /// A backend over the embedder's `store`.
    #[must_use]
    pub const fn new(store: S) -> Self {
        Self {
            store,
            subagent_factory: None,
        }
    }

    /// Supply session-scoped subagent persistence issuance.
    #[must_use]
    pub fn with_subagent_backend_factory(
        mut self,
        factory: Rc<dyn crate::subagent_backend::SubagentBackendFactory>,
    ) -> Self {
        self.subagent_factory = Some(factory);
        self
    }

    /// The store the sessions are committed through.
    #[must_use]
    pub const fn store(&self) -> &S {
        &self.store
    }
}

#[async_trait(?Send)]
impl<S: WasmSessionStore> HistoryTurnCommitter for WasmSessionBackend<S> {
    fn adopted_transcripts(
        &self,
        id: &SessionId,
    ) -> Option<Rc<dyn trogonai_harness_agent::model_call_hook::AdoptedTranscripts>> {
        self.store.adopted_transcripts(id)
    }

    async fn commit_task_contract(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        record: trogonai_harness_session::task_contract::TaskContractRecord,
    ) -> Result<(), HistoryTurnCommitError> {
        let mut next = session
            .wasm
            .borrow()
            .clone()
            .ok_or(WasmCommitError::PersistenceUnavailable)?;
        WasmTurnWriter::new(&mut next, &self.store)
            .append_event(
                SessionUpdate::TaskContractRecorded(Box::new(record)),
                now(host).ok_or(WasmCommitError::Clock)?.as_millis(),
                &host.tracer,
            )
            .await
            .map_err(|err| {
                WasmCommitError::Store(match err {
                    TurnWriteError::Conflict => StoreError::RevisionConflict,
                    TurnWriteError::Invalid => StoreError::InvalidDurableState,
                    _ => StoreError::Unavailable,
                })
            })?;
        *session.wasm.borrow_mut() = Some(next);
        Ok(())
    }

    async fn commit_recovery_checkpoint(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        checkpoint: Option<trogonai_harness_session::durable_state::RecoveryCheckpoint>,
    ) -> Result<(), HistoryTurnCommitError> {
        let base = session
            .wasm
            .borrow()
            .clone()
            .ok_or(WasmCommitError::PersistenceUnavailable)?;
        let mut next = base.state;
        next.recovery_checkpoint = checkpoint;
        next.updated_at = now(host).ok_or(WasmCommitError::Clock)?;
        retain_component_images(session, &mut next, None).await;
        let revision = self
            .store
            .commit(&next, base.revision.as_deref())
            .await
            .map_err(WasmCommitError::from)?;
        *session.wasm.borrow_mut() = Some(WasmSession {
            state: next,
            revision: Some(revision),
        });
        Ok(())
    }

    async fn commit_reply_usage(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        reply: &trogonai_harness_session::reply_usage::ReplyUsage,
    ) -> Result<(), HistoryTurnCommitError> {
        let base = session
            .wasm
            .borrow()
            .clone()
            .ok_or(WasmCommitError::PersistenceUnavailable)?;
        let mut next = base.state;
        let fresh = next
            .reply_usage
            .record(reply.clone())
            .map_err(|_| WasmCommitError::InvalidHistory)?;
        if !fresh {
            return Ok(());
        }
        next.total_input_tokens = next
            .total_input_tokens
            .saturating_add(reply.usage.input_tokens.unwrap_or(0));
        next.total_output_tokens = next
            .total_output_tokens
            .saturating_add(reply.usage.output_tokens.unwrap_or(0));
        next.updated_at = now(host).ok_or(WasmCommitError::Clock)?;
        let revision = self
            .store
            .commit(&next, base.revision.as_deref())
            .await
            .map_err(WasmCommitError::from)?;
        *session.wasm.borrow_mut() = Some(WasmSession {
            state: next,
            revision: Some(revision),
        });
        Ok(())
    }

    async fn commit_context_history(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
    ) -> Result<(), HistoryTurnCommitError> {
        commit_wasm_session_locked_with_usage(&self.store, session, host, None)
            .await
            .map_err(HistoryTurnCommitError::from)
    }

    async fn commit_history_turn(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        turn: &HistoryTurn,
    ) -> Result<(), HistoryTurnCommitError> {
        let _ = turn;
        let usage = *session.kernel_turn_usage.borrow();
        commit_wasm_session_locked_with_usage(&self.store, session, host, Some(usage))
            .await
            .map_err(HistoryTurnCommitError::from)
    }
}

#[async_trait(?Send)]
impl<S: WasmSessionStore + Clone + 'static, Transport: trogonai_harness_host::HttpTransport> SessionBackend<Transport>
    for WasmSessionBackend<S>
{
    fn unsupported_message(&self) -> &'static str {
        "Method not available in the web core yet"
    }

    fn session_methods(&self) -> crate::wire::SessionMethods {
        crate::wire::SessionMethods::ALL
    }

    fn includes_provider_config_option(&self) -> bool {
        false
    }

    async fn new_session(&self, state: &mut ServerState<Transport>, msg: &Message) -> Result<(), SessionBackendError> {
        state.connection.borrow_mut().subagent_backend_factory = self.subagent_factory.clone();
        self.handle_new_wasm_session(state, msg).await
    }

    async fn open_claimed_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
        identity: &SessionId,
    ) -> Result<(), SessionBackendError> {
        self.handle_claimed_wasm_session(state, msg, identity).await
    }

    async fn load_session(&self, state: &mut ServerState<Transport>, msg: &Message) -> Result<(), SessionBackendError> {
        state.connection.borrow_mut().subagent_backend_factory = self.subagent_factory.clone();
        self.handle_load_wasm_session(state, msg, RestoreKind::Load).await
    }

    async fn resume_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        // A version 1 client resuming already holds the history; a version 2
        // one says with `replayFrom` whether it wants it replayed.
        let kind = if state.connection.borrow().protocol_version == crate::wire::ProtocolVersion::V2 {
            match crate::wire::v2::requests::replays_from_start(msg.params.as_ref()) {
                Ok(true) => RestoreKind::Load,
                Ok(false) => RestoreKind::Reconnect,
                Err(error) => return invalid_params(state, msg, error.to_string()),
            }
        } else {
            RestoreKind::Reconnect
        };
        state.connection.borrow_mut().subagent_backend_factory = self.subagent_factory.clone();
        self.handle_load_wasm_session(state, msg, kind).await
    }

    async fn close_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        crate::native_sessions::handle_close_session(state, msg).await
    }

    async fn has_saved_session(&self, _state: &ServerState<Transport>, id: &SessionId) -> bool {
        self.store
            .list()
            .await
            .is_ok_and(|entries| entries.iter().any(|entry| &entry.id == id))
    }

    async fn list_sessions(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        self.handle_list_wasm_sessions(state, msg).await
    }

    async fn remove_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        self.handle_remove_wasm_session(state, msg).await
    }

    async fn commit_effort(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        effort: ReasoningEffort,
    ) -> Result<(), ModelCommitError> {
        if session.log.is_writable() {
            return Err(ModelCommitError::PersistenceUnavailable);
        }
        let previous = session.settings().effort.clone();
        session.settings_mut().effort = effort.clone();
        if let Err(error) = commit_wasm_session(&self.store, session, host).await {
            session.settings_mut().effort = previous;
            return Err(error.into());
        }
        Ok(())
    }

    async fn commit_model(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        model: &ModelId,
        speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        let previous = session.settings().clone();
        {
            let mut settings = session.settings_mut();
            settings.model = model.clone();
            speed.apply(&mut settings);
        }
        if let Err(error) = commit_wasm_session(&self.store, session, host).await {
            *session.settings_mut() = previous;
            return Err(error.into());
        }
        Ok(())
    }

    async fn commit_speed(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        let previous = session.settings().clone();
        speed.apply(&mut session.settings_mut());
        if let Err(error) = commit_wasm_session(&self.store, session, host).await {
            *session.settings_mut() = previous;
            return Err(error.into());
        }
        Ok(())
    }

    async fn commit_provider(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        provider: trogonai_harness_types::ProviderId,
        model: &ModelId,
        speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        let previous = session.settings().clone();
        // A switch is a choice the session records, whether or not it
        // recorded a provider before.
        let previous_record = session
            .wasm
            .borrow_mut()
            .as_mut()
            .map(|wasm| wasm.state.preferences.provider.replace(Box::new(provider)));
        {
            let mut settings = session.settings_mut();
            settings.provider = provider;
            settings.model = model.clone();
            speed.apply(&mut settings);
        }
        if let Err(error) = commit_wasm_session(&self.store, session, host).await {
            *session.settings_mut() = previous;
            if let (Some(record), Some(wasm)) = (previous_record, session.wasm.borrow_mut().as_mut()) {
                wasm.state.preferences.provider = record;
            }
            return Err(error.into());
        }
        Ok(())
    }
}

impl<S: WasmSessionStore + Clone + 'static> WasmSessionBackend<S> {
    async fn handle_claimed_wasm_session<Transport: trogonai_harness_host::HttpTransport>(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
        identity: &SessionId,
    ) -> Result<(), SessionBackendError> {
        if state.active_session.is_some() {
            return internal(state, msg, "Claimed session requires a fresh runtime");
        }
        let mode = match crate::server::initial_session_mode(state) {
            Ok(mode) => mode,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        let Some(facts) = connection_facts(state) else {
            return not_initialized(state, msg);
        };
        let (durable, revision) = match self.store.load(identity).await {
            Ok(Some(loaded)) if loaded.state.id == *identity => (loaded.state, Some(loaded.revision)),
            Ok(Some(_)) => return internal(state, msg, "Stored session named another session"),
            Ok(None) => {
                let Some(mut durable) = SessionWorkspaceRoot::new(&facts.workspace_root.as_path().to_string_lossy())
                    .and_then(|workspace_root| fresh_acp_state(&state.host, workspace_root, &facts))
                else {
                    return internal(state, msg, "Failed to prepare claimed session");
                };
                durable.id = identity.clone();
                (durable, None)
            }
            Err(_) => return internal(state, msg, "Session could not be loaded"),
        };
        let mut runtime = SessionRuntime::new(state.cfg.max_history_turns);
        let restored = RestoredSession::new(durable.conversation_language.clone(), durable.history.turns().to_vec())
            .with_context_history_start(durable.history.context_start())
            .with_permissions(durable.permission_state.clone());
        if let Err(error) = runtime.restore(restored) {
            return internal(state, msg, format!("{error:?}"));
        }
        let mut settings = {
            let connection = state.connection.borrow();
            session_settings(
                &connection,
                &facts,
                mode,
                durable.preferences.model.clone(),
                durable.preferences.fast_mode,
                durable.preferences.effort.clone(),
            )
        };
        settings.service_tier.persisted = durable.preferences.service_tier;
        let saved_provider = durable.preferences.provider.as_deref().copied();
        state.active_session = Some(ActiveSessionState::wasm(
            identity.clone(),
            WasmSession {
                state: durable,
                revision,
            },
            settings,
            runtime,
            Rc::new(self.clone()) as Rc<dyn HistoryTurnCommitter>,
        ));
        crate::server::restore_saved_provider(state, saved_provider).await;
        write_response(state, msg, &session_id_result(identity)?)
    }

    /// `handleNewWasmSession`.
    async fn handle_new_wasm_session<Transport: trogonai_harness_host::HttpTransport>(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let mode = match crate::server::initial_session_mode(state) {
            Ok(mode) => mode,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        state.release_active_session().await;
        let Some(facts) = connection_facts(state) else {
            return not_initialized(state, msg);
        };
        let Some(durable) = SessionWorkspaceRoot::new(&facts.workspace_root.as_path().to_string_lossy())
            .and_then(|workspace_root| fresh_acp_state(&state.host, workspace_root, &facts))
        else {
            return internal(state, msg, "Failed to create session");
        };
        let session_id = durable.id.clone();
        let model = durable.preferences.model.clone();
        let runtime = SessionRuntime::new(state.cfg.max_history_turns);
        let revision = match self.store.commit(&durable, None).await {
            Ok(revision) => revision,
            Err(error) => {
                return session_store_failed(state, msg, "Failed to create session", (&error).into());
            }
        };

        let settings = {
            let connection = state.connection.borrow();
            session_settings(&connection, &facts, mode, model, facts.fast_mode, facts.effort.clone())
        };
        let mut settings = settings;
        settings.service_tier.persisted = durable.preferences.service_tier;
        state.active_session = Some(ActiveSessionState::wasm(
            session_id.clone(),
            WasmSession {
                state: durable,
                revision: Some(revision),
            },
            settings,
            runtime,
            Rc::new(self.clone()) as Rc<dyn HistoryTurnCommitter>,
        ));

        write_new_session_response(state, msg, &session_id, false, self).await
    }

    /// `handleLoadWasmSession`.
    /// `handleLoadWasmSession`, for `session/load` and for `session/resume`:
    /// `kind` says whether the client is sent the session's history.
    async fn handle_load_wasm_session<Transport: trogonai_harness_host::HttpTransport>(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
        kind: RestoreKind,
    ) -> Result<(), SessionBackendError> {
        let mode = match crate::server::initial_session_mode(state) {
            Ok(mode) => mode,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        let Some(requested) = session_id_param(state, msg)? else {
            return Ok(());
        };

        if let Some(active) = state.active_session.clone()
            && same_session_id(active.session_id.as_str(), &requested)
        {
            mode.apply(&active);
            if kind.replays_history() {
                send_active_history_updates(state, &requested)?;
            }
            send_active_session_info_update(state).await?;
            crate::native_sessions::finish_version_two_restore(state, &requested, kind)?;
            let model = active.settings().model.clone();
            return write_load_session_response(state, msg, &model, false, self).await;
        }

        let Some(facts) = connection_facts(state) else {
            return not_initialized(state, msg);
        };
        let loaded = match SessionId::new(&requested) {
            Ok(id) => match self.store.load(&id).await {
                Ok(Some(loaded)) => loaded,
                Ok(None) => return invalid_params(state, msg, "Session not found"),
                Err(StoreError::InvalidUtf8) => {
                    return internal(state, msg, "Stored session was not UTF-8");
                }
                Err(StoreError::InvalidDurableState) => {
                    return internal(state, msg, "Stored session state was malformed");
                }
                Err(StoreError::InvalidSessionId) => {
                    return internal(state, msg, "Stored session named another session");
                }
                Err(_) => return internal(state, msg, "Session could not be loaded"),
            },
            Err(_) => return invalid_params(state, msg, "Session not found"),
        };

        let session_id = loaded.state.id.clone();
        let model = loaded.state.preferences.model.clone();
        let fast_mode = loaded.state.preferences.fast_mode;
        let effort = loaded.state.preferences.effort.clone();
        let mut runtime = SessionRuntime::new(state.cfg.max_history_turns);
        let restored = RestoredSession::new(
            loaded.state.conversation_language.clone(),
            loaded.state.history.turns().to_vec(),
        )
        .with_context_history_start(loaded.state.history.context_start())
        .with_permissions(loaded.state.permission_state.clone());
        if let Err(error) = runtime.restore(restored) {
            return internal(state, msg, format!("{error:?}"));
        }

        state.release_active_session().await;
        let settings = {
            let connection = state.connection.borrow();
            session_settings(&connection, &facts, mode, model.clone(), fast_mode, effort)
        };
        let mut settings = settings;
        settings.service_tier.persisted = loaded.state.preferences.service_tier;
        let saved_provider = loaded.state.preferences.provider.as_deref().copied();
        state.active_session = Some(ActiveSessionState::wasm(
            session_id,
            WasmSession {
                state: loaded.state,
                revision: Some(loaded.revision),
            },
            settings,
            runtime,
            Rc::new(self.clone()) as Rc<dyn HistoryTurnCommitter>,
        ));
        crate::server::restore_saved_provider(state, saved_provider).await;
        // Restoring can leave the session on another model than it recorded.
        let model = state
            .active_session
            .as_ref()
            .map_or(model, |active| active.settings().model.clone());

        if kind.replays_history() {
            send_active_history_updates(state, &requested)?;
        }
        send_active_session_info_update(state).await?;
        crate::native_sessions::finish_version_two_restore(state, &requested, kind)?;
        write_load_session_response(state, msg, &model, false, self).await
    }

    /// `handleListWasmSessions`.
    async fn handle_list_wasm_sessions<Transport>(
        &self,
        state: &ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let Ok(entries) = self.store.list().await else {
            return write_session_list(state, msg, &[]);
        };
        let workspace_root = state
            .connection
            .borrow()
            .workspace_root
            .as_ref()
            .map(|root| root.as_path().to_string_lossy().into_owned())
            .unwrap_or_default();
        let sessions = entries
            .iter()
            .map(|entry| SessionSummary {
                session_id: entry.id.as_str().to_owned(),
                cwd: workspace_root.clone(),
                updated_at: format_iso8601(entry.updated_at.as_millis()),
            })
            .collect::<Vec<_>>();
        write_session_list(state, msg, &sessions)
    }

    /// `handleRemoveWasmSession`.
    async fn handle_remove_wasm_session<Transport>(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let Some(requested) = session_id_param(state, msg)? else {
            return Ok(());
        };
        if let Ok(id) = SessionId::new(&requested)
            && self.store.remove(&id).await.is_err()
        {
            return internal(state, msg, "Failed to remove session");
        }
        let names_active = state
            .active_session
            .as_ref()
            .is_some_and(|active| same_session_id(active.session_id.as_str(), &requested));
        if names_active {
            state.release_active_session().await;
        }
        write_response(state, msg, &Value::Null)
    }
}

/// The `sessionId` a load or remove names, or `None` once the request has
/// been refused for not naming one.
fn session_id_param<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<Option<String>, SessionBackendError> {
    match required_session_id(msg.params.as_ref()) {
        Ok(id) => Ok(Some(id.to_owned())),
        Err(error) => {
            invalid_params(state, msg, error.to_string())?;
            Ok(None)
        }
    }
}

/// `commitWasmSession`: writes the session's state back through the store,
/// holding the session's write lock for the length of the write.
///
/// # Errors
///
/// [`WasmCommitError`] when the session has no wasm state, the write could not
/// be dated, or the store refused it; the session's state is unchanged then.
pub async fn commit_wasm_session<S: WasmSessionStore>(
    store: &S,
    session: &ActiveSessionState,
    host: &ServerHost,
) -> Result<(), WasmCommitError> {
    let _write = session.log.lock().await;
    commit_wasm_session_locked(store, session, host).await
}

/// `commitWasmSessionLocked`: the write itself, for a caller already holding
/// the session's write lock.
///
/// # Errors
///
/// As [`commit_wasm_session`].
pub async fn commit_wasm_session_locked<S: WasmSessionStore>(
    store: &S,
    session: &ActiveSessionState,
    host: &ServerHost,
) -> Result<(), WasmCommitError> {
    commit_wasm_session_locked_with_usage(store, session, host, None).await
}

async fn commit_wasm_session_locked_with_usage<S: WasmSessionStore>(
    store: &S,
    session: &ActiveSessionState,
    host: &ServerHost,
    turn_usage: Option<ProviderUsage>,
) -> Result<(), WasmCommitError> {
    let base = session
        .wasm
        .borrow()
        .clone()
        .ok_or(WasmCommitError::PersistenceUnavailable)?;
    let mut next = base.state;
    let (history, context_start, permissions, language) = {
        let runtime = session.runtime.borrow();
        (
            runtime.snapshot_history(),
            runtime.context_history_start(),
            runtime.permissions().clone(),
            runtime.conversation_language().clone(),
        )
    };
    let history = DurableHistory::restored(history, context_start).ok_or(WasmCommitError::InvalidHistory)?;
    if !next.adopted_transcript.is_empty() {
        if trogonai_harness_session::context_history::is_context_compaction(&next.history, &history) {
            next.adopted_transcript = Default::default();
        } else if next.history.context_start() != history.context_start() {
            return Err(WasmCommitError::InvalidHistory);
        }
    }
    next.history = history;
    if turn_usage.is_some() {
        next.recovery_checkpoint = None;
    }
    next.permission_state = permissions;
    next.conversation_language = language;
    next.updated_at = now(host).ok_or(WasmCommitError::Clock)?;
    next.preferences = {
        let settings = session.settings();
        DurableSessionPreferences {
            // A session that records a provider records the one it is on
            // now. One that records none was not started on a provider it
            // could name, and a commit that changes something else does not
            // start naming one.
            provider: next.preferences.provider.as_ref().map(|_| Box::new(settings.provider)),
            service_tier: settings.service_tier.persisted,
            model: settings.model.clone(),
            effort: settings.effort.clone(),
            fast_mode: settings.fast_mode,
        }
    };
    let journal = if session.journal.is_attached() {
        Some(
            session
                .journal
                .state()
                .await
                .ok_or(WasmCommitError::PersistenceUnavailable)?,
        )
    } else {
        None
    };
    if let Some(journal) = &journal {
        if next.history.turns() != journal.history() || next.history.context_start() != journal.context_history_start()
        {
            return Err(WasmCommitError::InvalidHistory);
        }
        let previous = next.reply_usage.total();
        for reply in journal.reply_usage().receipts() {
            next.reply_usage
                .record(reply.clone())
                .map_err(|_| WasmCommitError::InvalidHistory)?;
        }
        let current = next.reply_usage.total();
        next.total_input_tokens = next.total_input_tokens.saturating_add(
            current
                .input_tokens
                .unwrap_or(0)
                .saturating_sub(previous.input_tokens.unwrap_or(0)),
        );
        next.total_output_tokens = next.total_output_tokens.saturating_add(
            current
                .output_tokens
                .unwrap_or(0)
                .saturating_sub(previous.output_tokens.unwrap_or(0)),
        );
        // Open progress belongs to the journal; mirroring its checkpoint would
        // leave a stale second recovery authority after the next journal append.
        next.recovery_checkpoint = None;
    }
    if let Some(turn_usage) = turn_usage.filter(|_| journal.is_none() && next.reply_usage.is_empty()) {
        next.total_input_tokens = next
            .total_input_tokens
            .saturating_add(turn_usage.input_tokens.unwrap_or(0));
        next.total_output_tokens = next
            .total_output_tokens
            .saturating_add(turn_usage.output_tokens.unwrap_or(0));
    }

    let recovered_images = journal
        .as_ref()
        .map(journal_prompt_images)
        .transpose()?
        .unwrap_or_default();
    retain_component_images(session, &mut next, Some(&recovered_images)).await;
    let revision = store.commit(&next, base.revision.as_deref()).await?;
    *session.wasm.borrow_mut() = Some(WasmSession {
        state: next,
        revision: Some(revision),
    });
    Ok(())
}

async fn retain_component_images(
    session: &ActiveSessionState,
    next: &mut DurableSessionState,
    recovered_images: Option<&std::collections::BTreeMap<String, Vec<u8>>>,
) {
    let snapshots =
        trogonai_harness_images::store::SnapshotDirectory::new(session.component_image_snapshots.clone(), "images");
    let mut availability = std::collections::BTreeMap::new();
    for image in next.image_attachments() {
        let Some(digest) = image.snapshot_sha256.as_ref() else {
            continue;
        };
        let bytes = match next.component_images.get(digest) {
            Some(bytes) => bytes.clone(),
            None => match recovered_images.and_then(|images| images.get(digest)) {
                Some(bytes) => Some(bytes.clone()),
                None => snapshots
                    .load_verified(image, &trogonai_harness_images::budget::CaptureBudget::unbounded())
                    .await
                    .ok()
                    .map(|snapshot| snapshot.bytes().to_vec()),
            },
        };
        availability.insert(digest.clone(), bytes);
    }
    next.component_images = availability;
}

fn journal_prompt_images(
    journal: &trogonai_harness_agent::portable_journal::JournalState,
) -> Result<std::collections::BTreeMap<String, Vec<u8>>, WasmCommitError> {
    let mut images = std::collections::BTreeMap::new();
    for input in journal.inputs().iter().filter(|input| {
        input.input.id.as_str().starts_with("prompt/") || input.input.id.as_str().starts_with("follow_up/")
    }) {
        let blocks: Vec<Value> =
            serde_json::from_str(&input.input.text).map_err(|_| WasmCommitError::InvalidHistory)?;
        for block in blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("image"))
        {
            let encoded = block
                .get("data")
                .and_then(Value::as_str)
                .ok_or(WasmCommitError::InvalidHistory)?;
            let media = block
                .get("mimeType")
                .and_then(Value::as_str)
                .ok_or(WasmCommitError::InvalidHistory)?;
            trogonai_harness_images::image_data::validate_image(encoded, media)
                .map_err(|_| WasmCommitError::InvalidHistory)?;
            let bytes = trogonai_harness_text::base64::decode(encoded).map_err(|_| WasmCommitError::InvalidHistory)?;
            images.insert(trogonai_harness_types::ContentHash::of(&bytes).to_string(), bytes);
        }
    }
    Ok(images)
}

#[cfg(test)]
pub(crate) mod tests;
