//! Shared test construction for `trogonai-harness-acp`'s own module tests.
//!
//! [`ActiveSessionState`] and [`ServerState`] carry enough subsystem state
//! that building one by hand in every test that needs one would drown the
//! assertion in setup; this gives each test the minimal, native-host session
//! and connection a mode switch or a config change can run against.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use trogonai_harness_agent::context_contract::{
    ContextProvider, InitialContextInput, ProviderContext, Registry, StaticContextInput, TransientContextInput,
    no_applicable_project_context,
};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_config::{MaxAgentSteps, PromptPolicy};
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_gateway::{ChatUrl, GatewayEndpoint, GatewayProvider};
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem, OfflineTransport, memory_host,
};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, NoEnvironment, NoSecretStore, Tracer};
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::contract::ServerConfig;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::features::tools::Limits;
use trogonai_harness_mcp::server_runtime::catalog::{McpTool, ServerState as McpServerState};
use trogonai_harness_mcp::server_runtime::server::McpServer;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::{
    Mode, Modes, Progress, ProviderRequest, ProviderResponse, ReadOnlyTools, SearchProvider, SearchProviderError,
    WebSearchPolicy,
};
use trogonai_harness_types::{Credential, ModeId, ModelId, ReasoningEffort, SessionId};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::active_session::{ActiveSessionState, SessionLog, SessionSettings};
use crate::history_turn_committer::NoCommitter;
use crate::jsonrpc::FrameSink;
use crate::mcp_session_seams::McpSessionSeams;
use crate::server::{ServerHost, ServerState};

/// A frame sink that keeps every frame it was given.
#[derive(Debug, Default, Clone)]
pub struct Collected {
    frames: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Collected {
    /// Every frame sent so far, in order.
    pub fn frames(&self) -> Vec<String> {
        self.frames.lock().expect("frames not poisoned").clone()
    }
}

impl FrameSink for Collected {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        self.frames.lock().expect("frames not poisoned").push(frame.to_string());
        Ok(())
    }
}

#[derive(Debug)]
struct SilentContext;

#[async_trait]
impl ContextProvider for SilentContext {
    fn id(&self) -> &str {
        "silent"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        no_applicable_project_context()
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<trogonai_harness_types::Message>) {}

    async fn append_transient(
        &self,
        _input: &TransientContextInput<'_>,
        _messages: &mut Vec<trogonai_harness_types::Message>,
    ) {
    }
}

struct Unsearchable {
    policy: WebSearchPolicy,
}

#[async_trait]
impl SearchProvider for Unsearchable {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    async fn execute(
        &self,
        _request: ProviderRequest,
        _progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::Unavailable)
    }
}

/// Two modes, `review` and `inspect`, starting in `inspect`.
pub fn test_modes() -> Modes {
    Modes::new(
        ModeId::new("inspect").expect("valid mode id"),
        ReadOnlyTools::none(),
        [
            Mode::new(ModeId::new("review").expect("valid mode id"), "Review")
                .described("Review changes")
                .confirming(PermissionMode::Ask),
            Mode::new(ModeId::new("inspect").expect("valid mode id"), "Inspect").described("Inspect a workspace"),
        ],
    )
}

/// A launch bundle with an offline gateway and nothing to search.
pub fn launch_config() -> LaunchConfig<OfflineTransport> {
    launch_config_over(OfflineTransport)
}

/// [`launch_config`], with its gateway talking to `transport`.
pub fn launch_config_over<Transport>(transport: Transport) -> LaunchConfig<Transport> {
    LaunchConfig::new(
        ModelId::new("gpt-4").expect("valid model id"),
        MaxAgentSteps::Unbounded,
        0,
        ChatUrl::of(&GatewayEndpoint::production()),
        "/models",
        GatewayProvider::new(
            transport,
            Credential::new("rust-fixture-key").expect("non-empty credential"),
        ),
        Box::new(NoSecretStore),
        PromptPolicy::new("test prompt"),
        Registry::new(Arc::new(SilentContext)),
        test_modes(),
        64,
        65_536,
        2_000,
        4_096,
        OutputLimit::DEFAULT,
        OutputLimit::DEFAULT,
        8,
    )
}

/// A host with a stopped clock, no profile and no search.
pub fn server_host() -> ServerHost {
    let clock = FixedClock::new();
    ServerHost {
        clock: Arc::new(clock.clone()),
        timer: Arc::new(FixedTimer::on(clock.clone())),
        entropy: Arc::new(FixedEntropy::zeroed()),
        files: Arc::new(MemoryFileSystem::new()),
        environment: Arc::new(NoEnvironment),
        cancel: CancelToken::new(),
        tracer: Arc::new(Tracer::disabled()),
        home: None,
        search: Arc::new(Unsearchable {
            policy: WebSearchPolicy::default(),
        }),
        log_options: Options::default(),
        platform: memory_host(MemoryFileSystem::new()),
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            crate::server::current_target_os(),
        )),
        login_shell: None,
        usage_ledger: None,
        language: None,
        contract_checker: None,
        telemetry: None,
    }
}

/// A connection that has not been initialized, writing into `sink`.
pub fn server_state_writing(sink: Collected) -> ServerState<OfflineTransport> {
    server_state_over(OfflineTransport, sink)
}

/// [`server_state_writing`], with its gateway talking to `transport` and its
/// frames written to `sink`.
pub fn server_state_over<Transport>(transport: Transport, sink: impl FrameSink + 'static) -> ServerState<Transport> {
    ServerState::new(launch_config_over(transport), Box::new(sink), server_host())
}

/// A connection that has not been initialized, writing nowhere anyone reads.
pub fn server_state() -> ServerState<OfflineTransport> {
    server_state_writing(Collected::default())
}

/// A session with no store, no writable log and no MCP servers: enough to
/// exercise dispatch-loop logic that only touches in-memory session state.
pub fn active_session() -> ActiveSessionState {
    let settings = SessionSettings {
        service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
        provider: trogonai_harness_types::ProviderId::Gateway,
        model: ModelId::new("gpt-4").expect("valid model id"),
        mode: ModeId::new("inspect").expect("valid mode id"),
        workspace_root: WorkspaceRoot::new(std::env::temp_dir()).expect("valid workspace root"),
        authorization: Credential::new("rust-fixture-key")
            .expect("non-empty credential")
            .into(),
        api_key: Some(Credential::new("rust-fixture-key").expect("non-empty credential")),
        credential_source: None,
        credential_refresh_after_ms: None,
        account_id: None,
        agent_step_limit: MaxAgentSteps::Unbounded,
        subagent_step_limit: MaxAgentSteps::Unbounded,
        turn_tokens: trogonai_harness_config::MaxTurnTokens::Unbounded,
        max_tool_result_bytes: OutputLimit::DEFAULT,
        fast_mode: false,
        provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
        effort: ReasoningEffort::Auto,
        first_call_tool_choice: ToolChoice::Auto,
        permission_mode: PermissionMode::Auto,
        permission_rules: PermissionRuleSet::new(Vec::new()),
        session_grants: SessionGrants::new(),
    };
    ActiveSessionState::detached(
        SessionId::new("test-session").expect("valid session id"),
        SessionLog::absent(),
        settings,
        SessionRuntime::new(8),
        Rc::new(mcp_session_seams()),
        Rc::new(NoCommitter),
    )
}

/// A [`McpSessionSeams`] with no real credential backend behind it, for a
/// fixture that never actually reaches a server.
fn mcp_session_seams() -> McpSessionSeams {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let http = Arc::new(OfflineTransport);
    McpSessionSeams {
        credentials: CredentialStore::new(
            PrivateStore::new(MemoryPrivateDir::new()),
            Arc::new(NoSecretStore),
            Arc::new(clock.clone()),
            Arc::new(timer.clone()),
        ),
        authorizer: Authorizer::new(http, Arc::new(clock), Arc::new(timer), Arc::new(FixedEntropy::zeroed())),
        credential_budget: Duration::from_secs(1),
        limits: Limits::default(),
        app_version: "test".to_owned(),
    }
}

/// Entropy that fills each draw from a seed one higher than the last, so
/// every id a test generates differs from the one before it.
struct SequenceEntropy(std::sync::atomic::AtomicU8);

impl trogonai_harness_host::Entropy for SequenceEntropy {
    fn fill(&self, buf: &mut [u8]) {
        let seed = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for (index, byte) in buf.iter_mut().enumerate() {
            *byte = seed.wrapping_add(index as u8);
        }
    }
}

/// Entropy that draws a different value every time, for tests about which
/// frames share an id: a fixed source would make every id match.
pub(crate) fn distinct_entropy() -> Arc<dyn trogonai_harness_host::Entropy> {
    Arc::new(SequenceEntropy(std::sync::atomic::AtomicU8::new(1)))
}

/// A turn on an active session whose host draws a different id every time,
/// for tests about which messages share an id.
pub(crate) fn turn_with_distinct_ids(
    request: &crate::prompt_seam::PromptRequest,
) -> crate::prompt::context::AcpContext<OfflineTransport> {
    turn_writing_with_distinct_ids(Collected::default(), request)
}

/// [`turn_with_distinct_ids`], writing its frames to `sink`.
pub(crate) fn turn_writing_with_distinct_ids(
    sink: Collected,
    request: &crate::prompt_seam::PromptRequest,
) -> crate::prompt::context::AcpContext<OfflineTransport> {
    let mut state = server_state_writing(sink);
    state.active_session = Some(active_session());
    Rc::get_mut(&mut state.host)
        .expect("a unique host for this test")
        .entropy = distinct_entropy();
    let handles = state.prompt_handles().expect("a session to run in");
    crate::prompt::context::AcpContext::new(
        handles,
        crate::prompt::context::CapturedTurnPolicy::captured_from(request),
    )
}

/// A ready MCP server named `name` that published `tools`, each as
/// `mcp__{name}__{tool}` with an empty schema.
pub(crate) fn mcp_server_with_tools(name: &str, tools: &[&str]) -> McpServer {
    let mut server = McpServer::configured(ServerConfig {
        name: name.to_owned(),
        ..ServerConfig::default()
    });
    server.state = McpServerState::Ready;
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.tools = tools
        .iter()
        .map(|tool| McpTool {
            server_name: name.to_owned(),
            original_name: (*tool).to_owned(),
            prefixed_name: format!("mcp__{name}__{tool}"),
            title: None,
            description: String::new(),
            input_schema_json: "{}".to_owned(),
            output_schema_json: None,
            icons_json: None,
            annotations_json: None,
            metadata_json: None,
            tags: Vec::new(),
            search_text: String::new(),
            server_instructions: None,
        })
        .collect();
    server
}

/// A `read_file` titled after the path it reads, the way the shipped one is.
pub struct LabelledReadFile;

#[async_trait(?Send)]
impl trogonai_harness_contracts::Tool for LabelledReadFile {
    fn spec(&self) -> &trogonai_harness_contracts::ToolSpec {
        static SPEC: std::sync::OnceLock<trogonai_harness_contracts::ToolSpec> = std::sync::OnceLock::new();
        SPEC.get_or_init(|| trogonai_harness_contracts::ToolSpec {
            name: trogonai_harness_types::ToolName::new("read_file").expect("a tool name"),
            description: "Reads a file".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
            permission_target: trogonai_harness_contracts::PermissionTarget::default(),
            permission_category: None,
        })
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
        _context: &trogonai_harness_contracts::ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        unreachable!("a title never runs the tool")
    }

    fn presentation(&self) -> trogonai_harness_contracts::presentation::CallPresentation {
        trogonai_harness_contracts::presentation::CallPresentation::new(trogonai_harness_types::ToolActivityKind::Read)
            .labelled("Reading", "Read")
            .naming(trogonai_harness_contracts::presentation::LabelArgKind::Path, "")
    }
}
