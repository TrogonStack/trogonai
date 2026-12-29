//! Terminal adapters for host-owned services and the typed child backend.
use async_trait::async_trait;
use std::rc::Rc;
use std::sync::Arc;
use trogonai_harness_acp::embedding::{ChildTurn, SessionRuntime};
use trogonai_harness_acp::prompt::permission_option::PermissionOption;
use trogonai_harness_acp::wasm_sessions::{
    SessionEntry, StoreError, StoredSession, WasmSessionBackend, WasmSessionStore,
};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_output::session_event::{PermissionRequestId, SessionObserver};
use trogonai_harness_types::{ModelId, SessionId, TurnId};

/// Open language services under the same host policy used for ACP.
pub fn open_language(workspace: &str) -> Option<trogonai_harness_acp::server::OpenedLanguage> {
    if !super::language_services::available() {
        return None;
    }
    (super::language_services::opener())(&[workspace.into()])
}

/// The host binds this resource to both a session and a writer epoch.
pub async fn open_journal(id: &SessionId) -> Result<trogonai_harness_agent::portable_journal::Journal, String> {
    use super::embedding_journal::WasmJournalStore;
    let store = WasmJournalStore::open(id).await.map_err(|error| error.to_string())?;
    trogonai_harness_agent::portable_journal::Journal::open(store, WasmJournalStore::id())
        .await
        .map_err(|error| error.to_string())
}

// The root's only writer stays in the caller. The child family still issues
// its own canonical child writers, scheduler transactions, and authority.
#[derive(Clone, Debug, Default)]
struct ParentRead(super::WitSessionStore);
#[async_trait(?Send)]
impl WasmSessionStore for ParentRead {
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        self.0.load(id).await
    }
    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        self.0.list().await
    }
    async fn commit(
        &self,
        _: &trogonai_harness_session::durable_state::DurableSessionState,
        _: Option<&str>,
    ) -> Result<String, StoreError> {
        Err(StoreError::Unavailable)
    }
    async fn remove(&self, _: &SessionId) -> Result<(), StoreError> {
        Err(StoreError::Unavailable)
    }
}

/// The host's MCP broker, as the terminal's own turns call it: the same broker
/// this component's sessions use, through the same imports.
pub use crate::mcp_broker::WitMcpBroker;

/// Whether the host declared an MCP client the guest may use.
#[must_use]
pub fn mcp_available() -> bool {
    crate::mcp_available()
}

/// The host's script sandbox, when it offers one: where a code-mode program the
/// terminal's model writes is run.
#[must_use]
pub fn script_sandbox() -> Option<Arc<dyn trogonai_harness_host::script_sandbox::ScriptSandbox>> {
    crate::script_sandbox::available().then(|| Arc::new(crate::script_sandbox::WitScriptSandbox) as Arc<_>)
}

/// One linear binding; dropping it cancels child work and releases its host.
pub struct TerminalChildTurn(ChildTurn<super::WasiHttpTransport>);
impl TerminalChildTurn {
    /// Load exactly the caller's persisted identity without opening a new root.
    pub async fn load(
        session: &SessionId,
        model: &ModelId,
        turn: TurnId,
        permission: PermissionMode,
        settings: &trogonai_harness_agent::prompt_queue::AgentTurnSettings,
        rules: &trogonai_harness_permissions::PermissionRuleSet,
        grants: &trogonai_harness_permissions::SessionGrants,
    ) -> Result<Self, String> {
        let _stored = ParentRead::default()
            .load(session)
            .await
            .map_err(|error| error.to_string())?
            .ok_or("terminal child parent was not persisted")?;
        let configuration = super::default_model_configuration(model).map_err(|error| error.to_string())?;
        let mut component = super::create_runtime_in_environment(Some(configuration), Default::default(), false)
            .await
            .map_err(|_| "invalid terminal child configuration".to_owned())?;
        let cfg = Rc::get_mut(&mut component.state.cfg).ok_or("terminal child configuration is shared")?;
        cfg.home_override = Some(std::path::PathBuf::from("/"));
        cfg.permission_override = Some(permission);
        let backend = Rc::new(
            WasmSessionBackend::new(ParentRead::default())
                .with_subagent_backend_factory(Rc::new(super::backend_family::WasmBackendFactory)),
        );
        let runtime = SessionRuntime::load_with_preferences(
            component.state,
            backend,
            Rc::new(super::WitPromptHistoryHandler),
            session,
            &Default::default(),
        )
        .await?;
        if runtime.id() != session {
            return Err("terminal child parent identity changed".into());
        }
        Ok(Self(
            runtime
                .into_child_turn(turn, model, permission, settings, rules, grants)
                .await?,
        ))
    }
    /// The registered production child provider, bound only for this turn.
    pub fn provider(&self) -> Arc<trogonai_harness_acp::prompt::subagent_provider::AcpSubagentProvider> {
        self.0.provider()
    }
    /// Observe correlated child permission requests.
    pub async fn observe(&self, observer: Rc<dyn SessionObserver>) {
        self.0.observe(observer).await;
    }
    /// Cancel the real child context before dropping its execution future.
    pub fn cancel(&self) {
        self.0.cancel();
    }
    /// Answer exactly one pending child request.
    pub fn respond(&self, id: PermissionRequestId, choice: PermissionOption) -> bool {
        self.0.respond(id, choice)
    }
}
