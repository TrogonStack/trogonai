use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_acp::embedding::SessionRuntime;
use trogonai_harness_acp::jsonrpc::{ErrorData, FrameSink, RpcError, error_code};
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::prompt_seam::{PromptError, PromptHandler, PromptHandles, PromptRequest, TerminalOutcome};
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_acp::server::{ServerHost, ServerState};
use trogonai_harness_acp::wasm_sessions::WasmSessionBackend;
use trogonai_harness_agent::context_contract::{EmptyContextProvider, Registry as ContextRegistry};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_config::{MaxAgentSteps, PromptPolicy};
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_host::{CancelToken, NoSecretStore, Tracer};
use trogonai_harness_tooling::{
    Mode, Modes, OutputLimit, Progress, ProviderRequest, ProviderResponse, SearchProvider, SearchProviderError,
    WebSearchPolicy, WebSearchRuntime,
};
use trogonai_harness_tools::WebSearchTool;
use trogonai_harness_types::ModeId;

use crate::canonical::SelectedStore;
use crate::observations::Observations;
use crate::{Error, Session, SessionId, SessionReopenError, StopReason, System};
use trogonai_harness_acp::wasm_sessions::VolatileStore;

pub(crate) async fn open(system: &System) -> Result<Session, Error> {
    compose(system, None).await
}

pub(crate) async fn reopen(system: &System, id: &SessionId) -> Result<Session, Error> {
    if !system.profile.canonical_sessions {
        return Err(Error::NotImplemented("canonical completed-session reopen"));
    }
    compose(system, Some(id)).await
}

pub(crate) struct Prepared {
    state: ServerState<OfflineTransport>,
    backend: Rc<WasmSessionBackend<SelectedStore>>,
    handler: Rc<RecordingPrompt>,
    pub(crate) store: SelectedStore,
    stop: Rc<RefCell<Option<Rc<Observations>>>>,
}

impl Prepared {
    pub(crate) fn clock(&self) -> Arc<dyn trogonai_harness_host::Clock> {
        self.state.host.clock.clone()
    }

    pub(crate) async fn open_for_claim(
        self,
        identity: SessionId,
        store: Arc<dyn trogonai_harness_host::handoff::HandoffStore>,
        claim: trogonai_harness_host::handoff::WorkerClaim,
    ) -> Result<SessionRuntime<OfflineTransport>, String> {
        SessionRuntime::open_for_claim(
            self.state,
            self.backend,
            self.handler,
            &Default::default(),
            identity,
            store,
            claim,
        )
        .await
    }
}

pub(crate) async fn prepare(system: &System, reopen: Option<&SessionId>) -> Result<Prepared, Error> {
    if reopen.is_some() && system.profile.task_contract.is_some() {
        return Err(Error::NotImplemented("canonical reopen with an active task contract"));
    }
    let services = &system.profile.services;
    let mut capabilities = system.profile.factory.open()?;
    if let Some(sandbox) = &services.sandbox {
        capabilities.platform = capabilities.platform.with_script_sandbox(sandbox.clone());
    }
    let files = capabilities.platform.file_system();
    let workspace = files
        .canonicalize(&system.profile.workspace)
        .await
        .map_err(|error| Error::Runtime(error.to_string()))?;
    if !files
        .metadata(&workspace)
        .await
        .map_err(|error| Error::Runtime(error.to_string()))?
        .is_dir
    {
        return Err(Error::InvalidInput("workspace must be a directory"));
    }
    let clock = capabilities.platform.clock_source();
    let tracer = Arc::new(Tracer::new(Arc::clone(&clock)));
    let managed_executions = Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
        None,
        Arc::clone(&clock),
        Arc::clone(&capabilities.timer),
        trogonai_harness_acp::server::current_target_os(),
    ));
    let mut tools = trogonai_harness_tooling::Registry::new();
    // The host serves the file tools, from components, never the runtime.
    system.profile.factory.register_file_tools(
        &mut tools,
        &workspace,
        capabilities.platform.shared_directories(),
        capabilities.platform.shared_files(),
        Arc::clone(&clock),
        Arc::clone(&tracer),
    )?;
    let reads = trogonai_harness_tools::builtin_tools::read_only_tools();
    // Enabling one service must never expose extra factory tools.
    let excluded: Vec<_> = tools.names().filter(|name| !reads.contains(name)).cloned().collect();
    for name in excluded {
        tools.remove(&name);
    }
    if services.writes {
        let mut writes = trogonai_harness_tooling::Registry::new();
        system
            .profile
            .factory
            .register_file_writes(&mut writes, &workspace, clock.clone(), tracer.clone())?;
        if writes.is_empty()
            || writes
                .tools()
                .any(|tool| tool.file_mutation().is_none() || tool.spec().risk.is_auto_approvable())
        {
            return Err(Error::InvalidInput("expected staged file mutation tools"));
        }
        for tool in writes.tools() {
            tools
                .register(tool.clone())
                .map_err(|error| Error::Runtime(error.to_string()))?;
        }
    }
    services.register(&mut tools)?;
    let prompt_policy = if let Some(catalog) = system.profile.skills.as_ref() {
        let skill_tool = Arc::new(crate::skills::HostSkillTool::new(catalog.clone()));
        let skill_denied = system.profile.permission_mode != trogonai_harness_contracts::PermissionMode::Yolo
            && system
                .profile
                .permission_rules
                .as_ref()
                .is_some_and(|rules| rules.denies_all_targets_for_tool(skill_tool.spec()));
        tools
            .register(skill_tool)
            .map_err(|error| Error::Runtime(format!("host skill tool: {error}")))?;
        let prompt = if skill_denied {
            String::new()
        } else {
            catalog.prompt_section()
        };
        PromptPolicy::new(prompt)
    } else {
        PromptPolicy::new("")
    };
    let search: Arc<dyn SearchProvider> = if let Some(provider) = system.profile.search_provider.as_ref() {
        let runtime = Arc::new(WebSearchRuntime::new(Arc::clone(provider), Arc::clone(&tracer)));
        tools
            .register(Arc::new(crate::search::HostSearchTool(
                WebSearchTool::new().searching_with(runtime),
            )))
            .map_err(|error| Error::Runtime(format!("host web_search tool: {error}")))?;
        Arc::clone(provider)
    } else {
        Arc::new(NoSearch::default())
    };
    let read_only = trogonai_harness_tooling::ReadOnlyTools::only(
        tools
            .names()
            .filter(|name| reads.contains(name) || matches!(name.as_str(), "skill" | "web_search" | "lsp"))
            .cloned(),
    );
    let context_registry = system.profile.context_provider.as_ref().map_or_else(
        || ContextRegistry::new(Arc::new(EmptyContextProvider)),
        |provider| ContextRegistry::new(Arc::clone(provider)),
    );
    let mode = if services.needs_effects() {
        Mode::new(const { ModeId::from_static("sdk-explicit") }, "Host-granted tools")
    } else {
        Mode::new(const { ModeId::from_static("sdk-read-only") }, "Read-only workspace").reading_only()
    }
    .confirming(system.profile.permission_mode);
    let modes = Modes::new(mode.id().clone(), read_only, [mode]);
    let resolved = ResolvedCredential::unresolved();
    let gateway = GatewayProvider::new(OfflineTransport, resolved.clone());
    let mut cfg = LaunchConfig::new(
        system.model.clone(),
        MaxAgentSteps::from_count(64),
        0,
        ChatUrl::default(),
        "/models",
        gateway,
        Box::new(NoSecretStore),
        prompt_policy,
        context_registry,
        modes,
        200,
        1024 * 1024,
        2000,
        4096,
        OutputLimit::DEFAULT,
        OutputLimit::DEFAULT,
        64,
    )
    .with_workspace_root_override(workspace.clone())
    .with_model_override(system.model.clone())
    .with_stream_provider(system.provider.clone())
    .with_tool_registry(tools)
    .with_allow_acp_mcp(false)
    .with_composed_tools_only(true);
    if let Some(hook) = system.profile.model_call_hook.as_ref() {
        cfg = cfg.with_model_call_hook(Arc::clone(hook));
    }
    cfg.request_policy = services.requests;
    cfg.host_contract = system.profile.task_contract.clone();
    cfg.approval_policy = services.approval.clone();
    cfg.composed_scripts = services.sandbox.is_some();
    cfg.composed_subagents = services.children.is_some();
    cfg.provider_override = Some(trogonai_harness_types::ProviderId::Gateway);
    cfg.permission_override = Some(system.profile.permission_mode);
    cfg.permission_rules_override = system.profile.permission_rules.clone();
    cfg.saved_directories_suppressed = true;
    let host = ServerHost {
        clock,
        timer: capabilities.timer,
        entropy: capabilities.entropy,
        files,
        environment: capabilities.environment,
        cancel: CancelToken::new(),
        tracer,
        home: None,
        search,
        log_options: trogonai_harness_session::log::Options::default(),
        platform: capabilities.platform,
        managed_executions,
        login_shell: None,
        usage_ledger: None,
        language: None,
        contract_checker: system.profile.contract_checker.clone(),
        telemetry: None,
    };
    let store = if system.profile.canonical_sessions {
        let admitted = system
            .profile
            .factory
            .canonical_sessions()?
            .ok_or(SessionReopenError::Unavailable)?;
        SelectedStore::canonical(admitted, &workspace, &system.model, &host).await?
    } else {
        SelectedStore::Volatile(VolatileStore::default())
    };
    if let Some(id) = reopen {
        store.admit_reopen(id, &workspace, &system.model).await?;
    }
    let mut state = ServerState::new_with_resolved_credential(cfg, Box::new(NoFrames), host, resolved);
    state.mcp_broker = services.broker.clone();
    state.connection.borrow_mut().subagent_backend_factory = services.children.clone();
    if let Some(hooks) = system.profile.lifecycle_hooks.as_ref() {
        state.connection.borrow_mut().lifecycle_view = hooks.clone();
    }
    if let Some(metadata) = &system.model_metadata {
        state.connection.borrow_mut().capability_resolver.adopt(
            vec![metadata.clone()],
            trogonai_harness_types::ProviderId::Gateway,
            CatalogAccess::HostManaged,
            state.host.clock.as_ref(),
        );
    }
    let stop = Rc::new(RefCell::new(None));
    let handler = Rc::new(RecordingPrompt {
        stop: stop.clone(),
        store: store.clone(),
    });
    let mut backend = WasmSessionBackend::new(store.clone());
    if let Some(factory) = &services.children {
        backend = backend.with_subagent_backend_factory(factory.clone());
    }
    let backend = Rc::new(backend);
    Ok(Prepared {
        state,
        backend,
        handler,
        store,
        stop,
    })
}

async fn compose(system: &System, reopen: Option<&SessionId>) -> Result<Session, Error> {
    let Prepared {
        state,
        backend,
        handler,
        store,
        stop,
    } = prepare(system, reopen).await?;
    let opened = match reopen {
        None => SessionRuntime::open(state, backend, handler).await,
        Some(id) => SessionRuntime::load_with_preferences(state, backend, handler, id, &Default::default()).await,
    };
    let runtime = Rc::new(opened.map_err(Error::Runtime)?);
    let observations = Rc::new(Observations::new(runtime.id().clone()));
    observations.bind_cancel(runtime.cancellation_handle());
    runtime.observe(observations.clone()).await;
    *stop.borrow_mut() = Some(observations.clone());
    Ok(Session {
        runtime,
        observations,
        store,
        active: Default::default(),
        commands: Default::default(),
    })
}

struct RecordingPrompt {
    stop: Rc<RefCell<Option<Rc<Observations>>>>,
    store: SelectedStore,
}

#[async_trait(?Send)]
impl PromptHandler<OfflineTransport> for RecordingPrompt {
    async fn handle_prompt(
        &self,
        handles: PromptHandles<OfflineTransport>,
        request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        if self.store.confirm_active().await.is_err() {
            return Ok(TerminalOutcome::RpcError(RpcError::new(
                error_code::INTERNAL_ERROR,
                "canonical session writer is unavailable",
            )));
        }
        let outcome = AcpPromptHandler.handle_prompt(handles, request).await?;
        let stop = match &outcome {
            TerminalOutcome::StopReason(reason) | TerminalOutcome::StopReasonWithUsage(reason, _) => {
                Some(Ok(match reason {
                    trogonai_harness_acp::wire::StopReason::EndTurn => StopReason::EndTurn,
                    trogonai_harness_acp::wire::StopReason::MaxOutputTokens => StopReason::MaxOutputTokens,
                    trogonai_harness_acp::wire::StopReason::MaxModelTurns => StopReason::MaxModelTurns,
                    trogonai_harness_acp::wire::StopReason::Refused => StopReason::Refused,
                    trogonai_harness_acp::wire::StopReason::Cancelled => StopReason::Cancelled,
                }))
            }
            TerminalOutcome::RpcError(RpcError {
                data: Some(ErrorData::ProviderFailure(failure)),
                ..
            }) => Some(Err(*failure)),
            _ => None,
        };
        if let Some(stop) = stop
            && let Some(observations) = self.stop.borrow().as_ref()
        {
            observations.terminal(stop);
        }
        Ok(outcome)
    }
}

struct NoFrames;

impl FrameSink for NoFrames {
    fn send(&mut self, _frame: &str) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Default)]
struct NoSearch(WebSearchPolicy);

#[async_trait]
impl SearchProvider for NoSearch {
    fn policy(&self) -> &WebSearchPolicy {
        &self.0
    }
    async fn execute(
        &self,
        _request: ProviderRequest,
        _progress: &mut (dyn for<'a> FnMut(Progress<'a>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::Unavailable)
    }
}
