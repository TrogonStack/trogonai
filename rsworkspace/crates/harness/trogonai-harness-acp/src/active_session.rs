//! What a server holds while exactly one session is the one talking.

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use futures_util::lock::{Mutex, MutexGuard};

use trogonai_harness_agent::kernel_snapshot::KernelSnapshot;
use trogonai_harness_agent::portable_journal::JournalError;
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_contracts::{ExecutionPolicy, ExecutionTerminal};
use trogonai_harness_host::CancelToken;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::durable_state::{DurableSessionState, RecoveryCheckpoint};
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_types::{
    Credential, CredentialSource, ModeId, ModelId, ProviderAuthorization, ReasoningEffort, SessionId,
};
use trogonai_harness_workspace::root::WorkspaceRoot;

use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{ProviderUsage, TurnOperation, UserTurn};

use crate::context_used::ContextUsed;
use crate::execution_policy::{MAX_RETAINED_OPERATIONS, MemoryExecutionPolicy};
use crate::history_turn_committer::HistoryTurnCommitter;
use crate::jsonrpc::RequestId;
use crate::kernel_checkpoint::KernelCheckpointError;
use crate::mcp_session_seams::McpSessionSeams;
use crate::prompt::recovery_checkpoint::kept_checkpoint;
use crate::prompt::title_task::TitleTaskSlot;
use crate::prompt_lifecycle::give_up;
use crate::session_mcp::SessionMcp;
use crate::steering::SessionSteering;

/// The session's runtime, shared between the turn and the loop.
#[derive(Clone)]
pub struct SharedSessionRuntime(Rc<RefCell<SessionRuntime>>);

impl SharedSessionRuntime {
    /// Shares `runtime`.
    #[must_use]
    pub fn new(runtime: SessionRuntime) -> Self {
        Self(Rc::new(RefCell::new(runtime)))
    }

    /// Reads the runtime for a moment.
    ///
    /// # Panics
    ///
    /// Panics when the runtime is being written to.
    #[must_use]
    pub fn borrow(&self) -> Ref<'_, SessionRuntime> {
        self.0.borrow()
    }

    /// Writes to the runtime for a moment.
    ///
    /// # Panics
    ///
    /// Panics when the runtime is already borrowed.
    #[must_use]
    pub fn borrow_mut(&self) -> RefMut<'_, SessionRuntime> {
        self.0.borrow_mut()
    }
}

impl std::fmt::Debug for SharedSessionRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedSessionRuntime").finish_non_exhaustive()
    }
}

/// The session's writable log, taken for the length of each write.
#[derive(Clone)]
pub struct SessionLog {
    writable: Rc<Mutex<Option<NativeWritableSession>>>,
    present: bool,
}

impl SessionLog {
    /// A log the session writes to.
    #[must_use]
    pub fn writable(writable: NativeWritableSession) -> Self {
        Self {
            writable: Rc::new(Mutex::new(Some(writable))),
            present: true,
        }
    }

    /// A session with nothing to write to.
    #[must_use]
    pub fn absent() -> Self {
        Self {
            writable: Rc::new(Mutex::new(None)),
            present: false,
        }
    }

    /// Whether the session has somewhere to write, answered without waiting
    /// on a commit that holds the log.
    #[must_use]
    pub const fn is_writable(&self) -> bool {
        self.present
    }

    /// Takes the log for a write; the guard is `None` on a host without one.
    pub async fn lock(&self) -> MutexGuard<'_, Option<NativeWritableSession>> {
        self.writable.lock().await
    }

    /// Takes the log without waiting, for a caller that must stay
    /// synchronous so a borrow of it need not outlive the call.
    ///
    /// `None` both when a commit currently holds the log and when the host
    /// has nothing to write to; either way there is nothing here for a
    /// synchronous reader to use right now.
    #[must_use]
    pub fn try_lock(&self) -> Option<MutexGuard<'_, Option<NativeWritableSession>>> {
        self.writable.try_lock()
    }
}

impl std::fmt::Debug for SessionLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionLog").finish_non_exhaustive()
    }
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
impl trogonai_harness_tools::shell::TerminalOwnerSession for SessionLog {
    fn resolve(
        &self,
    ) -> Option<(
        Arc<dyn trogonai_harness_host::private_state::PrivateDirHandle>,
        SessionId,
    )> {
        let guard = self.try_lock()?;
        guard
            .as_ref()
            .map(|session| (session.store().handle().clone(), session.active_id().clone()))
    }
}

/// The session's durable state as a wasm host keeps it: in memory, committed
/// through the embedder under an opaque revision.
#[derive(Debug, Clone)]
pub struct WasmSession {
    /// The durable state the session's turns are appended to.
    pub state: DurableSessionState,
    /// The revision the embedder's store last committed as.
    pub revision: Option<String>,
}

/// What a session runs its turns with, as `session/set_mode` and
/// `session/set_config_option` change it.
#[derive(Debug, Clone)]
pub struct SessionSettings {
    /// Which provider route this session runs on.
    pub provider: trogonai_harness_types::ProviderId,
    /// The model this session is running.
    pub model: ModelId,
    /// The mode this session is running under.
    pub mode: ModeId,
    /// The project this session was opened against.
    pub workspace_root: WorkspaceRoot,
    /// The authority this session authenticates turns with.
    pub authorization: ProviderAuthorization,
    /// Direct authority, when native-only catalog and refresh paths may use it.
    pub api_key: Option<Credential>,
    /// Where direct authority came from, when it came from somewhere nameable.
    pub credential_source: Option<CredentialSource>,
    /// The moment after which direct authority has to be refreshed.
    pub credential_refresh_after_ms: Option<i64>,
    /// The account a subscription credential speaks for, when it named one.
    pub account_id: Option<String>,
    /// How many steps a turn may take before it has to stop.
    pub agent_step_limit: MaxAgentSteps,
    /// The cap on one turn of a child session, beside the session's own.
    pub subagent_step_limit: MaxAgentSteps,
    /// How many tokens the replies of one turn may use, a child's as well.
    pub turn_tokens: trogonai_harness_config::MaxTurnTokens,
    /// How much of a tool's result the model may be shown.
    pub max_tool_result_bytes: OutputLimit,
    /// Whether this session asks for the model's quicker speed.
    pub fast_mode: bool,
    /// Durable premium preference and process-only override.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierSelection,
    /// Which gateway providers may serve this session's turns.
    pub provider_routing: trogonai_harness_types::ProviderRouting,
    /// How hard the model should think, when it offers the choice.
    pub effort: ReasoningEffort,
    /// Whether a turn's first call is forced, offered, or forbidden.
    pub first_call_tool_choice: ToolChoice,
    /// How this session's permission questions are answered.
    pub permission_mode: PermissionMode,
    /// The user's stored permission rules, as this session read them.
    pub permission_rules: PermissionRuleSet,
    /// "Allow for this session" grants. Never persisted to profile or
    /// project configuration.
    pub session_grants: SessionGrants,
}

/// The session an ACP connection is currently driving.
#[derive(Clone)]
pub struct ActiveSessionState {
    /// Which session this is.
    pub session_id: SessionId,
    /// The native, file-backed session store, when this host has one.
    pub store: Option<Rc<SessionStore>>,
    /// The session's writable log, on a native host.
    pub log: SessionLog,
    /// The session's durable state, on a wasm host.
    pub wasm: Rc<RefCell<Option<WasmSession>>>,
    /// What the session runs its turns with.
    pub settings: Rc<RefCell<SessionSettings>>,
    /// The session's own runtime: history and checkpoints.
    pub runtime: SharedSessionRuntime,
    /// The MCP servers this session opened, when it opened any, behind the
    /// lock a call takes them under.
    pub mcp: SessionMcp,
    /// What a turn's MCP call needs from this session that the runtime
    /// does not carry: the authority a credential is renewed under, where
    /// credentials are kept, a catalog's limits, and the app's own version.
    pub mcp_seams: Option<Rc<McpSessionSeams>>,
    /// What the model was last told about this session's MCP server
    /// availability, so the next turn can report only what changed since.
    /// Kept on the session rather than the connection so it survives a
    /// lease, reload or resumed session the same way the native interactive
    /// and `trogonai-agent ask` surfaces' own baselines do.
    pub mcp_availability: Rc<RefCell<trogonai_harness_mcp::model_catalog::AvailabilityBaseline>>,
    /// Set to ask a running prompt to stop at its next checkpoint.
    pub cancel_flag: Arc<AtomicBool>,
    /// Wakes async work waiting for the session's cancellation flag.
    pub cancel_token: CancelToken,
    /// The request id a running prompt will answer, once it finishes.
    pub pending_prompt_id: Rc<RefCell<Option<RequestId>>>,
    /// Admission and terminal replay for caller-identified prompts.
    pub execution_policy: Rc<MemoryExecutionPolicy>,
    /// Textual guidance accepted while this session's turn is running.
    pub steering: SessionSteering,
    /// Host-owned portable persistence for this session.
    pub journal: crate::session_journal::SessionJournal,
    /// Last replay-safe boundary available to checkpoint or fork.
    pub latest_kernel_snapshot: Rc<RefCell<Option<Arc<KernelSnapshot>>>>,
    /// Monotonic snapshot revision within this session.
    pub kernel_snapshot_revision: Rc<Cell<u64>>,
    /// Where this session's arm takes a finished history turn once its own
    /// runtime history already carries it.
    pub history_turn_committer: Rc<dyn HistoryTurnCommitter>,
    /// Whether the libtrogonai kernel agent has not yet started a turn.
    pub kernel_fresh: Cell<bool>,
    /// Turn usage the libtrogonai kernel checkpoint carries, separate from the ledger.
    pub kernel_turn_usage: Rc<RefCell<ProviderUsage>>,
    /// The tokens this session has spent across all its turns, held against
    /// its token ceiling. Seeded at the first prompt this process runs for the
    /// session, from the reply usage the session already persisted, so a
    /// reloaded or resumed session goes on from what it spent before.
    pub tokens_spent: Rc<std::cell::OnceCell<trogonai_harness_agent::session_spend::SessionTokens>>,
    /// Model calls tools made in the current turn and not yet saved as reply
    /// usage, so a resumed session counts them toward its token ceiling.
    pub unsaved_tool_usage: Rc<RefCell<Vec<ProviderUsage>>>,
    /// How much of the context window the last reported completion used.
    pub context_used: Rc<Cell<ContextUsed>>,
    /// The conversation's images, already fitted to the session's provider.
    pub admitted_images: Rc<RefCell<crate::prompt::image_admission::AdmittedImageCache>>,
    /// Snapshot bytes retained by a component session without native file access.
    pub component_image_snapshots: Arc<trogonai_harness_host::private_state::memory::MemoryPrivateDir>,
    /// A background title-generation attempt, when one is running.
    pub title_task: TitleTaskSlot,
    /// The validated system prompt an ACP client sent for this session, if
    /// any. Set from `session/new` params, or restored on `session/load` and
    /// `session/resume`. Display and prompt data only: never a source of
    /// tool or filesystem permission authority.
    pub client_system_prompt: Rc<RefCell<Option<crate::prompt::client_system_prompt::ClientSystemPrompt>>>,
    /// The MCP identity recorded for this session's exposed tool names, so a
    /// replay can label a call the live catalog has not resolved yet.
    /// Restored on `session/load` and `session/resume`; empty on a session
    /// nothing has yet recorded a tool identity for. Display and prompt
    /// data only: never a source of tool or filesystem permission authority.
    pub tool_identity_record: Rc<RefCell<crate::prompt::tool_identity_record::Record>>,
    /// The bounded record of what this session's tool calls have been doing.
    pub diagnostics: Arc<trogonai_harness_agent::compaction_trace::SessionTraceJournal>,
    /// This session's telemetry, built at its first reported turn, so each
    /// turn after links to the one before.
    pub telemetry: Rc<RefCell<Option<Arc<trogonai_harness_agent::turn_telemetry::SessionTelemetry>>>>,
    /// The language servers this session opened, when the host has any.
    pub language: Option<crate::server::OpenedLanguage>,
    /// The task contract this session's prompts are held to.
    pub contract: trogonai_harness_agent::contract_gate::ContractSlot,
    /// The contract the client named when it opened the session, until the
    /// first prompt decides what the session is held to.
    pub contract_request: Rc<RefCell<Option<trogonai_harness_types::contract::TaskContract>>>,
    /// Whether that decision has been made.
    pub contract_started: Rc<Cell<bool>>,
    /// The MCP prompt hooks the client configured for this session, and what
    /// they delivered so far.
    pub prompt_hooks: Rc<RefCell<Option<Rc<crate::prompt_hooks::PromptHooks>>>>,
    /// The project's earlier sessions, once a prompt has read them for the
    /// `session_history` or `notes_review` setting.
    pub earlier_sessions: Rc<RefCell<Option<crate::prompt::session_history::EarlierSessions>>>,
    /// The last request one of this session's turns sent its model, so a
    /// `/compact` can repeat it and let the provider read the conversation
    /// from its prompt cache. Cleared when a compaction replaces the history.
    pub last_turn_request: crate::prompt::context_compaction::LastTurnRequest,
    /// Keeps the provider's prompt cache warm while the session is idle,
    /// when the `prompt_cache_keepalive` setting asks for it.
    pub cache_keepalive: crate::prompt::cache_keepalive::CacheKeepAlive,
    /// The prompt this session's turns are built from in place of the
    /// launch's, when the host that embeds the session set one.
    pub prompt_policy: Rc<RefCell<Option<trogonai_harness_config::PromptPolicy>>>,
    /// What sees, and may replace, this session's model requests in place of
    /// the launch's hook, when the host that embeds the session set one.
    pub model_call_hook: Rc<RefCell<Option<Arc<dyn trogonai_harness_agent::model_call_hook::ModelCallHook>>>>,
    /// Whether the host that embeds this session turned off the call that
    /// names it, whatever the `session_titles` setting says.
    pub title_call_off: Rc<Cell<bool>>,
}

impl std::fmt::Debug for ActiveSessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveSessionState")
            .field("session_id", &self.session_id)
            .field("store", &self.store)
            .field("log", &self.log)
            .field("wasm", &self.wasm)
            .field("settings", &self.settings)
            .field("runtime", &self.runtime)
            .field("mcp", &self.mcp)
            .field("mcp_seams", &self.mcp_seams)
            .field("cancel_flag", &self.cancel_flag)
            .field("pending_prompt_id", &self.pending_prompt_id)
            .field("kernel_fresh", &self.kernel_fresh)
            .finish_non_exhaustive()
    }
}

impl ActiveSessionState {
    /// Restores host-owned journal data into a fresh session without running work.
    pub async fn attach_journal(
        &self,
        store: Arc<dyn trogonai_harness_host::journal::JournalStore>,
        id: trogonai_harness_host::journal::JournalId,
    ) -> Result<
        trogonai_harness_agent::portable_journal::JournalState,
        trogonai_harness_agent::portable_journal::JournalError,
    > {
        if !self.runtime.borrow().history().is_empty() || self.latest_kernel_snapshot.borrow().is_some() {
            return Err(trogonai_harness_agent::portable_journal::JournalError::Invalid);
        }
        let state = self.journal.open(store, id).await?;
        self.runtime
            .borrow_mut()
            .restore_shared_history(Arc::new(state.history().to_vec()), state.context_history_start())
            .map_err(|_| trogonai_harness_agent::portable_journal::JournalError::Invalid)?;
        self.restore_journal_progress(&state);
        Ok(state)
    }

    /// Reconciles a journal with an existing canonical session, without effects.
    pub async fn restore_journal(
        &self,
        store: Arc<dyn trogonai_harness_host::journal::JournalStore>,
        id: trogonai_harness_host::journal::JournalId,
    ) -> Result<
        trogonai_harness_agent::portable_journal::JournalState,
        trogonai_harness_agent::portable_journal::JournalError,
    > {
        let state = self.journal.open(store, id).await?;
        let matches =
            {
                let wasm = self.wasm.borrow();
                wasm.as_ref().is_some_and(|session| {
                    session.state.id == self.session_id
                        && state.authenticates_history(
                            self.runtime.borrow().history(),
                            self.runtime.borrow().context_history_start(),
                        )
                        && session.state.recovery_checkpoint.as_ref().is_none_or(|checkpoint| {
                            state.open_turn().is_some_and(|open| open.checkpoint() == checkpoint)
                        })
                })
            };
        if !matches {
            self.journal.fence().await;
            return Err(JournalError::Invalid);
        }
        self.runtime
            .borrow_mut()
            .restore_shared_history(Arc::new(state.history().to_vec()), state.context_history_start())
            .map_err(|_| JournalError::Invalid)?;
        self.restore_journal_progress(&state);
        Ok(state)
    }

    pub(crate) fn restore_journal_progress(&self, state: &trogonai_harness_agent::portable_journal::JournalState) {
        let steers = state
            .pending_inputs()
            .filter(|input| input.input.kind == trogonai_harness_agent::portable_journal::InputKind::Steer)
            .filter_map(|input| {
                Some(trogonai_harness_agent::kernel_snapshot::KernelSteerReceipt {
                    operation_id: input.input.operation.as_ref().map_or_else(
                        || input.input.id.as_str().strip_prefix("steer/").map(str::to_owned),
                        |operation| Some(operation.as_str().to_owned()),
                    )?,
                    message_id: input.input.id.as_str().strip_prefix("steer/")?.to_owned(),
                    text: input.input.text.clone(),
                    accepted_after_model_call_index: 0,
                    model_call_index: None,
                })
            })
            .collect::<Vec<_>>();
        self.steering.restore(&steers);
        if let Some(open) = state.open_turn() {
            self.publish_kernel_snapshot(Some(open.resume_checkpoint()));
        }
    }

    /// Writes the MCP tool identities announced since the last write, for a
    /// caller holding the session's log.
    ///
    /// Identities are noted where a call is announced, which cannot wait on
    /// the store; they reach it before the turn or checkpoint that records
    /// the call, so a replay never sees a call without its identity.
    pub async fn persist_noted_tool_identities(&self, writable: &mut NativeWritableSession) {
        let Ok(capability) = writable.child_capability() else {
            return;
        };
        let unsaved = self.tool_identity_record.borrow_mut().take_unsaved();
        if let Some(unsaved) = unsaved {
            unsaved.persist(capability).await;
        }
    }

    /// Replaces the kernel agent from a decoded checkpoint.
    ///
    /// # Errors
    ///
    /// Returns [`KernelCheckpointError::NotFresh`] when history is not empty or
    /// the agent is no longer fresh.
    pub fn restore_kernel_checkpoint(
        &self,
        history: Vec<trogonai_harness_types::history::HistoryTurn>,
        usage: ProviderUsage,
    ) -> Result<(), KernelCheckpointError> {
        if self.journal.is_attached() || !self.kernel_fresh.get() || !self.runtime.borrow().history().is_empty() {
            return Err(KernelCheckpointError::NotFresh);
        }
        {
            let mut runtime = self.runtime.borrow_mut();
            runtime.clear_history();
            for turn in history {
                runtime.append_history_entry(turn);
            }
        }
        *self.kernel_turn_usage.borrow_mut() = usage;
        self.kernel_fresh.set(false);
        Ok(())
    }

    /// A session on a native host, writing to `log`.
    #[must_use]
    pub fn native(
        session_id: SessionId,
        store: Rc<SessionStore>,
        log: SessionLog,
        settings: SessionSettings,
        runtime: SessionRuntime,
        mcp_seams: Rc<McpSessionSeams>,
        history_turn_committer: Rc<dyn HistoryTurnCommitter>,
    ) -> Self {
        Self::new(
            session_id,
            Some(store),
            log,
            None,
            settings,
            runtime,
            Some(mcp_seams),
            history_turn_committer,
            false,
        )
        .remembering_operations()
    }

    /// A session on a wasm host, holding `state` in memory.
    #[must_use]
    pub fn wasm(
        session_id: SessionId,
        state: WasmSession,
        settings: SessionSettings,
        runtime: SessionRuntime,
        history_turn_committer: Rc<dyn HistoryTurnCommitter>,
    ) -> Self {
        Self::new(
            session_id,
            None,
            SessionLog::absent(),
            Some(state),
            settings,
            runtime,
            None,
            history_turn_committer,
            false,
        )
        .remembering_operations()
    }

    /// A session with neither a store nor a wasm state: what a native session
    /// is between opening its log and adopting its store.
    #[must_use]
    pub fn detached(
        session_id: SessionId,
        log: SessionLog,
        settings: SessionSettings,
        runtime: SessionRuntime,
        mcp_seams: Rc<McpSessionSeams>,
        history_turn_committer: Rc<dyn HistoryTurnCommitter>,
    ) -> Self {
        Self::new(
            session_id,
            None,
            log,
            None,
            settings,
            runtime,
            Some(mcp_seams),
            history_turn_committer,
            false,
        )
    }

    /// Admits prompts knowing the operations this stored session already ran.
    fn remembering_operations(mut self) -> Self {
        let kept = self.log.try_lock().and_then(|log| kept_checkpoint(&self, log.as_ref()));
        self.execution_policy = self.policy_remembering(kept);
        self
    }

    /// Admits prompts knowing the operations of `open`, the turn the
    /// session's journal holds open, as well as those its history ran.
    pub(crate) fn remember_open_turn(&mut self, open: RecoveryCheckpoint) {
        self.execution_policy = self.policy_remembering(Some(open));
    }

    /// A policy knowing the operations the history ran, and those of the
    /// turn `open` left unfinished.
    fn policy_remembering(&self, open: Option<RecoveryCheckpoint>) -> Rc<MemoryExecutionPolicy> {
        let mut operations: Vec<TurnOperation> = self
            .runtime
            .borrow()
            .history()
            .iter()
            .rev()
            .filter_map(HistoryTurn::user)
            .flat_map(|user| user.operations.iter().rev().cloned())
            .take(MAX_RETAINED_OPERATIONS)
            .collect();
        operations.reverse();
        // A turn in the history is over, so nothing is left to resume.
        give_up(&mut operations);
        if let Some(open) = open {
            operations.extend(open.user.operations);
        }
        Rc::new(MemoryExecutionPolicy::remembering(operations))
    }

    /// Answers a retry of each operation `user`'s turn settled, when another
    /// prompt ended that turn.
    pub(crate) async fn settle_operations(&self, user: &UserTurn) {
        for operation in &user.operations {
            let Some(answer) = operation.answer.clone() else {
                continue;
            };
            // An operation this process never admitted is not retried here.
            let _ = self
                .execution_policy
                .complete(&operation.id, operation.fingerprint, ExecutionTerminal::Result(answer))
                .await;
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "every field a session opens with, forwarded from whichever \
                  public constructor names the shape it is opening"
    )]
    fn new(
        session_id: SessionId,
        store: Option<Rc<SessionStore>>,
        log: SessionLog,
        wasm: Option<WasmSession>,
        settings: SessionSettings,
        runtime: SessionRuntime,
        mcp_seams: Option<Rc<McpSessionSeams>>,
        history_turn_committer: Rc<dyn HistoryTurnCommitter>,
        kernel_fresh: bool,
    ) -> Self {
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_token = CancelToken::from_flag(Arc::clone(&cancel_flag));
        Self {
            session_id,
            store,
            log,
            wasm: Rc::new(RefCell::new(wasm)),
            settings: Rc::new(RefCell::new(settings)),
            runtime: SharedSessionRuntime::new(runtime),
            mcp: SessionMcp::empty(),
            mcp_seams,
            mcp_availability: Rc::new(RefCell::new(
                trogonai_harness_mcp::model_catalog::AvailabilityBaseline::default(),
            )),
            cancel_flag,
            cancel_token,
            pending_prompt_id: Rc::new(RefCell::new(None)),
            execution_policy: Rc::new(MemoryExecutionPolicy::default()),
            steering: SessionSteering::default(),
            journal: crate::session_journal::SessionJournal::default(),
            latest_kernel_snapshot: Rc::new(RefCell::new(None)),
            kernel_snapshot_revision: Rc::new(Cell::new(0)),
            history_turn_committer,
            kernel_fresh: Cell::new(kernel_fresh),
            kernel_turn_usage: Rc::new(RefCell::new(ProviderUsage::default())),
            tokens_spent: Rc::default(),
            unsaved_tool_usage: Rc::default(),
            context_used: Rc::new(Cell::new(ContextUsed::NONE)),
            admitted_images: Rc::default(),
            component_image_snapshots: trogonai_harness_host::private_state::memory::MemoryPrivateDir::new(),
            title_task: TitleTaskSlot::new(),
            client_system_prompt: Rc::new(RefCell::new(None)),
            tool_identity_record: Rc::new(RefCell::new(crate::prompt::tool_identity_record::Record::new())),
            diagnostics: trogonai_harness_agent::compaction_trace::SessionTraceJournal::new(
                trogonai_harness_agent::diagnostics::SessionDiagnostics::new(),
            ),
            telemetry: Rc::default(),
            language: None,
            contract: Default::default(),
            contract_request: Rc::default(),
            contract_started: Rc::default(),
            prompt_hooks: Rc::default(),
            earlier_sessions: Rc::default(),
            last_turn_request: Default::default(),
            cache_keepalive: Default::default(),
            prompt_policy: Rc::default(),
            model_call_hook: Rc::default(),
            title_call_off: Rc::default(),
        }
    }

    /// A libtrogonai kernel session with no persistence and a fresh agent.
    #[must_use]
    pub fn libtrogonai(
        session_id: SessionId,
        settings: SessionSettings,
        runtime: SessionRuntime,
        history_turn_committer: Rc<dyn HistoryTurnCommitter>,
    ) -> Self {
        Self::new(
            session_id,
            None,
            SessionLog::absent(),
            None,
            settings,
            runtime,
            None,
            history_turn_committer,
            true,
        )
    }

    /// Publishes a structurally shared kernel boundary.
    pub fn publish_kernel_snapshot(
        &self,
        in_flight: Option<trogonai_harness_session::durable_state::RecoveryCheckpoint>,
    ) {
        self.store_kernel_snapshot(in_flight);
    }

    /// Latest published boundary, or a committed boundary published now.
    #[must_use]
    pub fn kernel_snapshot(&self) -> Arc<KernelSnapshot> {
        if let Some(latest) = self.latest_kernel_snapshot.borrow().as_ref() {
            return Arc::clone(latest);
        }
        self.store_kernel_snapshot(None)
    }

    /// Builds the next boundary, keeps it as the latest, and hands it back.
    fn store_kernel_snapshot(
        &self,
        in_flight: Option<trogonai_harness_session::durable_state::RecoveryCheckpoint>,
    ) -> Arc<KernelSnapshot> {
        let revision = self.kernel_snapshot_revision.get().saturating_add(1);
        self.kernel_snapshot_revision.set(revision);
        let runtime = self.runtime.borrow();
        let snapshot = Arc::new(KernelSnapshot {
            lineage: Arc::from(self.session_id.as_str()),
            revision,
            committed: runtime.shared_history(),
            context_history_start: runtime.context_history_start(),
            in_flight,
            steering: self.steering.snapshot(),
            turn_usage: *self.kernel_turn_usage.borrow(),
        });
        *self.latest_kernel_snapshot.borrow_mut() = Some(Arc::clone(&snapshot));
        snapshot
    }

    /// Reads the settings for a moment.
    ///
    /// # Panics
    ///
    /// Panics when the settings are being written to.
    #[must_use]
    pub fn settings(&self) -> Ref<'_, SessionSettings> {
        self.settings.borrow()
    }

    /// Writes to the settings for a moment.
    ///
    /// # Panics
    ///
    /// Panics when the settings are already borrowed.
    #[must_use]
    pub fn settings_mut(&self) -> RefMut<'_, SessionSettings> {
        self.settings.borrow_mut()
    }
}

#[cfg(test)]
mod tests;
