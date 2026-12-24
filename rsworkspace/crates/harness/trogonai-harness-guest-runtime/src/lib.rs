//! Headless trogonai ACP server as a WASI 0.3 component.

#![deny(unsafe_code)]

use bindings::trogonstack::trogonai_invocation::types::Capability;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::future::IntoFuture;
use std::path::PathBuf;
use std::pin::pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use trogonai_harness_acp::embedding::{FastModeChoice, ModelPreferences};
use trogonai_harness_auth::{CatalogAccess, CatalogPublicOnly};
use trogonai_harness_contracts::{
    HostToolConcurrency, HostToolEffect, HostToolExecutionPolicy, HostToolReplayPolicy, ToolConcurrencyCapacity,
};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::future::Either;
use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink, Reader};
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::prompt_seam::{PromptError, PromptHandler, PromptHandles, PromptRequest, TerminalOutcome};
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_acp::server::{ServerHost, ServerState};
use trogonai_harness_acp::wasm_sessions::{
    SessionEntry, StoreError, StoredSession, WasmSessionBackend, WasmSessionStore,
};
use trogonai_harness_agent::builtin_prompt::{AgentDefinition, DefinitionPart};
use trogonai_harness_agent::context_contract::Registry as ContextRegistry;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::{
    ApprovalPolicy, CallPresentation, FileRead, LabelArgKind, PermissionTarget, ToolError, ToolObservations,
    ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::entropy::Entropy;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport, Method, ResponseBody};
use trogonai_harness_host::http_redirect::{RedirectStep, redirect_step};
use trogonai_harness_host::secrets::{LaunchOutcome, NoSecretStore, UrlOpener};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Capabilities, Host, TerminalSupport};
use trogonai_harness_session::durable_state::{DecodeLimits, DurableSessionState};
use trogonai_harness_session::durable_state_codec::decode_state;

use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::prompt_history::AppendOutcome;
use trogonai_harness_session::session_envelope::{
    ImageRestoreNotice, cap_session_images, decode_session_envelope, encode_component_state, encode_session_envelope,
};
use trogonai_harness_tooling::argument_mapping::ArgumentMapping;
use trogonai_harness_tooling::host_tool_runtime::{
    HostFileMutation, HostToolDefinition, HostToolExecutor, HostToolInvocation, HostToolRuntime, bind_result_to_call,
};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::{
    Progress, ProviderRequest, ProviderResponse, SearchProvider, SearchProviderError, WebSearchPolicy, builtin_mode_set,
};
use trogonai_harness_types::{
    ContentHash, ModelId, ReadCoverage, SessionId, ToolActivityKind, ToolCallId, ToolImage, ToolLinkedResource,
    ToolName, ToolOutputFragment, ToolStructuredContent, ToolUsage, UnixMillis,
};
use wit_bindgen::rt::async_support::{FutureReader, StreamReader, StreamResult, StreamWriter};

use bindings::trogonstack::trogonai::host_tools::{RichContent, ToolCall};
use bindings::trogonstack::trogonai::prompt_history::HistoryError;
use bindings::trogonstack::trogonai::session_store::SessionError;
use bindings::trogonstack::trogonai::url_opener::OpenOutcome;
use bindings::trogonstack::trogonai_tool::types as wit_tool;
use bindings::wasi::http::types::{
    ErrorCode as WasiHttpError, Fields as WasiFields, Method as WasiMethod, Request as WasiRequest,
    Response as WasiResponse, Scheme as WasiScheme,
};

use constants::{
    COMPONENT_CONFIG_ID, DEFAULT_MODEL, MAX_SESSION_BYTES, MAX_SESSION_IMAGE_BYTES, MAX_STORED_HISTORY_TURNS,
};

#[path = "../../../../wasm-shared/context_adapter.rs"]
mod context_adapter;
#[path = "../../../../wasm-shared/wasi_clock.rs"]
mod wasi_clock;
use wasi_clock::{WasiClock, WasiTimer};
#[cfg(feature = "durable-worker")]
mod durable_store;
#[cfg(feature = "durable-worker")]
mod durable_worker;
#[cfg(feature = "embed")]
mod embedding;
mod host_provider;
mod language_services;
mod mcp_broker;
mod script_sandbox;
pub mod session_writer;
mod telemetry_sink;

#[allow(unsafe_code)]
mod bindings;
mod constants;

type LifecycleError = bindings::exports::trogonstack::trogonai::core_lifecycle::LifecycleError;
type OutputQueue = Arc<PendingOutput>;

#[derive(Default)]
struct PendingOutput {
    frames: Mutex<VecDeque<String>>,
    ready: futures_util::task::AtomicWaker,
}

thread_local! {
    static RUNTIME: RefCell<Option<ComponentRuntime>> = const { RefCell::new(None) };
    static INITIALIZED: Cell<bool> = const { Cell::new(false) };
}

struct ComponentRuntime {
    #[cfg(feature = "durable-bound-worker")]
    profile: host_provider::BoundRequestProfile,
    state: ServerState<WasiHttpTransport>,
    output: OutputQueue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimeError {
    AlreadyInitialized,
    NotInitialized,
    InvalidConfiguration,
}

fn map_lifecycle_error(error: RuntimeError) -> LifecycleError {
    match error {
        RuntimeError::AlreadyInitialized => LifecycleError::AlreadyInitialized,
        RuntimeError::NotInitialized => LifecycleError::NotInitialized,
        RuntimeError::InvalidConfiguration => LifecycleError::InvalidConfiguration,
    }
}

async fn initialize(configuration: Option<Vec<u8>>) -> Result<(), RuntimeError> {
    if INITIALIZED.with(Cell::get) {
        return Err(RuntimeError::AlreadyInitialized);
    }

    let runtime = create_runtime(configuration).await?;
    RUNTIME.with(|slot| *slot.borrow_mut() = Some(runtime));
    INITIALIZED.with(|initialized| initialized.set(true));
    Ok(())
}

async fn create_runtime(configuration: Option<Vec<u8>>) -> Result<ComponentRuntime, RuntimeError> {
    create_runtime_in_environment(
        configuration,
        bindings::wasi::cli::environment::get_environment()
            .into_iter()
            .collect::<MapEnvironment>(),
        true,
    )
    .await
}

async fn create_runtime_in_environment(
    configuration: Option<Vec<u8>>,
    environment: MapEnvironment,
    persist_model: bool,
) -> Result<ComponentRuntime, RuntimeError> {
    let configuration = resolve_configuration(configuration).await;
    let default_model = parse_default_model(configuration.as_deref())?;
    let permission_mode = configured_permission_mode(configuration.as_deref())?;
    let permission_rules = configured_permission_rules(configuration.as_deref())?;
    #[cfg(feature = "durable-bound-worker")]
    let profile = host_provider::BoundRequestProfile::parse(configuration.as_deref())
        .map_err(|_| RuntimeError::InvalidConfiguration)?;
    #[cfg(feature = "durable-bound-worker")]
    let stream_provider = host_provider::required_bound_provider(profile.clone())
        .await
        .map_err(|_| RuntimeError::InvalidConfiguration)?;
    if persist_model {
        persist_default_model(&default_model).await;
    }
    let workspace_result = bindings::trogonstack::trogonai::workspace::info().await;
    let workspace = workspace_result.ok().flatten();
    let workspace_root = workspace
        .as_ref()
        .map_or_else(|| PathBuf::from("/workspace"), |info| PathBuf::from(&info.root));
    if bindings::trogonstack::trogonai::prompt_history::available()
        && bindings::trogonstack::trogonai::prompt_history::recent(workspace_root.to_string_lossy().into_owned(), 100)
            .await
            .is_err()
    {
        write_stderr("trogonai-agent: prompt history is unavailable\n").await;
    }

    let clock: Arc<dyn Clock> = Arc::new(WasiClock::new());
    let timer: Arc<dyn Timer> = Arc::new(WasiTimer);
    let entropy: Arc<dyn Entropy> = Arc::new(WasiEntropy);
    let tracer = Arc::new(Tracer::new(Arc::clone(&clock)));
    let transport = WasiHttpTransport;
    let resolved_credential = ResolvedCredential::unresolved();
    let gateway_provider = GatewayProvider::new(transport, resolved_credential.clone());
    let secret_store = NoSecretStore;
    let definitions = host_tool_definitions().await.unwrap_or_default();
    let split = trogonai_harness_tooling::split_host_definitions(definitions)
        .map_err(|_| RuntimeError::InvalidConfiguration)?;
    let host_tools =
        HostToolRuntime::from_definitions(split.host, Arc::new(WitHostToolExecutor::new(Arc::clone(&clock)))).ok();
    let read_only = host_tools.as_ref().map_or_else(
        trogonai_harness_tooling::ReadOnlyTools::none,
        HostToolRuntime::read_only_names,
    );
    let mut tool_registry = trogonai_harness_tooling::Registry::new();
    if let Some(runtime) = host_tools {
        runtime
            .register_into(&mut tool_registry)
            .map_err(|_| RuntimeError::InvalidConfiguration)?;
    }
    for descriptor in split.provider {
        match descriptor.name() {
            trogonai_harness_tooling::ProviderToolName::WebSearch => {
                if host_provider::supports_web_search(&default_model).await {
                    #[allow(
                        clippy::arc_with_non_send_sync,
                        reason = "the component and its imported resources are driven on one guest executor"
                    )]
                    let search_tool = Arc::new(trogonai_harness_tools::WebSearchTool::new().searching_with(Arc::new(
                        trogonai_harness_tooling::WebSearchRuntime::new(
                            Arc::new(UnavailableSearchProvider::default()),
                            Arc::clone(&tracer),
                        ),
                    )));
                    tool_registry
                        .register(search_tool)
                        .map_err(|_| RuntimeError::InvalidConfiguration)?;
                }
            }
        }
    }
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the component and its imported resources are driven on one guest executor"
    )]
    let mcp_broker: Option<Arc<dyn trogonai_harness_acp::mcp_broker::AcpMcpBroker>> =
        mcp_available().then(|| Arc::new(mcp_broker::WitMcpBroker::new()) as Arc<_>);
    // Code mode needs both a sandbox to run the program in and something for it
    // to call, MCP tools or the language servers' lsp tool, so a host offering
    // only the sandbox gets neither. ACP offers the tool once the session has a
    // broker or language servers, and the host a sandbox.
    let languages = language_services::available();
    let scripts: Option<Arc<dyn trogonai_harness_host::script_sandbox::ScriptSandbox>> =
        ((mcp_broker.is_some() || languages) && script_sandbox::available())
            .then(|| Arc::new(script_sandbox::WitScriptSandbox) as Arc<_>);
    if let Some(broker) = mcp_broker.as_ref() {
        let catalog: Arc<dyn trogonai_harness_mcp::runtime::DynamicToolCatalog> = broker.clone();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "Registry requires Arc<dyn Tool>; the component and imported broker run on one guest executor"
        )]
        let search_tool =
            Arc::new(trogonai_harness_tools::mcp_meta::McpSearchToolsTool::new().searching(catalog.clone()));
        tool_registry
            .register(search_tool)
            .map_err(|_| RuntimeError::InvalidConfiguration)?;
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "Registry requires Arc<dyn Tool>; the component and imported broker run on one guest executor"
        )]
        let select_tool = Arc::new(trogonai_harness_tools::mcp_meta::McpSelectToolTool::new().selecting(catalog));
        tool_registry
            .register(select_tool)
            .map_err(|_| RuntimeError::InvalidConfiguration)?;
    }

    #[cfg(not(feature = "durable-bound-worker"))]
    let stream_provider = host_provider::provider();
    let mut cfg = LaunchConfig::new(
        default_model,
        MaxAgentSteps::from_count(64),
        0,
        ChatUrl::default(),
        "/coding-agent/v1/models",
        gateway_provider,
        Box::new(secret_store),
        host_agent_definition().await?.policy(),
        ContextRegistry::new(Arc::new(context_adapter::WitContextProvider::new(Arc::clone(&clock)))),
        builtin_mode_set(read_only),
        0,
        0,
        0,
        0,
        OutputLimit::DEFAULT,
        OutputLimit::DEFAULT,
        100,
    )
    .with_allow_acp_mcp(false)
    .with_allow_native_tools(true)
    .with_tool_registry(tool_registry)
    .with_workspace_root_override(workspace_root.clone())
    .with_stream_provider(stream_provider)
    .with_model_catalog(host_provider::model_catalog());
    if let Some(home) = workspace.map(|info| PathBuf::from(info.home)) {
        cfg = cfg.with_home_override(home);
    }
    // Applied where every world builds its runtime, so the lifecycle worlds
    // enforce a stated mode and stated rules instead of accepting the
    // document and opening their sessions without them.
    if let Some(mode) = permission_mode {
        cfg.permission_override = Some(mode);
    }
    if let Some(rules) = permission_rules {
        cfg.run_permission_rules = Some(rules);
    }

    let directories: Arc<dyn trogonai_harness_host::DirectoryTree> = Arc::new(
        trogonai_harness_host::workspace_directories::WorkspaceDirectories::new(workspace_root.clone()),
    );
    let files: Arc<dyn trogonai_harness_host::fs::FileSystem> = Arc::new(
        trogonai_harness_host::workspace_root_files::WorkspaceRootFiles::new(workspace_root),
    );
    let platform = Host::builder(
        Capabilities {
            os_sandbox: false,
            background_processes: false,
            url_open: true,
            native_url_open: false,
            terminal: TerminalSupport::Unsupported,
        },
        Arc::clone(&clock),
        Arc::clone(&files),
        Arc::new(transport),
        Arc::new(secret_store),
        Arc::new(WitUrlOpener),
    )
    .with_clipboard(Arc::new(WitClipboard))
    .with_directories(directories)
    .with_optional_script_sandbox(scripts)
    .build();
    let managed_executions = Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
        None,
        Arc::clone(&clock),
        Arc::clone(&timer),
        trogonai_harness_acp::server::current_target_os(),
    ));
    let server_host = ServerHost {
        clock,
        timer,
        entropy,
        files,
        environment: Arc::new(environment),
        cancel: CancelToken::new(),
        tracer,
        home: None,
        search: Arc::new(UnavailableSearchProvider::default()),
        log_options: SessionLogOptions::default(),
        platform,
        managed_executions,
        login_shell: None,
        usage_ledger: None,
        language: languages.then(language_services::opener),
        // The core world imports no contract checker yet, so a contract is
        // refused here as unavailable rather than held to nothing.
        contract_checker: None,
        telemetry: telemetry_sink::host_sink(),
    };
    let output = Arc::new(PendingOutput::default());
    let mut state = ServerState::new_with_resolved_credential(
        cfg,
        Box::new(QueuedOutput(Arc::clone(&output))),
        server_host,
        resolved_credential,
    )
    // The host that instantiated this component is its only ACP peer.
    .with_libtrogonai_capabilities();
    if let Some(broker) = mcp_broker {
        state = state.with_mcp_broker(broker);
    }
    if let Ok(catalog) = host_provider::declared_catalog().await {
        state.connection.borrow_mut().capability_resolver.adopt(
            catalog,
            trogonai_harness_types::ProviderId::Gateway,
            CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential),
            state.host.clock.as_ref(),
        );
    }
    Ok(ComponentRuntime {
        state,
        output,
        #[cfg(feature = "durable-bound-worker")]
        profile,
    })
}

pub(crate) fn mcp_available() -> bool {
    bindings::trogonstack::trogonai_invocation::capability_discovery::catalog()
        .operations
        .into_iter()
        .any(|state| state.operation == Capability::McpClient && state.declared && state.granted && state.available)
}

async fn run() -> Result<(), RuntimeError> {
    let runtime = RUNTIME
        .with(|slot| slot.borrow_mut().take())
        .ok_or(RuntimeError::NotInitialized)?;
    let (stdin, _stdin_result) = bindings::wasi::cli::stdin::read_via_stream();
    let (stdout_writer, stdout_reader) = bindings::byte_stream();
    let _stdout_result = bindings::wasi::cli::stdout::write_via_stream(stdout_reader);
    let mut source = WasiStdio::new(stdin, stdout_writer, runtime.output);
    let backend = Rc::new(
        WasmSessionBackend::new(WitSessionStore::default())
            .with_subagent_backend_factory(Rc::new(backend_family::WasmBackendFactory)),
    );
    let handler = Rc::new(WitPromptHistoryHandler);
    let mut state = runtime.state;
    state.serve_async(Reader::new(source.by_ref()), backend, handler).await;
    source.flush().await;
    Ok(())
}

fn shutdown() -> Result<(), RuntimeError> {
    if !INITIALIZED.with(|initialized| initialized.replace(false)) {
        return Err(RuntimeError::NotInitialized);
    }
    RUNTIME.with(|slot| {
        slot.borrow_mut().take();
    });
    Ok(())
}

fn parse_default_model(configuration: Option<&[u8]>) -> Result<ModelId, RuntimeError> {
    let Some(bytes) = configuration else {
        return ModelId::new(DEFAULT_MODEL).map_err(|_| RuntimeError::InvalidConfiguration);
    };
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| RuntimeError::InvalidConfiguration)?;
    let model = value
        .get("defaultModel")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(DEFAULT_MODEL);
    ModelId::new(model).map_err(|_| RuntimeError::InvalidConfiguration)
}

/// The ordered rules a configuration's `permissionRules` states.
///
/// Each entry is `{"permission", "pattern", "action"}`, the same fields a
/// stored rule has. They follow the configured rules, so the last matching
/// rule wins and a configured deny is never dropped. The session's own gate
/// applies them against resolved targets, so a host
/// never has to guess a call's target. `None` when the key is absent; an
/// empty or mistyped entry is refused rather than dropped, so a rule a
/// host meant to deny with can never silently vanish.
fn parse_permission_rules(
    configuration: &serde_json::Value,
) -> Result<Option<trogonai_harness_permissions::PermissionRuleSet>, RuntimeError> {
    let Some(value) = configuration.get("permissionRules") else {
        return Ok(None);
    };
    let rules: Vec<trogonai_harness_permissions::PermissionRule> =
        serde_json::from_value(value.clone()).map_err(|_| RuntimeError::InvalidConfiguration)?;
    if rules
        .iter()
        .any(|rule| rule.permission.as_str().trim().is_empty() || rule.pattern.as_str().trim().is_empty())
    {
        return Err(RuntimeError::InvalidConfiguration);
    }
    Ok(Some(trogonai_harness_permissions::PermissionRuleSet::new(rules)))
}

/// The permission mode a configuration's `permissionMode` states.
///
/// It takes the place of the mode settings and the environment would have
/// chosen, so a host that knows the mode its user saved elsewhere can have
/// the session enforce it. `None` when the key is absent; a value that
/// names no mode is refused rather than ignored, so a session never opens
/// under a more permissive mode than the one its host asked for.
fn parse_permission_mode(
    configuration: &serde_json::Value,
) -> Result<Option<trogonai_harness_contracts::PermissionMode>, RuntimeError> {
    let Some(value) = configuration.get("permissionMode") else {
        return Ok(None);
    };
    value
        .as_str()
        .and_then(trogonai_harness_contracts::PermissionMode::parse)
        .map(Some)
        .ok_or(RuntimeError::InvalidConfiguration)
}

/// The permission rules stated by the configuration document a runtime is
/// built from, in whichever world builds it.
fn configured_permission_rules(
    configuration: Option<&[u8]>,
) -> Result<Option<trogonai_harness_permissions::PermissionRuleSet>, RuntimeError> {
    let Some(bytes) = configuration else {
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| RuntimeError::InvalidConfiguration)?;
    parse_permission_rules(&value)
}

/// The permission mode stated by the configuration document a runtime is
/// built from, in whichever world builds it.
fn configured_permission_mode(
    configuration: Option<&[u8]>,
) -> Result<Option<trogonai_harness_contracts::PermissionMode>, RuntimeError> {
    let Some(bytes) = configuration else {
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| RuntimeError::InvalidConfiguration)?;
    parse_permission_mode(&value)
}

#[cfg_attr(not(feature = "embed"), allow(dead_code))]
fn parse_model_preferences(
    configuration: Option<&[u8]>,
) -> Result<trogonai_harness_acp::embedding::ModelPreferences, RuntimeError> {
    let Some(bytes) = configuration else {
        return Ok(ModelPreferences::default());
    };
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| RuntimeError::InvalidConfiguration)?;
    let effort = match value.get("reasoningEffort") {
        None | Some(serde_json::Value::Null) => trogonai_harness_types::ReasoningEffort::default(),
        Some(serde_json::Value::String(name)) => name.parse().map_err(|_| RuntimeError::InvalidConfiguration)?,
        Some(_) => return Err(RuntimeError::InvalidConfiguration),
    };
    let fast = match value.get("fast") {
        None | Some(serde_json::Value::Null | serde_json::Value::Bool(false)) => FastModeChoice::Off,
        Some(serde_json::Value::Bool(true)) => FastModeChoice::On,
        Some(_) => return Err(RuntimeError::InvalidConfiguration),
    };
    Ok(ModelPreferences { effort, fast })
}

/// The agent definition the host serves, part by part.
///
/// The component has no prompt of its own: a part the host does not serve is
/// left out, so a host that serves nothing runs it with no system prompt and
/// no turn guidance. Any error stops startup instead: a host that was meant to
/// serve a definition and could not must not leave the agent running a
/// different one without anyone noticing.
async fn host_agent_definition() -> Result<AgentDefinition, RuntimeError> {
    let mut definition = AgentDefinition::empty();
    for part in DefinitionPart::ALL {
        let served = bindings::trogonstack::trogonai::definitions::get(part.name().to_owned())
            .await
            .map_err(|_| RuntimeError::InvalidConfiguration)?;
        if let Some(text) = served {
            definition = definition.with_part(part, text);
        }
    }
    Ok(definition)
}

async fn resolve_configuration(explicit: Option<Vec<u8>>) -> Option<Vec<u8>> {
    if explicit.is_some() {
        return explicit;
    }
    bindings::trogonstack::trogonai::config_store::get(COMPONENT_CONFIG_ID.to_owned())
        .await
        .ok()
        .flatten()
}

/// The configuration document that names `model` as the default.
pub(crate) fn default_model_configuration(model: &ModelId) -> Result<Vec<u8>, serde_json::Error> {
    let mut document = serde_json::Map::new();
    document.insert(
        "defaultModel".to_owned(),
        serde_json::Value::String(model.as_str().to_owned()),
    );
    serde_json::to_vec(&document)
}

async fn persist_default_model(model: &ModelId) {
    let Ok(bytes) = default_model_configuration(model) else {
        return;
    };
    let _ = bindings::trogonstack::trogonai::config_store::set(COMPONENT_CONFIG_ID.to_owned(), bytes).await;
}

async fn host_tool_definitions() -> Option<Vec<HostToolDefinition>> {
    let definitions = bindings::trogonstack::trogonai::host_tools::list_tools()
        .await
        .unwrap_or_default();
    definitions
        .into_iter()
        .map(host_tool_definition)
        .collect::<Option<Vec<_>>>()
}

fn host_execution_policy(
    policy: Option<bindings::trogonstack::trogonai_tool::types::HostExecutionPolicy>,
) -> Option<trogonai_harness_contracts::HostToolExecutionPolicy> {
    let Some(policy) = policy else {
        return Some(HostToolExecutionPolicy::default());
    };
    let effect = match policy.effect {
        wit_tool::HostEffect::Unknown => HostToolEffect::Unknown,
        wit_tool::HostEffect::ReadOnly => HostToolEffect::ReadOnly,
        wit_tool::HostEffect::Write => HostToolEffect::Write,
    };
    let replay = match policy.replay {
        wit_tool::HostReplayPolicy::Never => HostToolReplayPolicy::Never,
        wit_tool::HostReplayPolicy::Idempotent => HostToolReplayPolicy::Idempotent,
    };
    let concurrency = match policy.concurrency {
        None => HostToolConcurrency::host_default(effect, replay),
        Some(wit_tool::HostConcurrency::Serial) => HostToolConcurrency::Serial,
        Some(wit_tool::HostConcurrency::BoundedRead(capacity)) => {
            HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::new(usize::try_from(capacity).ok()?).ok()?)
        }
    };
    HostToolExecutionPolicy::new(effect, concurrency, replay).ok()
}

fn host_tool_definition(
    definition: bindings::trogonstack::trogonai_tool::types::Definition,
) -> Option<HostToolDefinition> {
    let presentation = CallPresentation::new(match definition.presentation.activity {
        wit_tool::ActivityKind::Read => ToolActivityKind::Read,
        wit_tool::ActivityKind::Listing => ToolActivityKind::List,
        wit_tool::ActivityKind::Write => ToolActivityKind::Write,
        wit_tool::ActivityKind::Edit => ToolActivityKind::Edit,
        wit_tool::ActivityKind::Open => ToolActivityKind::Open,
        wit_tool::ActivityKind::Command => ToolActivityKind::Command,
        wit_tool::ActivityKind::Subagent => ToolActivityKind::Subagent,
        wit_tool::ActivityKind::Ask => ToolActivityKind::Ask,
    })
    .labelled(
        definition.presentation.action_label,
        definition.presentation.completed_action_label,
    )
    .naming(
        match definition.presentation.label_arg_kind {
            wit_tool::LabelArgKind::None => LabelArgKind::None,
            wit_tool::LabelArgKind::Name => LabelArgKind::Name,
            wit_tool::LabelArgKind::Path => LabelArgKind::Path,
            wit_tool::LabelArgKind::Pattern => LabelArgKind::Pattern,
            wit_tool::LabelArgKind::Url => LabelArgKind::Url,
            wit_tool::LabelArgKind::Command => LabelArgKind::Command,
            wit_tool::LabelArgKind::Description => LabelArgKind::Description,
            wit_tool::LabelArgKind::Source => LabelArgKind::Source,
            wit_tool::LabelArgKind::ResourceName => LabelArgKind::Resource,
            wit_tool::LabelArgKind::OldPath => LabelArgKind::OldPath,
            wit_tool::LabelArgKind::Action => LabelArgKind::Action,
            wit_tool::LabelArgKind::Query => LabelArgKind::Query,
            wit_tool::LabelArgKind::Server => LabelArgKind::Server,
            wit_tool::LabelArgKind::Selector => LabelArgKind::Selector,
            wit_tool::LabelArgKind::SessionId => LabelArgKind::SessionId,
        },
        definition.presentation.label_arg_default,
    );
    Some(HostToolDefinition {
        spec: ToolSpec {
            name: ToolName::new(definition.name).ok()?,
            description: definition.description,
            input_schema: serde_json::from_str(&definition.input_schema_json).ok()?,
            risk: match definition.risk {
                wit_tool::Risk::ReadOnly => ToolRisk::ReadOnly,
                wit_tool::Risk::Reversible => ToolRisk::Reversible,
                wit_tool::Risk::Irreversible => ToolRisk::Irreversible,
            },
            permission_target: match definition.permission_target {
                wit_tool::PermissionTarget::ToolName => PermissionTarget::ToolName,
                wit_tool::PermissionTarget::PathExisting => PermissionTarget::PathExisting,
                wit_tool::PermissionTarget::PathOptionalExisting => PermissionTarget::PathOptionalExisting,
                wit_tool::PermissionTarget::PathCreateParent => PermissionTarget::PathCreateParent,
                wit_tool::PermissionTarget::PathExistingParent => PermissionTarget::PathExistingParent,
                wit_tool::PermissionTarget::CommandCwd => PermissionTarget::CommandCwd,
                wit_tool::PermissionTarget::Url => PermissionTarget::Url,
            },
            permission_category: None,
        },
        approval_policy: match definition.approval_policy {
            wit_tool::ApprovalPolicy::Standard => ApprovalPolicy::Standard,
            wit_tool::ApprovalPolicy::AskOnly => ApprovalPolicy::AskOnly,
            wit_tool::ApprovalPolicy::AutoDenyOnAsk => ApprovalPolicy::AutoDenyOnAsk,
        },
        requires_approval: definition.requires_approval,
        available: definition.available,
        provider_executed: definition.provider_executed,
        runs_in_parallel: definition.runs_in_parallel,
        execution_policy: host_execution_policy(definition.execution_policy)?,
        advertised: definition.advertised,
        guidance: definition.guidance,
        presentation,
        file_mutation: definition.file_mutation.map(|mutation| match mutation {
            wit_tool::FileMutation::Write => HostFileMutation::Write,
            wit_tool::FileMutation::Edit => HostFileMutation::Edit,
            wit_tool::FileMutation::CreateDirectory => HostFileMutation::CreateDirectory,
            wit_tool::FileMutation::Remove => HostFileMutation::Remove,
            wit_tool::FileMutation::Rename => HostFileMutation::Rename,
            wit_tool::FileMutation::Copy => HostFileMutation::Copy,
        }),
        arguments: ArgumentMapping::default(),
    })
}

async fn write_stderr(message: &str) {
    let (mut writer, reader) = bindings::byte_stream();
    let completion = bindings::wasi::cli::stderr::write_via_stream(reader);
    let remaining = writer.write_all(message.as_bytes().to_vec()).await;
    drop(writer);
    let _ = (completion, remaining);
}

#[derive(Clone)]
struct QueuedOutput(OutputQueue);

impl FrameSink for QueuedOutput {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        self.0
            .frames
            .lock()
            .map_err(|_| "stdout queue poisoned".to_owned())?
            .push_back(frame.to_owned());
        self.0.ready.wake();
        Ok(())
    }
}

struct WasiStdio {
    stdin: StreamReader<u8>,
    stdout: StreamWriter<u8>,
    output: OutputQueue,
}

impl WasiStdio {
    fn new(stdin: StreamReader<u8>, stdout: StreamWriter<u8>, output: OutputQueue) -> Self {
        Self { stdin, stdout, output }
    }

    fn by_ref(&mut self) -> WasiStdioRef<'_> {
        WasiStdioRef(self)
    }

    async fn flush(&mut self) {
        Self::flush_output(&mut self.stdout, &self.output).await;
    }

    async fn flush_output(stdout: &mut StreamWriter<u8>, output: &PendingOutput) {
        loop {
            let frame = output.frames.lock().ok().and_then(|mut queue| queue.pop_front());
            let Some(frame) = frame else {
                break;
            };
            if !stdout.write_all(frame.into_bytes()).await.is_empty() {
                break;
            }
        }
    }
}

struct WasiStdioRef<'a>(&'a mut WasiStdio);

#[async_trait(?Send)]
impl AsyncByteSource for WasiStdioRef<'_> {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        self.0.flush().await;
        if destination.is_empty() {
            return 0;
        }
        let WasiStdio { stdin, stdout, output } = &mut *self.0;
        let reading = stdin.read(Vec::with_capacity(destination.len()));
        futures_util::pin_mut!(reading);
        loop {
            let available = futures_util::future::poll_fn(|cx| {
                output.ready.register(cx.waker());
                match output.frames.lock() {
                    Ok(frames) if frames.is_empty() => std::task::Poll::Pending,
                    _ => std::task::Poll::Ready(()),
                }
            });
            futures_util::pin_mut!(available);
            match futures_util::future::select(reading.as_mut(), available).await {
                futures_util::future::Either::Left(((_status, bytes), _)) => {
                    let count = bytes.len().min(destination.len());
                    destination[..count].copy_from_slice(&bytes[..count]);
                    return count;
                }
                futures_util::future::Either::Right(((), _)) => {
                    WasiStdio::flush_output(stdout, output).await;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct WasiEntropy;

impl Entropy for WasiEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        let random = bindings::wasi::random::random::get_random_bytes(bytes.len() as u64);
        assert_eq!(random.len(), bytes.len(), "WASI returned incomplete entropy");
        bytes.copy_from_slice(&random);
    }
}

#[derive(Debug, Clone, Copy)]
struct WasiHttpTransport;

#[async_trait]
impl HttpTransport for WasiHttpTransport {
    /// Sends `request`, following redirects the way the native client does;
    /// the WASI client itself answers with the redirect.
    async fn send(&self, mut request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let mut followed = 0;
        loop {
            let response = send_once(&request).await?;
            let location = response.headers.get("location").map(String::as_str);
            match redirect_step(&request, response.status, location, followed) {
                RedirectStep::Deliver => return Ok(response),
                RedirectStep::Follow(next) => {
                    drop(response);
                    request = next;
                    followed += 1;
                }
                RedirectStep::Refuse(error) => return Err(error),
            }
        }
    }
}

/// One exchange: sends `request` and resolves once the response head arrives.
async fn send_once(request: &HttpRequest) -> Result<HttpResponse, HttpError> {
    let (scheme, authority, path) = split_url(&request.url)?;
    let headers = request
        .headers
        .iter()
        .map(|(name, value)| (name.clone(), value.as_bytes().to_vec()))
        .collect::<Vec<_>>();
    let fields = WasiFields::from_list(&headers).map_err(|error| HttpError::InvalidRequest(error.to_string()))?;
    let (body_writer, body_reader) = request.body.as_ref().map_or((None, None), |body| {
        let (writer, reader) = bindings::byte_stream();
        (Some((writer, body.to_vec())), Some(reader))
    });
    let (outgoing, transmitted) = WasiRequest::new(fields, body_reader, bindings::empty_trailers_future(), None);
    outgoing
        .set_method(&map_method(request.method))
        .map_err(|()| HttpError::InvalidRequest("invalid method".to_owned()))?;
    outgoing
        .set_scheme(Some(&scheme))
        .map_err(|()| HttpError::InvalidRequest("invalid URL scheme".to_owned()))?;
    outgoing
        .set_authority(Some(&authority))
        .map_err(|()| HttpError::InvalidRequest("invalid URL authority".to_owned()))?;
    outgoing
        .set_path_with_query(Some(&path))
        .map_err(|()| HttpError::InvalidRequest("invalid URL path".to_owned()))?;

    let response = if let Some((mut writer, body)) = body_writer {
        // The transmission verdict is raced against the response, never
        // awaited in turn: the host settles it only when the connection is
        // done, which for a streamed response is after the body this call has
        // yet to read. A verdict that arrives first (a refused body) is typed;
        // one that has not arrived is left to the response and its body.
        let send = pin!(bindings::wasi::http::client::send(outgoing));
        let transmitted = pin!(transmitted.into_future());
        let ((response, verdict), remaining) = futures_util::future::join(
            async move {
                match futures_util::future::select(send, transmitted).await {
                    Either::Left((response, _)) => (response, Ok(())),
                    Either::Right((verdict, send)) => (send.await, verdict),
                }
            },
            async move {
                let remaining = writer.write_all(body).await;
                drop(writer);
                remaining
            },
        )
        .await;
        request_transmission(remaining.len(), verdict)?;
        response
    } else {
        bindings::wasi::http::client::send(outgoing).await
    }
    .map_err(map_http_error)?;

    let status = response.get_status_code();
    let response_headers = response
        .get_headers()
        .copy_all()
        .into_iter()
        .filter_map(|(name, value)| {
            String::from_utf8(value)
                .ok()
                .map(|value| (name.to_ascii_lowercase(), value))
        })
        .collect::<BTreeMap<_, _>>();
    let (body, trailers) = WasiResponse::consume_body(response, bindings::finished_body_future());
    Ok(HttpResponse {
        status,
        headers: response_headers,
        body: response_body(body, trailers),
    })
}

fn split_url(url: &str) -> Result<(WasiScheme, String, String), HttpError> {
    let (scheme, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (WasiScheme::Https, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (WasiScheme::Http, rest)
    } else {
        return Err(HttpError::InvalidRequest("URL must be HTTP or HTTPS".to_owned()));
    };
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, "/".to_owned()), |(authority, path)| {
            (authority, format!("/{path}"))
        });
    if authority.is_empty() {
        return Err(HttpError::InvalidRequest("URL has no authority".to_owned()));
    }
    Ok((scheme, authority.to_owned(), path))
}

fn map_method(method: Method) -> bindings::wasi::http::types::Method {
    match method {
        Method::Get => WasiMethod::Get,
        Method::Post => WasiMethod::Post,
        Method::Put => WasiMethod::Put,
        Method::Delete => WasiMethod::Delete,
    }
}

fn map_http_error(error: bindings::wasi::http::types::ErrorCode) -> HttpError {
    match error {
        WasiHttpError::ConnectionTimeout
        | WasiHttpError::ConnectionReadTimeout
        | WasiHttpError::ConnectionWriteTimeout
        | WasiHttpError::HttpResponseTimeout => HttpError::Timeout,
        _ => HttpError::Transport {
            message: error.to_string(),
            possibly_delivered: true,
        },
    }
}

/// The verdict on a request body, from what the host said of its
/// transmission and how much of it was never even handed over.
///
/// A transmission error is typed like any other transport failure: the
/// timeouts are [`HttpError::Timeout`], the rest a transport error that may
/// have reached the server. A body the host stopped taking without reporting
/// an error is a transport error too; the server did not get what was sent.
fn request_transmission(unwritten: usize, transmitted: Result<(), WasiHttpError>) -> Result<(), HttpError> {
    transmitted.map_err(map_http_error)?;
    if unwritten > 0 {
        return Err(HttpError::Transport {
            message: format!("HTTP request body stream closed with {unwritten} bytes unwritten"),
            possibly_delivered: true,
        });
    }
    Ok(())
}

/// Adapts a WASI response body to the Rust contract.
///
/// The byte stream ending is not by itself the end of the body: the
/// completion future says whether the body finished or the connection failed
/// partway. A failure becomes the stream's final item so a truncated model
/// reply is not mistaken for a complete one.
fn response_body(
    body: StreamReader<u8>,
    trailers: FutureReader<Result<Option<bindings::wasi::http::types::Trailers>, WasiHttpError>>,
) -> ResponseBody {
    Box::pin(futures_util::stream::unfold(
        Some((body, trailers)),
        |state| async move {
            let (mut body, trailers) = state?;
            loop {
                let (status, bytes) = body.read(Vec::with_capacity(16 * 1024)).await;
                if !bytes.is_empty() {
                    return Some((Ok(Bytes::from(bytes)), Some((body, trailers))));
                }
                if !matches!(status, StreamResult::Complete(_)) {
                    break;
                }
            }
            body_completion_error(trailers.await).map(|error| (Err(error), None))
        },
    ))
}

/// The error a body ended with, if its completion reported one.
fn body_completion_error<T>(completion: Result<Option<T>, WasiHttpError>) -> Option<HttpError> {
    completion.err().map(map_http_error)
}

#[derive(Debug, Clone, Default)]
struct WitSessionStore {
    writer: Option<Rc<bindings::trogonstack::trogonai::session_writers::Writer>>,
    /// Image bytes resolved from artifact references during this process's
    /// prompts, keyed by the digest their `ImageAttachment` carries.
    pending_images: Rc<RefCell<BTreeMap<String, Vec<u8>>>>,
    /// Images named by the most recently loaded session that did not come
    /// back, named by digest, each with a reason a person can act on.
    pub(crate) restore_notices: Rc<RefCell<Vec<ImageRestoreNotice>>>,
}

#[async_trait(?Send)]
impl WasmSessionStore for WitSessionStore {
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        let loaded = match &self.writer {
            Some(writer) => Some(writer.load().await.map_err(map_session_error)?),
            None => bindings::trogonstack::trogonai::session_store::load(id.as_str().to_owned())
                .await
                .map_err(map_session_error)?,
        };
        loaded
            .map(|loaded| {
                let text = std::str::from_utf8(&loaded.value).map_err(|_| StoreError::InvalidUtf8)?;
                let (state_json, images, notices) = decode_session_envelope(text);
                let mut state = decode_state(
                    &state_json,
                    DecodeLimits {
                        max_history_turns: MAX_STORED_HISTORY_TURNS,
                        max_value_bytes: MAX_SESSION_BYTES,
                    },
                )
                .map_err(|_| StoreError::InvalidDurableState)?;
                if state.id != *id {
                    return Err(StoreError::InvalidSessionId);
                }
                state.component_images = images
                    .iter()
                    .map(|(digest, bytes)| (digest.clone(), Some(bytes.clone())))
                    .collect();
                for notice in &notices {
                    state.component_images.insert(notice.sha256_hex.clone(), None);
                }
                *self.pending_images.borrow_mut() = images;
                *self.restore_notices.borrow_mut() = notices;
                Ok(StoredSession {
                    state,
                    revision: trogonai_harness_types::hex::encode(&loaded.revision),
                })
            })
            .transpose()
    }

    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
        let encoded = encode_component_state(state).map_err(|_| StoreError::Malformed)?;
        let ordered: Vec<(String, Vec<u8>)> = {
            let pending = self.pending_images.borrow();
            state
                .image_attachments()
                .filter_map(|image| image.snapshot_sha256.as_ref())
                .filter_map(|sha256_hex| {
                    match state.component_images.get(sha256_hex) {
                        Some(bytes) => bytes.as_ref(),
                        None => pending.get(sha256_hex),
                    }
                    .map(|bytes| (sha256_hex.clone(), bytes.clone()))
                })
                .collect()
        };
        let (kept, dropped) = cap_session_images(ordered.into_iter(), MAX_SESSION_IMAGE_BYTES);
        let envelope = encode_session_envelope(&encoded, &kept, &dropped);
        if envelope.len() > MAX_SESSION_BYTES {
            return Err(StoreError::TooLarge);
        }
        *self.pending_images.borrow_mut() = kept;
        let expected = expected.map(hex_decode).transpose()?;
        let revision = match &self.writer {
            Some(writer) => {
                writer
                    .commit(envelope.into_bytes(), expected.ok_or(StoreError::RevisionConflict)?)
                    .await
            }
            None => {
                bindings::trogonstack::trogonai::session_store::commit(
                    state.id.as_str().to_owned(),
                    envelope.into_bytes(),
                    expected,
                )
                .await
            }
        }
        .map_err(map_session_error)?;
        Ok(trogonai_harness_types::hex::encode(&revision))
    }

    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        bindings::trogonstack::trogonai::session_store::list_sessions()
            .await
            .map_err(map_session_error)?
            .into_iter()
            .map(|entry| {
                Ok(SessionEntry {
                    id: SessionId::new(entry.id).map_err(|_| StoreError::Malformed)?,
                    updated_at: UnixMillis::new(entry.updated_at_ms),
                })
            })
            .collect()
    }

    async fn remove(&self, id: &SessionId) -> Result<(), StoreError> {
        bindings::trogonstack::trogonai::session_store::remove(id.as_str().to_owned())
            .await
            .map_err(map_session_error)
    }
}

fn map_session_error(error: bindings::trogonstack::trogonai::session_store::SessionError) -> StoreError {
    match error {
        SessionError::Unavailable | SessionError::NotFound => StoreError::Unavailable,
        SessionError::TooLarge => StoreError::TooLarge,
        SessionError::RevisionConflict => StoreError::RevisionConflict,
        SessionError::InvalidRecord => StoreError::Malformed,
        SessionError::Failed => StoreError::Unavailable,
    }
}

fn hex_decode(value: &str) -> Result<Vec<u8>, StoreError> {
    trogonai_harness_types::hex::decode(value).ok_or(StoreError::InvalidRevision)
}

#[derive(Debug, Clone, Copy)]
struct WitUrlOpener;

#[async_trait]
impl UrlOpener for WitUrlOpener {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        match bindings::trogonstack::trogonai::url_opener::open(target.to_owned()).await {
            OpenOutcome::Opened => LaunchOutcome::Opened,
            OpenOutcome::Unsupported => LaunchOutcome::Unsupported,
            OpenOutcome::Denied | OpenOutcome::Failed => LaunchOutcome::NotLaunched,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct WitClipboard;

#[async_trait]
impl trogonai_harness_host::Clipboard for WitClipboard {
    async fn copy(&self, text: &str) -> Result<(), trogonai_harness_host::ClipboardError> {
        bindings::trogonstack::trogonai::clipboard::write_text(text.to_owned())
            .await
            .map_err(|_| trogonai_harness_host::ClipboardError::Failed)
    }
}

use mutations::host_tool_error;

#[derive(Clone)]
struct WitHostToolExecutor {
    clock: Arc<dyn Clock>,
}

impl WitHostToolExecutor {
    fn new(clock: Arc<dyn Clock>) -> Self {
        Self { clock }
    }
}

#[async_trait(?Send)]
impl HostToolExecutor for WitHostToolExecutor {
    async fn call(
        &self,
        call_id: &ToolCallId,
        name: &ToolName,
        arguments_json: &str,
        max_result_bytes: usize,
    ) -> Result<ToolOutcome, ToolError> {
        #[cfg(feature = "embed")]
        {
            let input_bytes = u64::try_from(arguments_json.len())
                .ok()
                .and_then(std::num::NonZeroU64::new)
                .ok_or_else(|| ToolError::InvalidArguments("empty host tool input".to_owned()))?;
            let max_result_bytes = u64::try_from(max_result_bytes)
                .ok()
                .and_then(std::num::NonZeroU64::new)
                .ok_or_else(|| ToolError::Failed("empty host tool result budget".to_owned()))?;
            return self
                .call_admitted(HostToolInvocation {
                    session_id: SessionId::new("embed-session")
                        .map_err(|error| ToolError::Failed(error.to_string()))?,
                    turn_id: trogonai_harness_types::TurnId::new(1),
                    call_id: call_id.clone(),
                    name: name.clone(),
                    arguments_json: arguments_json.to_owned(),
                    workspace_ids: Vec::new(),
                    input_bytes,
                    max_result_bytes,
                    deadline: None,
                    cancel: CancelToken::new(),
                    replay_policy: trogonai_harness_contracts::HostToolReplayPolicy::Never,
                    approved_read: None,
                    home: None,
                    read_judge: None,
                })
                .await;
        }
        #[cfg(not(feature = "embed"))]
        {
            let _ = (call_id, name, arguments_json, max_result_bytes);
            Err(ToolError::Denied(
                "host tool call did not carry admitted turn authority".to_owned(),
            ))
        }
    }

    async fn stage_file_mutation(
        &self,
        invocation: HostToolInvocation,
    ) -> Result<Option<trogonai_harness_contracts::RetainedMutation>, ToolError> {
        if invocation.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let request = ToolCall {
            session_id: invocation.session_id.as_str().to_owned(),
            turn_id: invocation.turn_id.get(),
            id: invocation.call_id.as_str().to_owned(),
            name: invocation.name.as_str().to_owned(),
            input_json: invocation.arguments_json,
            workspace_ids: invocation.workspace_ids,
            input_byte_length: invocation.input_bytes.get(),
            max_result_bytes: invocation.max_result_bytes.get(),
            deadline_after_nanos: invocation
                .deadline
                .map(|deadline| u64::try_from(deadline.remaining(self.clock.as_ref()).as_nanos()).unwrap_or(u64::MAX)),
            cancelled: false,
            replay_policy: wit_tool::HostReplayPolicy::Never,
            metadata: Vec::new(),
        };
        let stage = mutations::stage(
            invocation.call_id.clone(),
            request,
            invocation.session_id.clone(),
            trogonai_harness_contracts::AdmittedToolInvocation {
                turn_id: invocation.turn_id,
                input_bytes: invocation.input_bytes,
                max_result_bytes: invocation.max_result_bytes,
                deadline: invocation.deadline,
            },
        );
        let cancelled = invocation.cancel.cancelled();
        futures_util::pin_mut!(stage, cancelled);
        match futures_util::future::select(stage, cancelled).await {
            futures_util::future::Either::Left((result, _)) => result,
            futures_util::future::Either::Right(((), _)) => Err(ToolError::Cancelled),
        }
    }

    async fn call_admitted(&self, invocation: HostToolInvocation) -> Result<ToolOutcome, ToolError> {
        let call_id = &invocation.call_id;
        let name = &invocation.name;
        let arguments_json = &invocation.arguments_json;
        if invocation.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let call = bindings::trogonstack::trogonai::host_tools::call(ToolCall {
            session_id: invocation.session_id.as_str().to_owned(),
            turn_id: invocation.turn_id.get(),
            id: call_id.as_str().to_owned(),
            name: name.as_str().to_owned(),
            input_json: arguments_json.to_owned(),
            workspace_ids: invocation.workspace_ids,
            input_byte_length: invocation.input_bytes.get(),
            max_result_bytes: invocation.max_result_bytes.get(),
            deadline_after_nanos: invocation
                .deadline
                .map(|deadline| u64::try_from(deadline.remaining(self.clock.as_ref()).as_nanos()).unwrap_or(u64::MAX)),
            cancelled: invocation.cancel.is_cancelled(),
            replay_policy: match invocation.replay_policy {
                trogonai_harness_contracts::HostToolReplayPolicy::Never => wit_tool::HostReplayPolicy::Never,
                trogonai_harness_contracts::HostToolReplayPolicy::Idempotent => wit_tool::HostReplayPolicy::Idempotent,
            },
            metadata: Vec::new(),
        });
        let cancelled = invocation.cancel.cancelled();
        futures_util::pin_mut!(call, cancelled);
        let result = match futures_util::future::select(call, cancelled).await {
            futures_util::future::Either::Left((result, _)) => result.map_err(|error| host_tool_error(name, error))?,
            futures_util::future::Either::Right(((), _)) => return Err(ToolError::Cancelled),
        };
        bind_result_to_call(call_id, &result.call_id).map_err(|error| ToolError::Failed(error.to_string()))?;
        let spilled = if let Some(spill) = result.spill.as_ref() {
            let limit = u32::try_from(invocation.max_result_bytes.get()).unwrap_or(u32::MAX);
            Some(
                bindings::trogonstack::trogonai::result_store::read(spill.id.clone(), 0, limit)
                    .await
                    .map_err(|error| ToolError::Failed(error.to_string()))?,
            )
        } else {
            None
        };
        let (mut content, images, output_fragments) =
            rich_content(result.content).map_err(|error| ToolError::Failed(error.to_owned()))?;
        if let Some(spill) = result.spill {
            if !content.is_empty() {
                content.push('\n');
            }
            if let Some(bytes) = spilled {
                content.push_str(&String::from_utf8_lossy(&bytes));
                if bytes.len() < usize::try_from(spill.byte_length).unwrap_or(usize::MAX) {
                    content.push_str(&format!(
                        "\n[result {} truncated after {} of {} bytes]",
                        spill.id,
                        bytes.len(),
                        spill.byte_length
                    ));
                }
            }
        }
        let mut outcome = ToolOutcome::text(content)
            .with_images(images)
            .with_output_fragments(output_fragments);
        outcome.touched_paths = result.touched_paths.into_iter().map(PathBuf::from).collect();
        outcome.coverage = result.coverage.map(read_coverage);
        outcome.read = result.read.map(file_read).transpose()?;
        outcome.observations = result.usage.map(|usage| {
            Box::new(ToolObservations {
                usage: Some(tool_usage(usage)),
                ..ToolObservations::default()
            })
        });
        Ok(if result.is_error { outcome.as_error() } else { outcome })
    }
}

fn read_coverage(coverage: wit_tool::ReadCoverage) -> ReadCoverage {
    match coverage {
        wit_tool::ReadCoverage::Partial => ReadCoverage::Partial,
        wit_tool::ReadCoverage::FileHashed => ReadCoverage::FileHashed,
        wit_tool::ReadCoverage::FileShown => ReadCoverage::FileShown,
    }
}

fn file_read(read: wit_tool::FileRead) -> Result<FileRead, ToolError> {
    let content_hash: [u8; 32] = read
        .content_hash
        .sha256
        .try_into()
        .map_err(|_| ToolError::Failed("host tool returned an invalid content hash".to_owned()))?;
    let modified = read
        .modified_unix_millis
        .map(|millis| {
            SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_millis(millis))
                .ok_or_else(|| ToolError::Failed("host tool returned an invalid timestamp".to_owned()))
        })
        .transpose()?;
    Ok(FileRead {
        path: PathBuf::from(read.path),
        modified,
        content_hash: ContentHash::from_bytes(content_hash),
    })
}

fn tool_usage(usage: wit_tool::ToolUsage) -> ToolUsage {
    ToolUsage {
        input_tokens: usage.input_tokens.unwrap_or_default(),
        output_tokens: usage.output_tokens.unwrap_or_default(),
        web_search_requests: usage.web_search_requests,
    }
}

fn rich_content(content: Vec<RichContent>) -> Result<(String, Vec<ToolImage>, Vec<ToolOutputFragment>), &'static str> {
    let mut text = Vec::with_capacity(content.len());
    let mut images = Vec::new();
    let mut output_fragments = Vec::new();
    for item in content {
        match item {
            RichContent::Text(value) => text.push(value),
            RichContent::Json(value) => {
                let structured =
                    ToolStructuredContent::parse(&value).map_err(|_| "host tool returned invalid structured JSON")?;
                text.push(value);
                output_fragments.push(ToolOutputFragment::Json(structured));
            }
            RichContent::Image(image) => {
                text.push(image.alt.unwrap_or_else(|| "[image]".to_owned()));
                images.push(ToolImage {
                    data: trogonai_harness_text::base64::encode(&image.data),
                    mime_type: image.media_type,
                });
            }
            RichContent::LinkedResource(resource) => {
                let linked = ToolLinkedResource::new(resource.uri.clone(), resource.media_type, resource.text)
                    .map_err(|_| "host tool returned an invalid linked resource")?;
                text.push(resource.uri);
                output_fragments.push(ToolOutputFragment::LinkedResource(linked));
            }
        }
    }
    Ok((text.join("\n"), images, output_fragments))
}

#[derive(Debug, Clone, Copy)]
struct WitPromptHistoryHandler;

#[async_trait(?Send)]
impl<Transport> PromptHandler<Transport> for WitPromptHistoryHandler
where
    Transport: HttpTransport + Clone + 'static,
{
    async fn handle_prompt(
        &self,
        handles: PromptHandles<Transport>,
        request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        let root = handles
            .workspace_root
            .as_ref()
            .map(|root| root.as_path().to_string_lossy().into_owned());
        let text = request.params.as_ref().and_then(prompt_text);
        if let (Some(root), Some(text)) = (root, text) {
            let timestamp = system_time_millis(handles.host.clock.now());
            let _ = bindings::trogonstack::trogonai::prompt_history::append(timestamp, root, text.into_bytes())
                .await
                .map(map_append_outcome)
                .map_err(map_history_error);
        }
        AcpPromptHandler.handle_prompt(handles, request).await
    }
}

fn prompt_text(params: &serde_json::Value) -> Option<String> {
    let blocks = params.get("prompt")?.as_array()?;
    let text = blocks
        .iter()
        .filter_map(|block| {
            (block.get("type")?.as_str()? == "text")
                .then(|| block.get("text")?.as_str())
                .flatten()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}

fn system_time_millis(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH).map_or_else(
        |duration| -i64::try_from(duration.duration().as_millis()).unwrap_or(i64::MAX),
        |duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
    )
}

fn map_append_outcome(outcome: bindings::trogonstack::trogonai::prompt_history::AppendOutcome) -> AppendOutcome {
    match outcome {
        bindings::trogonstack::trogonai::prompt_history::AppendOutcome::Appended => AppendOutcome::Appended,
        bindings::trogonstack::trogonai::prompt_history::AppendOutcome::Duplicate => AppendOutcome::Duplicate,
        bindings::trogonstack::trogonai::prompt_history::AppendOutcome::RecordTooLarge => AppendOutcome::RecordTooLarge,
    }
}

fn map_history_error(error: HistoryError) -> trogonai_harness_session::prompt_history::PromptHistoryError {
    match error {
        HistoryError::Unavailable => trogonai_harness_session::prompt_history::PromptHistoryError::Unavailable,
        HistoryError::TooLarge | HistoryError::WriteFailed => {
            trogonai_harness_session::prompt_history::PromptHistoryError::WriteFailed
        }
    }
}

#[derive(Debug, Clone, Default)]
struct UnavailableSearchProvider {
    policy: WebSearchPolicy,
}

#[async_trait]
impl SearchProvider for UnavailableSearchProvider {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    async fn execute(
        &self,
        _request: ProviderRequest,
        _progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::ProviderUnavailable)
    }
}

#[cfg(test)]
mod tests;

/// Host-scoped durable authority reads.
pub mod authority_persistence;
mod manager_errors;
mod relationship_persistence;
pub mod scheduler_persistence;

pub mod managed_persistence;
#[path = "../../../../wasm-shared/retained_mutation.rs"]
mod mutations;

pub mod ordinary_persistence;

pub mod backend_family;

/// Child-only composition for another guest entry point.
pub mod terminal_backend;
