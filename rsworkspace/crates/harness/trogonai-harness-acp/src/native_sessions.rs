//! Native session loading and history composition.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use thiserror::Error;

use crate::execution_replay::{ReplayFrame, plan_execution_replay_with};
use crate::session_journal::SessionJournal;
use trogonai_harness_agent::portable_journal::{JournalError, JournalState};
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::journal::{JournalId, JournalStore};
use trogonai_harness_host::{ProcessAttach, trace_log};
use trogonai_harness_mcp::legacy_url_registry::Waiters;
use trogonai_harness_mcp::runtime::Access;
use trogonai_harness_mcp::server_runtime::connect::ProtocolDiagnostic;
use trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle;
use trogonai_harness_mcp::server_runtime::discovery_pass::DiscoveryRun;
use trogonai_harness_mcp::server_runtime::published_tools::ReservedToolNames;
use trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters;
use trogonai_harness_mcp::streamable_http::PostSeams;
use trogonai_harness_session::DisplayMetadata;
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::WorkspaceRoot as SessionWorkspaceRoot;
use trogonai_harness_session::authority::AuthorityError;
use trogonai_harness_session::child_store::ChildStoreError;
use trogonai_harness_session::discovery::CandidateError;
use trogonai_harness_session::durable_state::{
    DurableSessionPreferences, DurableSessionState, RecoveryCheckpoint, RecoveryToolState,
};
use trogonai_harness_session::event_log::{Event, PreferencesChanged};
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::layout::{generate_session_id, session_dir};
use trogonai_harness_session::legacy_background_migration;
use trogonai_harness_session::listing;
use trogonai_harness_session::log::{FailedTailDisposition, SessionLockError, SessionOpenError};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::resume::{LegacyImageRepair, WritableResumeError};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::runtime::{RestoredSession, SessionRuntime};
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::{ResumeOptions, ResumeTarget};
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_session::turn::interrupted_turn_notice;
use trogonai_harness_session::writable::SessionResumeError;
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_session::writable::migrate::MigrationError;
use trogonai_harness_subagent::control_store::LoadError;
use trogonai_harness_subagent::resume_admission::{ExternalPromptError, resume_for_external_prompt};
use trogonai_harness_tooling::Modes;
use trogonai_harness_tooling::builtin_modes::default_mode_id;
use trogonai_harness_tooling::saved_output_sources::SavedOutputSources;
use trogonai_harness_types::execution::{ExecutionMemory, UserTurn};
use trogonai_harness_types::recovery::{
    Attempt, ModelFailureDiagnostic, ModelRecoveryRequiredAction, PausedRecovery, RouteRecoveryKind,
    RouteRecoveryStatus,
};
use trogonai_harness_types::{Credential, HistoryTurn, ModeId, ModelId, ReasoningEffort, SessionId, UnixMillis};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::active_session::{ActiveSessionState, SessionLog, SessionSettings};
use crate::history_turn_committer::NoCommitter;
use crate::jsonrpc::{Message, RpcError, error_code};
use crate::legacy_url::{LegacyUrlSink, NotificationSink};
use crate::mcp_servers::{self, Preparation, PreparedRuntime};
use crate::mcp_session_prep::{append_project_mcp_configs, retire_reduced_active_mcp};
use crate::mcp_session_seams::McpSessionSeams;
use crate::prompt::client_system_prompt::ClientSystemPrompt;
use crate::prompt_seam::PromptHandles;
use crate::server::{
    Connection, FlushError, ServerHost, ServerState, SessionModeSelection, SharedWriter,
    refresh_model_catalog_for_options,
};
use crate::session_backend::{ModelCommitError, SessionBackend, SessionBackendError};
use crate::session_mcp::{CONNECTION_OPEN, LiveMcp};
use crate::sessions::{
    RestoreKind, SLASH_COMMANDS, format_iso8601, mode_config_option, mode_summaries, model_config_option,
    same_session_id,
};
use crate::wire::v1::requests::required_session_id;
use crate::wire::{
    self, ConfigOption, ProtocolVersion, SessionSetup, SessionSummary, ToolCallStatus, Update, generate_message_id,
};
use crate::workspace_binding::{self, Binding};
use trogonai_harness_gateway::capabilities::CapabilityResolver as _;

mod constants;
mod journal;
use constants::{HELD_COMMIT_WAIT, TRACE_SCOPE};

/// What every MCP server a session names is connected with.
pub struct McpSeams {
    /// Starts a child process, for the servers that are one.
    pub attach: Box<dyn ProcessAttach>,
    /// Carries the messages of the servers reached over HTTP.
    pub http: Arc<dyn HttpTransport>,
    /// What a turn's own MCP call needs from the session this backend opens,
    /// shared with every [`ActiveSessionState`] rather than rebuilt per one.
    pub session: Rc<McpSessionSeams>,
    /// The names something other than a server already answers to.
    pub reserved: Box<dyn ReservedToolNames>,
    /// Renders a modern refusal into what a server is left holding.
    pub diagnostic: Box<dyn ProtocolDiagnostic>,
}

/// The [`SessionBackend`] of a native host: sessions live in the profile's
/// session store and are written through
/// [`WritableSession`](trogonai_harness_session::writable::WritableSession).
pub struct NativeSessionBackend {
    settings: Arc<dyn MigrationSettings>,
    images: Box<dyn LegacyImageRepair>,
    mcp: McpSeams,
    /// Where each new session also keeps its journal, besides its local files.
    journal: Option<Arc<dyn JournalStore>>,
}

impl NativeSessionBackend {
    /// A backend whose store migrates under `settings`, repairs legacy
    /// images through `images` and connects MCP servers with `mcp`.
    #[must_use]
    pub fn new(settings: Arc<dyn MigrationSettings>, images: Box<dyn LegacyImageRepair>, mcp: McpSeams) -> Self {
        Self {
            settings,
            images,
            mcp,
            journal: None,
        }
    }

    /// The same backend, keeping each new session's journal in `store` too,
    /// under the session's id.
    ///
    /// The journal records each turn as it runs, so another process can
    /// follow the session from the store. A session that cannot open its
    /// journal is not started.
    #[must_use]
    pub fn with_journal(mut self, store: Arc<dyn JournalStore>) -> Self {
        self.journal = Some(store);
        self
    }
}

#[async_trait(?Send)]
impl<Transport: HttpTransport> SessionBackend<Transport> for NativeSessionBackend {
    fn unsupported_message(&self) -> &'static str {
        "Method not found"
    }

    fn session_methods(&self) -> crate::wire::SessionMethods {
        crate::wire::SessionMethods::ALL
    }

    async fn new_session(&self, state: &mut ServerState<Transport>, msg: &Message) -> Result<(), SessionBackendError> {
        self.handle_new_session(state, msg).await
    }

    async fn new_libtrogonai_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        self.handle_new_libtrogonai_session(state, msg).await
    }

    async fn load_session(&self, state: &mut ServerState<Transport>, msg: &Message) -> Result<(), SessionBackendError> {
        self.handle_restore_session(state, msg, RestoreKind::Load).await
    }

    async fn resume_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        // Version 2 folds `session/load` into `session/resume`: a resume
        // that asks to replay from the start restores the way a load does.
        let kind = if state.connection.borrow().protocol_version == ProtocolVersion::V2 {
            match crate::wire::v2::requests::replays_from_start(msg.params.as_ref()) {
                Ok(true) => RestoreKind::Load,
                Ok(false) => RestoreKind::Reconnect,
                Err(error) => return invalid_params(state, msg, error.to_string()),
            }
        } else {
            RestoreKind::Reconnect
        };
        self.handle_restore_session(state, msg, kind).await
    }

    async fn close_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        handle_close_session(state, msg).await
    }

    async fn list_sessions(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        self.handle_list_sessions(state, msg).await
    }

    async fn remove_session(
        &self,
        _state: &mut ServerState<Transport>,
        _msg: &Message,
    ) -> Result<(), SessionBackendError> {
        Err(SessionBackendError::Unsupported)
    }

    async fn commit_model(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        model: &ModelId,
        speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        let mut log = session.log.lock().await;
        let writable = log.as_mut().ok_or(ModelCommitError::PersistenceUnavailable)?;
        let now = now(host).ok_or(ModelCommitError::PersistenceUnavailable)?;
        writable
            .append_event(
                Event::PreferencesChanged(PreferencesChanged {
                    provider: None,
                    service_tier: Some(speed.service_tier().persisted),
                    model: Some(model.clone()),
                    effort: None,
                    fast_mode: Some(speed.fast_mode()),
                }),
                now,
                FailedTailDisposition::RollbackBeforeAdapterContinue,
                &host.log_options,
                &host.session_host(),
            )
            .await?;
        let mut settings = session.settings_mut();
        settings.model = model.clone();
        speed.apply(&mut settings);
        Ok(())
    }

    async fn commit_effort(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        effort: ReasoningEffort,
    ) -> Result<(), ModelCommitError> {
        let mut log = session.log.lock().await;
        let writable = log.as_mut().ok_or(ModelCommitError::PersistenceUnavailable)?;
        let now = now(host).ok_or(ModelCommitError::PersistenceUnavailable)?;
        writable
            .append_event(
                Event::PreferencesChanged(PreferencesChanged {
                    provider: None,
                    service_tier: None,
                    model: None,
                    effort: Some(effort.clone()),
                    fast_mode: None,
                }),
                now,
                FailedTailDisposition::RollbackBeforeAdapterContinue,
                &host.log_options,
                &host.session_host(),
            )
            .await?;
        session.settings_mut().effort = effort;
        Ok(())
    }

    async fn commit_speed(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        let mut log = session.log.lock().await;
        let writable = log.as_mut().ok_or(ModelCommitError::PersistenceUnavailable)?;
        writable
            .append_event(
                Event::PreferencesChanged(PreferencesChanged {
                    provider: None,
                    model: None,
                    effort: None,
                    fast_mode: Some(speed.fast_mode()),
                    service_tier: Some(speed.service_tier().persisted),
                }),
                now(host).ok_or(ModelCommitError::PersistenceUnavailable)?,
                FailedTailDisposition::RollbackBeforeAdapterContinue,
                &host.log_options,
                &host.session_host(),
            )
            .await?;
        speed.apply(&mut session.settings_mut());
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
        let mut log = session.log.lock().await;
        let writable = log.as_mut().ok_or(ModelCommitError::PersistenceUnavailable)?;
        let now = now(host).ok_or(ModelCommitError::PersistenceUnavailable)?;
        writable
            .append_event(
                Event::PreferencesChanged(PreferencesChanged {
                    provider: Some(Box::new(provider)),
                    service_tier: Some(speed.service_tier().persisted),
                    model: Some(model.clone()),
                    effort: None,
                    fast_mode: Some(speed.fast_mode()),
                }),
                now,
                FailedTailDisposition::RollbackBeforeAdapterContinue,
                &host.log_options,
                &host.session_host(),
            )
            .await?;
        let mut settings = session.settings_mut();
        settings.provider = provider;
        settings.model = model.clone();
        speed.apply(&mut settings);
        Ok(())
    }
}

/// Why the profile's session store could not be opened.
#[derive(Debug, Error)]
enum StoreUnavailableError {
    /// The host has no profile home to keep sessions under.
    #[error("no profile home")]
    NoHome,
    /// The home is there but its sessions directory did not open.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// The workspace is not somewhere a session can be keyed by.
    #[error("workspace root is not an absolute path")]
    Workspace,
}

/// What `initialize` established, read once per request.
pub(crate) struct ConnectionFacts {
    pub(crate) workspace_root: WorkspaceRoot,
    pub(crate) authorization: trogonai_harness_types::ProviderAuthorization,
    pub(crate) api_key: Option<Credential>,
    pub(crate) selected_model: ModelId,
    pub(crate) configured_model: ModelId,
    pub(crate) process_model_override: bool,
    /// The provider a session started now records, when it records one.
    pub(crate) session_provider: Option<trogonai_harness_types::ProviderId>,
    pub(crate) fast_mode: bool,
    pub(crate) service_tier: trogonai_harness_types::service_tier::ServiceTierSelection,
    pub(crate) effort: ReasoningEffort,
}

/// What `activateSession` is handed.
/// What a session that never became active leaves behind, so the caller can
/// discard what it started.
struct Unactivated {
    store: SessionStore,
    writable: NativeWritableSession,
}

struct SessionActivation {
    session_id: SessionId,
    writable: NativeWritableSession,
    mode: SessionModeSelection,
    model: ModelId,
    fast_mode: bool,
    effort: ReasoningEffort,
    runtime: SessionRuntime,
    mcp: Option<LiveMcp>,
    /// The client system prompt this activation's session carries, already
    /// persisted (new) or restored (load/resume). `None` when the client
    /// sent none and the session has none stored.
    client_system_prompt: Option<crate::prompt::client_system_prompt::ClientSystemPrompt>,
    /// This activation's session's recorded MCP tool identities, already
    /// empty (new) or restored (load/resume). An unreadable record is
    /// dropped rather than failing the restore: it is replay display
    /// metadata, not evidence the session depends on.
    tool_identity_record: crate::prompt::tool_identity_record::Record,
    /// The workspace the client's `cwd` staged, installed only once the
    /// previous session has been released.
    workspace: Option<Binding>,
    /// The journal this activation's session keeps, already opened, with what
    /// it held when opened, or `None` when no journal is configured.
    journal: Option<OpenedJournal>,
}

impl NotificationSink for SharedWriter {
    fn notify(&self, method: &str, params: &Value) {
        let _ = self.lock().write_notification(method, params);
    }
}

impl NativeSessionBackend {
    /// `handleNewSession`.
    async fn handle_new_session<Transport: HttpTransport>(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let mode = match crate::server::initial_session_mode(state) {
            Ok(mode) => mode,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        // Validate the client system prompt before any session side effect.
        let client_system_prompt = match ClientSystemPrompt::parse(msg.params.as_ref()) {
            Ok(prompt) => prompt,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        let workspace = match workspace_binding::prepare(state, msg.params.as_ref()).await {
            Ok(workspace) => workspace,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        let params_raw = msg.params.as_ref().map(Value::to_string);
        let version = state.connection.borrow().protocol_version;
        let mut configs = match mcp_servers::parse(version, params_raw.as_deref()) {
            Ok(configs) => configs,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        if !state.cfg.allow_acp_mcp && !configs.is_empty() {
            return invalid_params(state, msg, "MCP servers are unavailable in this runtime");
        }
        if state.cfg.allow_acp_mcp {
            append_project_mcp_configs(state, &mut configs);
            retire_reduced_active_mcp(state, &configs).await;
        }
        let Some(facts) = connection_facts_within(state, workspace.as_ref()) else {
            return not_initialized(state, msg);
        };
        let mcp = match self.prepare_mcp(state, configs).await {
            Ok(mcp) => mcp,
            Err(message) => return invalid_params(state, msg, message),
        };

        let store = match self
            .open_store(&state.host, &facts.workspace_root, OpenMode::Writable)
            .await
        {
            Ok(store) => store,
            Err(_) => return internal(state, msg, "Session store not available"),
        };

        let Some(initial) = fresh_acp_state(&state.host, store.workspace_root().clone(), &facts) else {
            return internal(state, msg, "Failed to create session");
        };
        let host = Rc::clone(&state.host);
        let Ok(writable) = start_writable_session(
            &store,
            initial,
            &host.log_options,
            held_commit_wait(&host),
            &host.session_host(),
        )
        .await
        else {
            return internal(state, msg, "Failed to create session");
        };
        let mut writable = NativeWritableSession::from_conversation(writable);

        if let Some(prompt) = &client_system_prompt {
            let persisted = match writable.child_capability() {
                Ok(capability) => prompt.persist(capability).await.is_ok(),
                Err(_) => false,
            };
            if !persisted {
                store.discard_pristine_native_session(writable, &host.tracer).await;
                return internal(state, msg, "Failed to save the client system prompt");
            }
        }

        let session_id = writable.active_id().clone();
        let mut runtime = SessionRuntime::new(state.cfg.max_history_turns);
        runtime
            .configure_web_fetch_artifacts(
                writable.log().store(),
                &session_dir(store.root().display_root(), &session_id).to_string_lossy(),
            )
            .await;

        // Opened before anything is activated, so a journal that cannot open
        // leaves the previous session active and nothing of this one behind.
        let journal = match self.open_journal(&host, &session_id).await {
            Ok(journal) => journal,
            Err(error) => {
                trace_log!(
                    host.tracer,
                    TRACE_SCOPE,
                    "session journal unavailable session={} err={error}",
                    session_id.as_str()
                );
                store.discard_pristine_native_session(writable, &host.tracer).await;
                return internal(state, msg, "Failed to open the session journal");
            }
        };
        if let Err(error) = state.cancel_and_reap_active_prompt().await {
            return Err(SessionBackendError::Write(error));
        }
        let activation = SessionActivation {
            session_id: session_id.clone(),
            writable,
            mode,
            model: facts.selected_model.clone(),
            fast_mode: facts.fast_mode,
            effort: facts.effort.clone(),
            runtime,
            mcp,
            client_system_prompt,
            tool_identity_record: crate::prompt::tool_identity_record::Record::new(),
            workspace,
            journal,
        };
        if let Err(left) = self.activate_session(state, store, &facts, activation).await {
            left.store
                .discard_pristine_native_session(left.writable, &host.tracer)
                .await;
            return internal(state, msg, "Failed to save active session");
        }

        refresh_model_catalog_for_options(state)
            .await
            .map_err(|error| SessionBackendError::Write(error.to_string()))?;
        write_new_session_response(state, msg, &session_id, true, self).await
    }

    /// `handleNewLibtrogonaiSession`.
    async fn handle_new_libtrogonai_session<Transport: HttpTransport>(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let mode = match crate::server::initial_session_mode(state) {
            Ok(mode) => mode,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        if let Err(error) = state.release_active_session().await {
            return internal(state, msg, flush_error_name(&error));
        }
        let Some(facts) = connection_facts(state) else {
            return not_initialized(state, msg);
        };
        let session_id = generate_session_id(state.host.clock.as_ref(), state.host.entropy.as_ref());
        let mut runtime = SessionRuntime::new(state.cfg.max_history_turns);
        let fork_handle = msg
            .params
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|params| params.get("forkHandle"))
            .and_then(Value::as_str);
        let fork_snapshot = match fork_handle {
            Some(handle) => Some(
                crate::fork_registry::resolve(handle)
                    .ok_or_else(|| SessionBackendError::Write("Unknown libtrogonai fork handle".to_owned()))?,
            ),
            None => None,
        };
        if let Some(snapshot) = &fork_snapshot {
            runtime
                .restore_shared_history(Arc::clone(&snapshot.committed), snapshot.context_history_start)
                .map_err(|_| SessionBackendError::Write("Invalid libtrogonai fork snapshot".to_owned()))?;
        }
        let settings = {
            let connection = state.connection.borrow();
            session_settings(
                &connection,
                &facts,
                mode,
                facts.selected_model.clone(),
                facts.fast_mode,
                facts.effort.clone(),
            )
        };
        let mut active = ActiveSessionState::libtrogonai(session_id.clone(), settings, runtime, Rc::new(NoCommitter));
        active.language = state.open_session_language();
        *active.contract_request.borrow_mut() = state.staged_contract.take();
        *active.prompt_hooks.borrow_mut() = state
            .staged_prompt_hooks
            .take()
            .map(crate::prompt_hooks::PromptHooks::new);
        if let Some(snapshot) = fork_snapshot {
            *active.kernel_turn_usage.borrow_mut() = snapshot.turn_usage;
            active.steering.restore(&snapshot.steering);
            *active.latest_kernel_snapshot.borrow_mut() = Some(snapshot);
            active.kernel_fresh.set(false);
        }
        state.active_session = Some(active);
        refresh_model_catalog_for_options(state)
            .await
            .map_err(|error| SessionBackendError::Write(error.to_string()))?;
        write_new_session_response(state, msg, &session_id, true, self).await
    }

    /// `handleRestoreSession`: `session/load` replays the history the
    /// session already has, `session/resume` reconnects without it.
    async fn handle_restore_session<Transport: HttpTransport>(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
        kind: RestoreKind,
    ) -> Result<(), SessionBackendError> {
        let mode = match crate::server::initial_session_mode(state) {
            Ok(mode) => mode,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        let requested_id = match required_session_id(msg.params.as_ref()) {
            Ok(id) => id.to_owned(),
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        let workspace = match workspace_binding::prepare(state, msg.params.as_ref()).await {
            Ok(workspace) => workspace,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };

        let params_raw = msg.params.as_ref().map(ToString::to_string);
        let version = state.connection.borrow().protocol_version;
        let parsed = match kind {
            RestoreKind::Load => mcp_servers::parse(version, params_raw.as_deref()),
            RestoreKind::Reconnect => mcp_servers::parse_resume(version, params_raw.as_deref()),
        };
        let configs = match parsed {
            Ok(configs) => configs,
            Err(error) => return invalid_params(state, msg, error.to_string()),
        };
        let Some(facts) = connection_facts_within(state, workspace.as_ref()) else {
            return not_initialized(state, msg);
        };
        let mcp = match self.prepare_mcp(state, configs).await {
            Ok(mcp) => mcp,
            Err(message) => return invalid_params(state, msg, message),
        };

        // Loading the active session into another workspace releases it and
        // reopens it through the ordinary rebinding path below.
        let rebinds_active = workspace.is_some()
            && state
                .active_session
                .as_ref()
                .is_some_and(|active| same_session_id(active.session_id.as_str(), &requested_id));
        if rebinds_active {
            if let Err(error) = state.cancel_and_reap_active_prompt().await {
                return Err(SessionBackendError::Write(error));
            }
            if let Err(error) = state.release_active_session().await {
                return internal(state, msg, flush_error_name(&error));
            }
        }
        let same_session = state
            .active_session
            .as_ref()
            .filter(|active| same_session_id(active.session_id.as_str(), &requested_id))
            .cloned();
        if let Some(active) = same_session {
            return self.reattach_active_session(state, msg, &active, kind, mcp, mode).await;
        }

        let host = Rc::clone(&state.host);
        let store = match self.open_store(&host, &facts.workspace_root, OpenMode::Writable).await {
            Ok(store) => store,
            Err(_) => return internal(state, msg, "Session store not available"),
        };

        let Ok(session_id) = SessionId::new(requested_id.clone()) else {
            return LoadFailure::InvalidSessionId.write(state, msg);
        };
        let journal = match self.open_session_journal(&host, &session_id).await {
            Ok(journal) => journal,
            Err(error) => {
                trace_log!(
                    host.tracer,
                    TRACE_SCOPE,
                    "session journal unavailable session={} err={error}",
                    session_id.as_str()
                );
                return internal(state, msg, "Failed to open the session journal");
            }
        };
        let resume = ResumeOptions {
            allow_large_legacy: false,
            seed_preferences: Some(DurableSessionPreferences {
                provider: None,
                service_tier: facts.service_tier.persisted,
                model: facts.configured_model.clone(),
                effort: facts.effort.clone(),
                fast_mode: facts.fast_mode,
            }),
            log: host.log_options.clone(),
            keep_recorded_workspace: false,
        };
        let wait = held_commit_wait(&host);
        let resumed = resume_for_external_prompt(
            &store,
            &ResumeTarget::Id(session_id.clone()),
            &resume,
            self.images.as_ref(),
            &wait,
            &host.session_host(),
        )
        .await;
        let (mut writable, journal) = match (resumed, journal) {
            (Ok(writable), journal) => {
                let mut writable = NativeWritableSession::from_conversation(writable);
                match reconcile_journal(&host, &mut writable, journal).await {
                    Ok(journal) => (writable, journal),
                    Err(error) => return journal_restore_failed(state, msg, &session_id, &error),
                }
            }
            // Not kept here, but its journal holds it: another host ran it.
            (Err(error), Some(journal)) if stored_nothing(&error) && !journal::holds_no_session(&journal.held) => {
                match session_from_journal(&host, &store, &facts, &session_id, &journal.held).await {
                    Ok(writable) => (writable, Some(journal)),
                    Err(error) => return journal_restore_failed(state, msg, &session_id, &error),
                }
            }
            (Err(error), _) => return handle_load_failure(state, msg, &error),
        };
        // The journal is the authority on the open turn: a local checkpoint
        // is shown only for a session it does not keep.
        let checkpoint = journal
            .as_ref()
            .and_then(|opened| opened.held.open_turn())
            .map(|open| open.resume_checkpoint())
            .or_else(|| writable.state().recovery_checkpoint.clone());

        let session_id = writable.state().id.clone();
        let effective_model = if facts.process_model_override {
            facts.selected_model.clone()
        } else {
            writable.state().preferences.model.clone()
        };
        let fast_mode = writable.state().preferences.fast_mode;
        let effort = writable.state().preferences.effort.clone();
        let saved_provider = writable.state().preferences.provider.as_deref().copied();

        let mut runtime = SessionRuntime::new(state.cfg.max_history_turns);
        let durable = writable.state();
        let restored = RestoredSession::new(durable.conversation_language.clone(), durable.history.turns().to_vec())
            .with_context_history_start(durable.history.context_start())
            .with_permissions(durable.permission_state.clone());
        if let Err(error) = runtime.restore(restored) {
            return internal(state, msg, format!("{error:?}"));
        }
        runtime
            .configure_web_fetch_artifacts(
                writable.log().store(),
                &session_dir(store.root().display_root(), &session_id).to_string_lossy(),
            )
            .await;

        // Read before the active session is released, so an unreadable
        // prompt fails this restore without replacing a different active
        // session.
        let client_system_prompt = match writable.child_capability() {
            Ok(capability) => match ClientSystemPrompt::load(capability).await {
                Ok(prompt) => prompt,
                Err(_) => {
                    return internal(state, msg, "Session client system prompt could not be restored");
                }
            },
            Err(_) => None,
        };
        let tool_identity_record = match writable.child_capability() {
            Ok(capability) => crate::prompt::tool_identity_record::Record::load(capability)
                .await
                .unwrap_or_default(),
            Err(_) => crate::prompt::tool_identity_record::Record::new(),
        };

        if let Err(error) = state.cancel_and_reap_active_prompt().await {
            return Err(SessionBackendError::Write(error));
        }
        let activation = SessionActivation {
            session_id: session_id.clone(),
            writable,
            mode,
            model: effective_model.clone(),
            fast_mode,
            effort,
            runtime,
            mcp,
            client_system_prompt,
            tool_identity_record,
            workspace,
            journal,
        };
        if self.activate_session(state, store, &facts, activation).await.is_err() {
            return internal(state, msg, "Failed to save active session");
        }
        crate::server::restore_saved_provider(state, saved_provider).await;
        // Restoring can leave the session on another model than it recorded.
        let effective_model = state
            .active_session
            .as_ref()
            .map_or(effective_model, |active| active.settings().model.clone());

        let mut sources = SavedOutputSources::new();
        if kind.replays_history() {
            sources = send_active_history_updates(state, requested_id.as_str())?;
        }
        send_pending_recovery_update(state, &requested_id, checkpoint.as_ref(), &mut sources)?;
        send_active_session_info_update(state).await?;
        finish_version_two_restore(state, &requested_id, kind)?;
        write_load_session_response(state, msg, &effective_model, true, self).await
    }

    /// The branch of `handleRestoreSession` for the session already active:
    /// its MCP servers are replaced and its mode reset, but its log stays
    /// open.
    async fn reattach_active_session<Transport: HttpTransport>(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
        active: &ActiveSessionState,
        kind: RestoreKind,
        mcp: Option<LiveMcp>,
        mode: SessionModeSelection,
    ) -> Result<(), SessionBackendError> {
        if let Err(error) = state.cancel_and_reap_active_prompt().await {
            return Err(SessionBackendError::Write(error));
        }
        state.disable_subagent_host();
        let given = state.staged_contract.take();
        if let Some(config) = state.staged_prompt_hooks.take() {
            // A reattach that names no hooks keeps the ones the session runs
            // with, and what they already delivered.
            *active.prompt_hooks.borrow_mut() = Some(crate::prompt_hooks::PromptHooks::new(config));
        }
        if given.is_some() || !active.contract_started.get() {
            // A contract named on reattach is decided at the next prompt
            // against the one recorded, exactly as on a fresh load; a
            // reattach that names none withdraws a request still refused.
            *active.contract_request.borrow_mut() = given;
            active.contract_started.set(false);
        }
        let previous_mcp = active.mcp.install(mcp).await;
        mode.apply(active);
        if let Some(mut previous) = previous_mcp {
            previous.runtime.retire(&Waiters::new(), &state.host.tracer);
            previous
                .runtime
                .close(
                    &NoLegacyUrlWaiters,
                    PostSeams {
                        http: state.host.platform.http(),
                        clock: state.host.clock.as_ref(),
                        timer: state.host.timer.as_ref(),
                    },
                )
                .await;
        }
        self.enable_subagent_host(state).await;

        let session_id = active.session_id.as_str().to_owned();
        let mut sources = SavedOutputSources::new();
        if kind.replays_history() {
            sources = send_active_history_updates(state, &session_id)?;
        }
        // A journaled session keeps its open turn only in the journal.
        let open_turn = active
            .journal
            .state()
            .await
            .and_then(|held| held.open_turn().map(|open| open.resume_checkpoint()));
        let checkpoint = match open_turn {
            Some(open) => Some(open),
            None => active
                .log
                .lock()
                .await
                .as_ref()
                .and_then(|writable| writable.state().recovery_checkpoint.clone()),
        };
        send_pending_recovery_update(state, &session_id, checkpoint.as_ref(), &mut sources)?;
        send_active_session_info_update(state).await?;
        finish_version_two_restore(state, &session_id, kind)?;
        let model = active.settings().model.clone();
        write_load_session_response(state, msg, &model, true, self).await
    }

    /// `handleListSessions`: the sessions of this workspace there is something
    /// to resume in, newest first, the same ones the resume picker offers.
    async fn handle_list_sessions<Transport>(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let workspace_root = state.connection.borrow().workspace_root.clone();
        let Some(workspace_root) = workspace_root else {
            return write_session_list(state, msg, &[]);
        };
        let Ok(store) = self.open_store(&state.host, &workspace_root, OpenMode::ReadOnly).await else {
            return write_session_list(state, msg, &[]);
        };
        let summaries = listing::list_for_workspace(&store, &state.host.session_host()).await;
        let sessions: Vec<SessionSummary> = summaries
            .iter()
            .filter(|summary| summary.has_resumable_content())
            .map(|summary| SessionSummary {
                session_id: summary.id.as_str().to_owned(),
                cwd: workspace_root.as_path().to_string_lossy().into_owned(),
                updated_at: format_iso8601(summary.updated_at_ms.as_millis()),
            })
            .collect();
        write_session_list(state, msg, &sessions)
    }

    /// `mcp_servers.prepare` under this backend's seams, with the runtime's
    /// legacy URL completions routed to the client.
    ///
    /// # Errors
    ///
    /// Returns the line the client is shown when a required server did not
    /// start.
    async fn prepare_mcp<Transport>(
        &self,
        state: &ServerState<Transport>,
        configs: Vec<trogonai_harness_mcp::contract::ServerConfig>,
    ) -> Result<Option<LiveMcp>, String> {
        if configs.is_empty() {
            return Ok(None);
        }
        let elicitation = state.connection.borrow().client_elicitation;
        let host = &state.host;
        let lifecycle = CredentialLifecycle {
            authorizer: &self.mcp.session.authorizer,
            store: &self.mcp.session.credentials,
            waiters: &NoLegacyUrlWaiters,
            cancel: &host.cancel,
            budget: self.mcp.session.credential_budget,
        };
        let run = DiscoveryRun {
            attach: self.mcp.attach.as_ref(),
            seams: PostSeams {
                http: self.mcp.http.as_ref(),
                clock: host.clock.as_ref(),
                timer: host.timer.as_ref(),
            },
            lifecycle: &lifecycle,
            access: Access::Unrestricted,
            runtime_generation: 0,
            waiters: &NoLegacyUrlWaiters,
            environment: host.environment.as_ref(),
            app_version: &self.mcp.session.app_version,
            limits: &self.mcp.session.limits,
            reserved: self.mcp.reserved.as_ref(),
            diagnostic: self.mcp.diagnostic.as_ref(),
            reader: &CONNECTION_OPEN,
            tracer: &host.tracer,
        };
        let prepared = match mcp_servers::prepare(configs, elicitation, run).await {
            Preparation::Ready(prepared) => prepared,
            Preparation::Failed(message) => return Err(message),
        };
        let Some(PreparedRuntime {
            mut runtime,
            subscriptions,
        }) = prepared
        else {
            return Ok(None);
        };
        runtime.set_legacy_url_completion_sink(Some(Box::new(LegacyUrlSink::new(
            Rc::clone(&state.legacy_urls),
            state.writer.clone(),
        ))));
        Ok(Some(LiveMcp::new(runtime, subscriptions)))
    }

    /// `session_store.Store.init` / `initFromHome`: the profile's session
    /// store for `workspace_root`.
    async fn open_store(
        &self,
        host: &ServerHost,
        workspace_root: &WorkspaceRoot,
        mode: OpenMode,
    ) -> Result<SessionStore, StoreUnavailableError> {
        let home = host.home.as_ref().ok_or(StoreUnavailableError::NoHome)?;
        let workspace_root = SessionWorkspaceRoot::new(&workspace_root.as_path().to_string_lossy())
            .ok_or(StoreUnavailableError::Workspace)?;
        let root = SessionsRoot::from_profile(home.store.handle().as_ref(), &home.profile(), mode).await?;
        Ok(SessionStore::new(root, workspace_root, Arc::clone(&self.settings)))
    }

    /// Opens the configured journal for the new session `session_id`, or
    /// `None` when no journal is configured.
    ///
    /// A new session's journal has nothing in it yet; one that does belongs
    /// to something else and is refused.
    async fn open_journal(
        &self,
        host: &ServerHost,
        session_id: &SessionId,
    ) -> Result<Option<OpenedJournal>, JournalError> {
        let Some(opened) = self.open_session_journal(host, session_id).await? else {
            return Ok(None);
        };
        if opened.held != JournalState::default() {
            return Err(JournalError::Invalid);
        }
        Ok(Some(opened))
    }

    /// Opens the configured journal for `session_id` with what it holds, or
    /// `None` when no journal is configured.
    async fn open_session_journal(
        &self,
        host: &ServerHost,
        session_id: &SessionId,
    ) -> Result<Option<OpenedJournal>, JournalError> {
        let Some(store) = &self.journal else {
            return Ok(None);
        };
        let id = JournalId::new(session_id.as_str()).map_err(|_| JournalError::Invalid)?;
        let journal = SessionJournal::default();
        let held = journal.open(Arc::clone(store), id).await?;
        journal.scope_inputs(
            generate_session_id(host.clock.as_ref(), host.entropy.as_ref())
                .as_str()
                .to_owned(),
        );
        Ok(Some(OpenedJournal { journal, held }))
    }

    /// `activateSession`: lets the previous session go and installs this one.
    ///
    /// # Errors
    ///
    /// Hands the store and the session back when the previous session's state
    /// could not be written, so the caller can discard what it just started.
    async fn activate_session<Transport>(
        &self,
        state: &mut ServerState<Transport>,
        store: SessionStore,
        facts: &ConnectionFacts,
        activation: SessionActivation,
    ) -> Result<(), Box<Unactivated>> {
        if let Err(error) = state.release_active_session().await {
            trace_log!(
                state.host.tracer,
                TRACE_SCOPE,
                "session activation blocked by previous session err={}",
                flush_error_name(&error)
            );
            return Err(Box::new(Unactivated {
                store,
                writable: activation.writable,
            }));
        }
        if let Some(workspace) = activation.workspace {
            workspace.commit(&mut state.connection.borrow_mut(), &state.host.tracer);
        }
        let store = Rc::new(store);
        let settings = {
            let connection = state.connection.borrow();
            session_settings(
                &connection,
                facts,
                activation.mode,
                activation.model,
                activation.fast_mode,
                activation.effort,
            )
        };
        let mut settings = settings;
        settings.service_tier.persisted = activation.writable.state().preferences.service_tier;
        let mut active = ActiveSessionState::native(
            activation.session_id,
            Rc::clone(&store),
            SessionLog::writable(activation.writable),
            settings,
            activation.runtime,
            Rc::clone(&self.mcp.session),
            Rc::new(NoCommitter),
        );
        active.language = state.open_session_language();
        *active.contract_request.borrow_mut() = state.staged_contract.take();
        *active.prompt_hooks.borrow_mut() = state
            .staged_prompt_hooks
            .take()
            .map(crate::prompt_hooks::PromptHooks::new);
        *active.client_system_prompt.borrow_mut() = activation.client_system_prompt;
        *active.tool_identity_record.borrow_mut() = activation.tool_identity_record;
        if let Some(opened) = activation.journal {
            // A journaled session keeps its open turn only in the journal.
            if let Some(open) = opened.held.open_turn() {
                active.remember_open_turn(open.resume_checkpoint());
            }
            active.journal = opened.journal;
            active.restore_journal_progress(&opened.held);
        }
        active.mcp.install(activation.mcp).await;
        state.active_session = Some(active.clone());
        self.enable_subagent_host(state).await;
        migrate_legacy_background(state, &active).await;
        Ok(())
    }

    /// `enableSubagentHost`: opens the store the active session's subagents
    /// are kept in, once the session has a log to keep them beside.
    async fn enable_subagent_host<Transport>(&self, state: &mut ServerState<Transport>) {
        state.disable_subagent_host();
        let Some(active) = state.active_session.clone() else {
            return;
        };
        if !active.log.is_writable() {
            return;
        }
        let workspace_root = active.settings().workspace_root.clone();
        match self.open_store(&state.host, &workspace_root, OpenMode::Writable).await {
            Ok(store) => state.connection.borrow_mut().subagent_store = Some(store),
            Err(error) => trace_log!(
                state.host.tracer,
                TRACE_SCOPE,
                "subagent host store unavailable session={} err={}",
                active.session_id.as_str(),
                error
            ),
        }
    }
}

/// `handleCloseSession`: closes the active session the client names.
pub(crate) async fn handle_close_session<Transport>(
    state: &mut ServerState<Transport>,
    msg: &Message,
) -> Result<(), SessionBackendError> {
    let requested_id = match required_session_id(msg.params.as_ref()) {
        Ok(id) => id.to_owned(),
        Err(error) => return invalid_params(state, msg, error.to_string()),
    };
    let is_active = state
        .active_session
        .as_ref()
        .is_some_and(|active| same_session_id(active.session_id.as_str(), &requested_id));
    if !is_active {
        return invalid_params(state, msg, "Session is not active");
    }
    if let Err(error) = state.cancel_and_reap_active_prompt().await {
        return Err(SessionBackendError::Write(error));
    }
    if let Err(error) = state.close_active_session().await {
        trace_log!(
            state.host.tracer,
            "session",
            "failed to flush ACP session state during close session_id={} err={}",
            requested_id,
            flush_error_name(&error)
        );
        return internal(state, msg, "Failed to close session cleanly");
    }
    write_response(state, msg, &Value::Object(serde_json::Map::new()))
}

/// A session that has nothing filed costs nothing, so this runs on every
/// activation rather than being gated on a version.
async fn migrate_legacy_background<Transport>(state: &mut ServerState<Transport>, active: &ActiveSessionState) {
    let host = Rc::clone(&state.host);
    let mut log = active.log.lock().await;
    let Some(writable) = log.as_mut() else {
        return;
    };
    let session_id = writable.active_id().to_owned();
    let capability = match writable.child_capability() {
        Ok(capability) => capability,
        Err(error) => {
            trace_log!(
                host.tracer,
                "session",
                "legacy process migration unavailable session={} err={}",
                session_id,
                error
            );
            return;
        }
    };
    if let Err(error) = legacy_background_migration::migrate(
        capability,
        &*state.cfg.background_process_provider,
        host.clock.as_ref(),
        host.timer.as_ref(),
        &host.cancel,
        &host.tracer,
    )
    .await
    {
        trace_log!(
            host.tracer,
            "session",
            "legacy process migration deferred session={} err={}",
            session_id,
            error
        );
    }
}

/// Whether `error` says nothing is stored under the session's name.
///
/// Narrower than [`LoadFailure::NotFound`], which also answers errors it does
/// not recognize: only a session this host never kept may be rebuilt from its
/// journal, or a second local record would start beside the first.
fn stored_nothing(error: &ExternalPromptError) -> bool {
    matches!(
        error,
        ExternalPromptError::Resume(
            WritableResumeError::Open(SessionOpenError::NotFound)
                | WritableResumeError::Resume(SessionResumeError::Open(SessionOpenError::NotFound)),
        )
    )
}

/// What `handleLoadFailure` tells the client, by the error it was handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadFailure {
    /// The workspace rebind may or may not have been written: the
    /// connection ends so nothing builds on the doubt.
    RebindIndeterminate,
    RebindFailed,
    Busy,
    InvalidSessionId,
    OneOffNotResumable,
    Unloadable,
    NotFound,
}

impl LoadFailure {
    fn of(error: &ExternalPromptError) -> Self {
        match error {
            ExternalPromptError::OneOffSessionNotResumable => Self::OneOffNotResumable,
            ExternalPromptError::Resume(WritableResumeError::Commit(CommitError::Indeterminate)) => {
                Self::RebindIndeterminate
            }
            ExternalPromptError::Resume(WritableResumeError::RebindFailed) => Self::RebindFailed,
            ExternalPromptError::Resume(
                WritableResumeError::Resume(SessionResumeError::Lock(SessionLockError::Busy))
                | WritableResumeError::Barrier(SessionLockError::Busy)
                | WritableResumeError::Migration(MigrationError::Lock(SessionLockError::Busy))
                | WritableResumeError::Commit(CommitError::Lock(SessionLockError::Busy)),
            ) => Self::Busy,
            ExternalPromptError::Resume(
                WritableResumeError::Format(_)
                | WritableResumeError::Migration(
                    MigrationError::TooLarge | MigrationError::Invalid(_) | MigrationError::CleanupPending,
                )
                | WritableResumeError::AuthorityBoundaryUnavailable
                | WritableResumeError::IntentCleanupPending
                | WritableResumeError::Authority(
                    AuthorityError::BoundaryUnavailable
                    | AuthorityError::IntentCleanupPending
                    | AuthorityError::PathUnsafe
                    | AuthorityError::MigrationTooLarge,
                )
                | WritableResumeError::Open(SessionOpenError::PathUnsafe)
                | WritableResumeError::Children(ChildStoreError::PathUnsafe),
            )
            | ExternalPromptError::Record(LoadError::Invalid | LoadError::UnsupportedSchema(_) | LoadError::TooLarge)
            | ExternalPromptError::Control(
                SubagentControlError::Candidate(CandidateError::UnsupportedSchema | CandidateError::LegacyTooLarge)
                | SubagentControlError::Open(SessionOpenError::PathUnsafe)
                | SubagentControlError::ChildStore(ChildStoreError::PathUnsafe),
            ) => Self::Unloadable,
            _ => Self::NotFound,
        }
    }

    fn write<Transport>(self, state: &mut ServerState<Transport>, msg: &Message) -> Result<(), SessionBackendError> {
        match self {
            Self::RebindIndeterminate => {
                internal(state, msg, "Failed to commit session workspace rebind")?;
                state.terminate_connection = true;
                Ok(())
            }
            Self::RebindFailed => internal(state, msg, "Failed to persist session workspace rebind"),
            Self::Busy => internal(state, msg, "Session is busy"),
            Self::InvalidSessionId => invalid_params(state, msg, "Invalid session ID"),
            Self::OneOffNotResumable => {
                invalid_params(state, msg, "One-off child sessions cannot accept additional prompts")
            }
            Self::Unloadable => internal(state, msg, "Session could not be loaded"),
            Self::NotFound => invalid_params(state, msg, "Session not found"),
        }
    }
}

/// Why a loaded session could not be joined to its journal.
#[derive(Debug, Error)]
enum JournalRestoreError {
    /// The journal and the local record disagree.
    #[error("the journal disagrees with the saved session: {0}")]
    Disagrees(JournalError),
    /// The local record could not be started or brought up to the journal.
    #[error("the saved session could not be brought up to its journal: {0}")]
    Local(String),
}

/// A session's journal, and what it held when opened.
struct OpenedJournal {
    journal: SessionJournal,
    held: JournalState,
}

/// Joins a loaded session to its journal, writing back the turns the local
/// record is missing. `None` when no journal is configured or the session
/// was never journaled.
///
/// # Errors
///
/// Fails when the two records disagree or the local one cannot be written;
/// see [`journal`] for the rule.
async fn reconcile_journal(
    host: &ServerHost,
    writable: &mut NativeWritableSession,
    opened: Option<OpenedJournal>,
) -> Result<Option<OpenedJournal>, JournalRestoreError> {
    let Some(opened) = opened else {
        return Ok(None);
    };
    match journal::standing(&opened.held, writable.state()).map_err(JournalRestoreError::Disagrees)? {
        journal::Standing::NeverJournaled => {
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "session journal empty, session stays unjournaled session={}",
                writable.state().id.as_str()
            );
            Ok(None)
        }
        journal::Standing::Current => Ok(Some(opened)),
        journal::Standing::LocalBehind => {
            write_back_journal(host, writable, &opened.held).await?;
            Ok(Some(opened))
        }
    }
}

/// Starts a local record for `session_id` from its journal, for a session
/// another host ran.
///
/// # Errors
///
/// Fails when the local record cannot be started or written.
async fn session_from_journal(
    host: &ServerHost,
    store: &SessionStore,
    facts: &ConnectionFacts,
    session_id: &SessionId,
    journaled: &JournalState,
) -> Result<NativeWritableSession, JournalRestoreError> {
    let mut fresh = fresh_acp_state(host, store.workspace_root().clone(), facts)
        .ok_or_else(|| JournalRestoreError::Local("no clock reading".to_owned()))?;
    fresh.id = session_id.clone();
    let initial =
        journal::record_from_journal(fresh, journaled).ok_or(JournalRestoreError::Disagrees(JournalError::Invalid))?;
    let started = start_writable_session(
        store,
        initial,
        &host.log_options,
        held_commit_wait(host),
        &host.session_host(),
    )
    .await
    .map_err(|error| JournalRestoreError::Local(error.to_string()))?;
    Ok(NativeWritableSession::from_conversation(started))
}

/// Replaces the local record's history with the journal's.
async fn write_back_journal(
    host: &ServerHost,
    writable: &mut NativeWritableSession,
    journaled: &JournalState,
) -> Result<(), JournalRestoreError> {
    let mut record = journal::record_from_journal(writable.state().clone(), journaled)
        .ok_or(JournalRestoreError::Disagrees(JournalError::Invalid))?;
    if let Some(now) = now(host) {
        record.updated_at = now;
    }
    writable
        .commit_state_replacement(
            record,
            trogonai_harness_session::event_log::ReplacementReason::Recovery,
            FailedTailDisposition::RetryExpectedTail,
            &host.log_options,
            &host.session_host(),
        )
        .await
        .map_err(|error| JournalRestoreError::Local(error.to_string()))?;
    Ok(())
}

fn journal_restore_failed<Transport>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    session_id: &SessionId,
    error: &JournalRestoreError,
) -> Result<(), SessionBackendError> {
    trace_log!(
        state.host.tracer,
        TRACE_SCOPE,
        "session operation=load outcome=failed session={} error={error}",
        session_id.as_str()
    );
    let message = match error {
        JournalRestoreError::Disagrees(_) => "Session journal disagrees with the saved session",
        JournalRestoreError::Local(_) => "Session could not be restored from its journal",
    };
    internal(state, msg, message)
}

/// `handleLoadFailure`.
fn handle_load_failure<Transport>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    error: &ExternalPromptError,
) -> Result<(), SessionBackendError> {
    trace_log!(
        state.host.tracer,
        TRACE_SCOPE,
        "session operation=load outcome=failed error={}",
        error
    );
    LoadFailure::of(error).write(state, msg)
}

/// `freshAcpState`: a session that has said nothing yet, under the
/// connection's model and workspace.
pub(crate) fn fresh_acp_state(
    host: &ServerHost,
    workspace_root: SessionWorkspaceRoot,
    facts: &ConnectionFacts,
) -> Option<DurableSessionState> {
    let now = now(host)?;
    let id = generate_session_id(host.clock.as_ref(), host.entropy.as_ref());
    Some(DurableSessionState::new(
        id,
        workspace_root,
        now,
        DurableSessionPreferences {
            // The session keeps the provider it starts on, so resuming it
            // under other settings does not send it somewhere else. A host
            // that supplies the stream itself has no provider to keep.
            provider: facts.session_provider.map(Box::new),
            service_tier: facts.service_tier.persisted,
            model: facts.configured_model.clone(),
            effort: facts.effort.clone(),
            fast_mode: facts.fast_mode,
        },
    ))
}

/// New, loaded and resumed sessions use the resolved startup permission policy.
/// The selection is validated before session side effects and couples the
/// reported identifier to enforcement. Session-local selections do not persist;
/// a durable permission preference remains owned by startup's host storage.
pub(crate) fn session_settings(
    connection: &Connection,
    facts: &ConnectionFacts,
    mode: SessionModeSelection,
    model: ModelId,
    fast_mode: bool,
    effort: ReasoningEffort,
) -> SessionSettings {
    SessionSettings {
        provider: connection.provider,
        service_tier: connection.service_tier,
        model,
        mode: mode.id,
        workspace_root: facts.workspace_root.clone(),
        authorization: facts.authorization.clone(),
        api_key: facts.api_key.clone(),
        credential_source: connection.credential_source,
        credential_refresh_after_ms: connection.credential_refresh_after_ms,
        account_id: connection.account_id.clone(),
        agent_step_limit: connection.agent_step_limit,
        subagent_step_limit: connection.subagent_step_limit,
        turn_tokens: connection.turn_tokens,
        max_tool_result_bytes: connection.max_tool_result_bytes,
        fast_mode,
        provider_routing: connection.provider_routing.clone(),
        effort,
        first_call_tool_choice: connection.first_call_tool_choice.clone(),
        permission_mode: mode.permission,
        permission_rules: connection.permission_rules.clone(),
        session_grants: trogonai_harness_permissions::grant::SessionGrants::new(),
    }
}

pub(crate) fn connection_facts<Transport>(state: &ServerState<Transport>) -> Option<ConnectionFacts> {
    let connection = state.connection.borrow();
    let authorization = connection
        .api_key
        .clone()
        .map(trogonai_harness_types::ProviderAuthorization::Direct)
        .or_else(|| {
            state
                .cfg
                .stream_provider
                .as_ref()
                .map(|_| trogonai_harness_types::ProviderAuthorization::HostManaged)
        })?;
    Some(ConnectionFacts {
        workspace_root: connection.workspace_root.clone()?,
        authorization,
        api_key: connection.api_key.clone(),
        selected_model: connection.selected_model.clone()?,
        configured_model: connection.configured_model.clone()?,
        process_model_override: connection.process_model_override,
        // No key means the host authorizes the stream itself.
        session_provider: connection.api_key.as_ref().map(|_| connection.provider),
        service_tier: connection.service_tier,
        fast_mode: connection.fast_mode,
        effort: connection.effort.clone(),
    })
}

/// [`connection_facts`], with the workspace a client's `cwd` staged standing
/// in for the one the connection holds.
fn connection_facts_within<Transport>(
    state: &ServerState<Transport>,
    workspace: Option<&Binding>,
) -> Option<ConnectionFacts> {
    let mut facts = connection_facts(state)?;
    if let Some(workspace) = workspace {
        facts.workspace_root = workspace.root().clone();
    }
    Some(facts)
}

pub(crate) fn default_mode(registry: &Modes) -> ModeId {
    registry.default_mode().cloned().unwrap_or_else(default_mode_id)
}

fn held_commit_wait(host: &ServerHost) -> HeldCommitWait {
    HeldCommitWait {
        within: HELD_COMMIT_WAIT,
        clock: Arc::clone(&host.clock),
        timer: Arc::clone(&host.timer),
        cancel: host.cancel.clone(),
    }
}

pub(crate) fn now(host: &ServerHost) -> Option<UnixMillis> {
    UnixMillis::from_system_time(host.clock.now())
}

pub(crate) fn flush_error_name(error: &FlushError) -> String {
    format!("{error:?}")
}

/// `sendActiveSessionUsageUpdate` for a turn that only holds [`PromptHandles`].
pub(crate) fn send_active_session_usage_update_for_handles<Transport>(
    handles: &PromptHandles<Transport>,
) -> Result<(), SessionBackendError> {
    send_active_session_usage_update_for_session(&handles.connection, &handles.writer, &handles.session)
}

fn send_active_session_usage_update_for_session(
    connection: &Rc<RefCell<Connection>>,
    writer: &SharedWriter,
    active: &ActiveSessionState,
) -> Result<(), SessionBackendError> {
    let Some(used) = active.context_used.get().reported() else {
        return Ok(());
    };
    let (provider, model) = {
        let settings = active.settings();
        (settings.provider, settings.model.clone())
    };
    let capabilities = connection.borrow().available_capabilities(provider, &model);
    let Some(context_window) = capabilities.context_window().map(std::num::NonZero::get) else {
        return Ok(());
    };
    let version = connection.borrow().protocol_version;
    send_session_notification(
        writer,
        version,
        active.session_id.as_str(),
        &Update::Usage {
            used,
            size: u64::from(context_window),
        },
    )
}

pub(crate) async fn reconcile_session_speed<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    backend: &dyn SessionBackend<Transport>,
) -> Result<Option<trogonai_harness_types::service_tier::PremiumLatencyCapability>, SessionBackendError> {
    let Some(active) = state.active_session.clone() else {
        return Ok(Some(
            trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        ));
    };
    let previous = crate::sessions::SessionSpeedSelection::current(&active.settings());
    let settings = active.settings().clone();
    let capabilities = state
        .connection
        .borrow()
        .available_capabilities(settings.provider, &settings.model);
    let premium = crate::server::premium_latency_capability_for(
        state,
        settings.provider,
        &settings.model,
        &settings.provider_routing,
    )
    .await;
    let speed = previous.supported(&capabilities, settings.provider).admitted(premium);
    if speed != previous
        && let Err(error) = backend.commit_speed(&active, &state.host, speed).await
    {
        internal(state, msg, "Failed to persist session speed")?;
        if error.terminates_connection() {
            state.terminate_connection = true;
        }
        return Ok(None);
    }
    if speed != previous {
        state.connection.borrow_mut().service_tier.process_override = speed.service_tier().process_override;
    }
    Ok(Some(premium))
}

/// `writeNewSessionResponse`, followed by the commands the client may offer.
pub(crate) async fn write_new_session_response<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    session_id: &SessionId,
    include_provider: bool,
    backend: &dyn SessionBackend<Transport>,
) -> Result<(), SessionBackendError> {
    let Some(premium) = reconcile_session_speed(state, msg, backend).await? else {
        return Ok(());
    };
    let model = state
        .active_session
        .as_ref()
        .map(|active| active.settings().model.clone());
    let current_mode = state
        .active_session
        .as_ref()
        .map(|active| active.settings().mode.clone())
        .unwrap_or_else(|| default_mode(&state.cfg.mode_registry));
    let mut response = session_setup_response(
        state,
        Some(session_id.as_str()),
        model.as_ref().map_or("", ModelId::as_str),
        &current_mode,
        include_provider,
        premium,
    );
    acknowledge_hooks(state, &mut response);
    write_response(state, msg, &response)?;
    send_available_commands(state, session_id.as_str())
}

/// `writeLoadSessionResponse`.
pub(crate) async fn write_load_session_response<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    model: &ModelId,
    include_provider: bool,
    backend: &dyn SessionBackend<Transport>,
) -> Result<(), SessionBackendError> {
    let Some(premium) = reconcile_session_speed(state, msg, backend).await? else {
        return Ok(());
    };
    let current_mode = state
        .active_session
        .as_ref()
        .map(|active| active.settings().mode.clone())
        .unwrap_or_else(|| default_mode(&state.cfg.mode_registry));
    let mut response = session_setup_response(state, None, model.as_str(), &current_mode, include_provider, premium);
    acknowledge_hooks(state, &mut response);
    write_response(state, msg, &response)
}

/// The `_meta` value that acknowledges the hook options on a session response.
#[derive(Serialize)]
struct HooksMeta {
    trogonai: HooksMetaTrogonai,
}

/// The `trogonai` member of [`HooksMeta`].
#[derive(Serialize)]
struct HooksMetaTrogonai {
    hooks: Value,
}

fn acknowledge_hooks<Transport>(state: &mut ServerState<Transport>, response: &mut Value) {
    if let Some(options) = state.hooks.commit() {
        response["_meta"] = serde_json::to_value(HooksMeta {
            trogonai: HooksMetaTrogonai {
                hooks: options.acknowledgement(),
            },
        })
        .unwrap_or_default();
    }
}

pub(crate) fn config_options<Transport>(
    state: &ServerState<Transport>,
    model: &str,
    current_mode: &ModeId,
    include_provider: bool,
    premium: trogonai_harness_types::service_tier::PremiumLatencyCapability,
) -> Vec<ConfigOption> {
    let connection = state.connection.borrow();
    let current_provider = state
        .active_session
        .as_ref()
        .map(|active| active.settings().provider)
        .unwrap_or(connection.provider);
    let mut options = Vec::new();
    if include_provider {
        options.push(crate::sessions::provider_config_option(
            current_provider,
            &connection.configured_providers,
        ));
    }
    // A configured provider offers the models its own definition describes,
    // which includes every model the provider said it serves. The gateway
    // catalog says nothing about them.
    let configured =
        trogonai_harness_agent::configured_route::bundle(current_provider, &connection.configured_providers);
    let configured_catalog = configured.as_ref().map(|bundle| bundle.described_catalog());
    options.push(model_config_option(
        model,
        match &configured_catalog {
            Some(catalog) => Some(catalog.as_slice()),
            None => connection.capability_resolver.entries(),
        },
    ));
    options.push(mode_config_option(&state.cfg.mode_registry, current_mode.as_str()));
    if let Some(active) = state.active_session.as_ref() {
        // The same answer `Connection::available_capabilities` gives, from
        // the bundle already built for the model list.
        let capabilities = {
            let settings = active.settings();
            match &configured {
                Some(bundle) => bundle.lookup_capabilities(settings.model.as_str()),
                None => connection.capability_resolver.available(&settings.model),
            }
        };
        if let Some(option) = crate::sessions::fast_config_option(&capabilities, active.settings().fast_mode) {
            options.push(option);
        }
        if let Some(option) =
            crate::sessions::premium_config_option(premium, active.settings().service_tier.effective())
        {
            options.push(option);
        }
        if let Some(config) = crate::sessions::effort_config_state(&capabilities, &active.settings().effort) {
            options.push(crate::sessions::effort_config_option(&config.efforts, &config.current));
        }
    }
    options
}

/// `sendAvailableCommands`.
fn send_available_commands<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
) -> Result<(), SessionBackendError> {
    send_update(
        state,
        session_id,
        &Update::AvailableCommands {
            commands: SLASH_COMMANDS,
        },
    )
}

/// `sendActiveHistoryUpdates`: every turn the active session already has,
/// replayed as the chunks the client would have seen live.
///
/// Answers the saved outputs the replayed calls produced, so a recovery that
/// follows names its reads after the same sources.
pub(crate) fn send_active_history_updates<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
) -> Result<SavedOutputSources, SessionBackendError> {
    let mut sources = SavedOutputSources::new();
    let Some(active) = state.active_session.as_ref() else {
        return Ok(sources);
    };
    let history = active.runtime.borrow().snapshot_history();
    for turn in &history {
        send_history_turn_as_updates(state, session_id, turn, &mut sources)?;
    }
    Ok(sources)
}

/// `sendActiveSessionInfoUpdate`: the title and last-updated time of the
/// session that is open.
pub(crate) async fn send_active_session_info_update<Transport>(
    state: &ServerState<Transport>,
) -> Result<(), SessionBackendError> {
    let Some(active) = state.active_session.as_ref() else {
        return Ok(());
    };
    let version = state.connection.borrow().protocol_version;
    send_active_session_info_update_for_session(&state.writer, version, &state.host, active).await
}

/// `sendActiveSessionInfoUpdate` for a turn that only holds [`PromptHandles`].
pub(crate) async fn send_active_session_info_update_for_handles<Transport>(
    handles: &PromptHandles<Transport>,
) -> Result<(), SessionBackendError> {
    let version = handles.connection.borrow().protocol_version;
    send_active_session_info_update_for_session(&handles.writer, version, &handles.host, &handles.session).await
}

async fn send_active_session_info_update_for_session(
    writer: &SharedWriter,
    version: ProtocolVersion,
    host: &ServerHost,
    active: &ActiveSessionState,
) -> Result<(), SessionBackendError> {
    let history = active.runtime.borrow().snapshot_history();
    let mut metadata = DisplayMetadata::derive_from_history(&history);
    if let Some(writable) = active.log.lock().await.as_ref() {
        if let Ok(sidecar) = DisplayMetadata::read_sidecar_or_fallback(writable.store()).await
            && sidecar.is_present()
        {
            metadata = sidecar;
        }
    } else if let Some(wasm) = active.wasm.borrow().as_ref() {
        let updated_at = format_iso8601(wasm.state.updated_at.as_millis().max(0));
        send_session_notification(
            writer,
            version,
            active.session_id.as_str(),
            &Update::SessionInfo {
                title: metadata.title(),
                updated_at: &updated_at,
            },
        )?;
        return Ok(());
    }
    let updated_at_ms = if let Some(writable) = active.log.lock().await.as_ref() {
        writable.state().updated_at.as_millis()
    } else {
        now(host).map_or(0, UnixMillis::as_millis)
    };
    let updated_at = format_iso8601(updated_at_ms.max(0));
    send_session_notification(
        writer,
        version,
        active.session_id.as_str(),
        &Update::SessionInfo {
            title: metadata.title(),
            updated_at: &updated_at,
        },
    )
}

/// `sendUserHistoryTurn`: one user turn, as text and image chunks.
pub(crate) fn send_user_history_turn<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
    user: &UserTurn,
) -> Result<(), SessionBackendError> {
    let message_id = replayed_message_id(state, user);
    if !user.text.is_empty() {
        send_user_history_chunk(state, session_id, &message_id, user.text.as_str())?;
    }
    for attachment in &user.images {
        trace_log!(
            state.host.tracer,
            "acp",
            "image history replay omitted id={} err=not_wired",
            attachment.id
        );
        let notice = format!("Image #{} unavailable", attachment.id);
        send_user_history_chunk(state, session_id, &message_id, &notice)?;
    }
    Ok(())
}

/// What a version 2 client is owed after a restore and before its response:
/// `replay_complete` when the resume asked for a replay, even an empty one,
/// then the session's current state, which is idle because restoring ended
/// any turn that was running. Version 1 has neither.
pub(crate) fn finish_version_two_restore<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
    kind: RestoreKind,
) -> Result<(), SessionBackendError> {
    if state.connection.borrow().protocol_version != ProtocolVersion::V2 {
        return Ok(());
    }
    let send = |update_json: &str| -> Result<(), SessionBackendError> {
        let params: Value = serde_json::from_str(&crate::wire::v2::session_update(session_id, update_json))
            .map_err(|error| SessionBackendError::Write(error.to_string()))?;
        state
            .writer
            .lock()
            .write_notification("session/update", &params)
            .map_err(SessionBackendError::Write)
    };
    if kind.replays_history() {
        send(&crate::wire::v2::replay_complete())?;
    }
    send(&crate::wire::v2::state_update(crate::wire::v2::TurnState::Idle))
}

/// The id a replayed user message goes by: the one its client was told when
/// the message was accepted, when the turn kept it, and a fresh one for a
/// turn stored before ids were kept.
fn replayed_message_id<Transport>(state: &ServerState<Transport>, user: &UserTurn) -> String {
    user.message_id.as_ref().map_or_else(
        || generate_message_id(state.host.entropy.as_ref()),
        |id| id.as_str().to_owned(),
    )
}

/// `sendHistoryTurnAsUpdates`: one history turn, replayed as the chunks
/// the client would have seen live.
pub(crate) fn send_history_turn_as_updates<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
    turn: &HistoryTurn,
    sources: &mut SavedOutputSources,
) -> Result<(), SessionBackendError> {
    match turn {
        HistoryTurn::Assistant(turn) => send_user_history_turn(state, session_id, &turn.user)?,
        HistoryTurn::Interrupted(turn) => send_user_history_turn(state, session_id, &turn.user)?,
        HistoryTurn::CompactedSummary(_) => return Ok(()),
    }

    match turn {
        HistoryTurn::Assistant(turn) => {
            send_execution_history(state, session_id, &turn.execution, sources)?;
            send_agent_history_chunk(state, session_id, &turn.assistant)
        }
        HistoryTurn::Interrupted(turn) => {
            send_execution_history(state, session_id, &turn.execution, sources)?;
            if let Some(assistant) = turn.assistant.as_deref().filter(|text| !text.is_empty()) {
                send_agent_history_chunk(state, session_id, assistant)?;
            }
            let notice = interrupted_turn_notice(turn.terminal_reason);
            send_agent_history_chunk(state, session_id, &notice.body)
        }
        HistoryTurn::CompactedSummary(_) => Ok(()),
    }
}

/// `sendPendingRecoveryUpdate`: the turn a session stopped in the middle of,
/// and where its recovery stands.
fn send_pending_recovery_update<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
    checkpoint: Option<&RecoveryCheckpoint>,
    sources: &mut SavedOutputSources,
) -> Result<(), SessionBackendError> {
    let Some(recovery) = checkpoint else {
        return Ok(());
    };
    let user_message_id = replayed_message_id(state, &recovery.user);
    send_user_history_chunk(state, session_id, &user_message_id, &recovery.user.text)?;
    send_execution_history(state, session_id, &recovery.execution, sources)?;
    if let Some(source) = recovery.assistant_source.as_str().filter(|text| !text.is_empty()) {
        send_agent_history_chunk(state, session_id, source)?;
    }
    let attempts = recovery.attempts;
    let failed_attempt = attempts
        .consumed()
        .saturating_add(usize::from(attempts.outstanding_reservation()));
    let attempt = Attempt::new(saturating_u32(failed_attempt), saturating_u32(attempts.max().get()));
    let required_action = if matches!(recovery.tool_state, RecoveryToolState::Uncertain) {
        ModelRecoveryRequiredAction::InspectUncertainTool
    } else {
        ModelRecoveryRequiredAction::ContinueLater
    };
    let status = RouteRecoveryStatus::requiring(
        RouteRecoveryKind::TerminalProviderError(PausedRecovery {
            attempt,
            cause: recovery.cause,
            action: Some(recovery.action),
            diagnostic: Some(ModelFailureDiagnostic::for_cause(recovery.cause)),
        }),
        required_action,
    );
    send_update(
        state,
        session_id,
        &Update::ModelRecovery {
            status: Some(&status),
            durable: true,
        },
    )
}

fn saturating_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// `sendUserHistoryChunk`.
fn send_user_history_chunk<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
    message_id: &str,
    text: &str,
) -> Result<(), SessionBackendError> {
    send_update(state, session_id, &Update::UserMessageChunk { message_id, text })
}

/// `sendExecutionHistory`: what the turn did, when there is anything to say.
fn send_execution_history<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
    execution: &ExecutionMemory,
    sources: &mut SavedOutputSources,
) -> Result<(), SessionBackendError> {
    let frames = plan_execution_replay_with(state, &state.cfg, execution, sources);
    for frame in frames {
        match frame {
            ReplayFrame::AssistantText(text) => {
                send_agent_history_chunk(state, session_id, &text)?;
            }
            ReplayFrame::ToolCall(call) => send_history_tool_call(state, session_id, &call)?,
        }
    }
    Ok(())
}

/// `sendHistoryToolCall`.
fn send_history_tool_call<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
    call: &crate::execution_replay::ReplayToolCall,
) -> Result<(), SessionBackendError> {
    send_update(
        state,
        session_id,
        &Update::ToolCallAnnounced {
            tool_call_id: &call.id,
            name: &call.name,
            title: &call.title,
            kind: call.kind,
            status: ToolCallStatus::Pending,
            raw_input: call.raw_input.as_ref(),
            meta: &call.meta,
        },
    )?;
    if call.status == ToolCallStatus::Pending {
        return Ok(());
    }
    send_update(
        state,
        session_id,
        &Update::ToolCallChanged {
            tool_call_id: &call.id,
            status: call.status,
            content_text: call.content_text.as_deref(),
            command_result_json: None,
        },
    )
}

/// `sendAgentHistoryChunk`.
fn send_agent_history_chunk<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
    text: &str,
) -> Result<(), SessionBackendError> {
    let message_id = generate_message_id(state.host.entropy.as_ref());
    send_update(
        state,
        session_id,
        &Update::AgentMessageChunk {
            message_id: &message_id,
            text,
        },
    )
}

fn send_update<Transport>(
    state: &ServerState<Transport>,
    session_id: &str,
    update: &Update<'_>,
) -> Result<(), SessionBackendError> {
    let version = state.connection.borrow().protocol_version;
    send_session_notification(&state.writer, version, session_id, update)
}

fn send_session_notification(
    writer: &SharedWriter,
    version: ProtocolVersion,
    session_id: &str,
    update: &Update<'_>,
) -> Result<(), SessionBackendError> {
    let params: Value = serde_json::from_str(&wire::session_update(version, session_id, update))
        .map_err(|error| SessionBackendError::Write(error.to_string()))?;
    writer
        .lock()
        .write_notification("session/update", &params)
        .map_err(SessionBackendError::Write)
}

/// What a client is told when `session_id` is opened or restored, in the
/// revision the connection settled on.
fn session_setup_response<Transport>(
    state: &ServerState<Transport>,
    session_id: Option<&str>,
    model: &str,
    current_mode: &ModeId,
    include_provider: bool,
    premium: trogonai_harness_types::service_tier::PremiumLatencyCapability,
) -> Value {
    let version = state.connection.borrow().protocol_version;
    wire::session_setup_response(
        version,
        &SessionSetup {
            session_id,
            config_options: &config_options(state, model, current_mode, include_provider, premium),
            current_mode: current_mode.as_str(),
            modes: &mode_summaries(&state.cfg.mode_registry),
            commands: SLASH_COMMANDS,
        },
    )
}

/// Answers `session/list` with `sessions`, in the revision the connection
/// settled on.
pub(crate) fn write_session_list<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
    sessions: &[SessionSummary],
) -> Result<(), SessionBackendError> {
    let version = state.connection.borrow().protocol_version;
    write_response(state, msg, &wire::session_list_response(version, sessions))
}

pub(crate) fn write_response<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
    result: &Value,
) -> Result<(), SessionBackendError> {
    state
        .writer
        .lock()
        .write_response(msg.id.as_ref(), result)
        .map_err(SessionBackendError::Write)
}

pub(crate) fn write_error<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
    code: i64,
    message: impl Into<String>,
) -> Result<(), SessionBackendError> {
    let error = RpcError::new(code, message);
    state
        .writer
        .lock()
        .write_error(msg.id.as_ref(), &error)
        .map_err(SessionBackendError::Write)
}

pub(crate) fn unsupported_capability<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
    message: impl Into<String>,
    rejection: crate::jsonrpc::CapabilityRejection,
) -> Result<(), SessionBackendError> {
    state
        .writer
        .lock()
        .write_error(msg.id.as_ref(), &RpcError::unsupported(message, rejection))
        .map_err(SessionBackendError::Write)
}

pub(crate) fn invalid_params<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
    message: impl Into<String>,
) -> Result<(), SessionBackendError> {
    write_error(state, msg, error_code::INVALID_PARAMS, message)
}

pub(crate) fn internal<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
    message: impl Into<String>,
) -> Result<(), SessionBackendError> {
    write_error(state, msg, error_code::INTERNAL_ERROR, message)
}

/// An internal error the session store caused, with its reason in `data`.
pub(crate) fn session_store_failed<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
    message: impl Into<String>,
    failure: crate::jsonrpc::SessionStoreFailure,
) -> Result<(), SessionBackendError> {
    state
        .writer
        .lock()
        .write_error(msg.id.as_ref(), &RpcError::session_store(message, failure))
        .map_err(SessionBackendError::Write)
}

pub(crate) fn not_initialized<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<(), SessionBackendError> {
    write_error(
        state,
        msg,
        error_code::INVALID_REQUEST,
        "Not initialized. Call initialize first.",
    )
}

#[cfg(test)]
pub(crate) mod tests;
