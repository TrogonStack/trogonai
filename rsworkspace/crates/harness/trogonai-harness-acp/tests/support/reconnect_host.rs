include!("../../examples/support/worker_capacity_host.rs");

pub(crate) async fn observing_runtime(
    model: Arc<dyn StreamProvider>,
    clock: Arc<FixedClock>,
    identity: usize,
    tools: trogonai_harness_tooling::Registry,
) -> Result<SessionRuntime<OfflineTransport>, String> {
    let mut config = LaunchConfig::new(
        ModelId::new("offline/model").expect("fixed model"),
        MaxAgentSteps::Unbounded,
        0,
        ChatUrl::of(&GatewayEndpoint::production()),
        "/models",
        GatewayProvider::new(
            OfflineTransport,
            Credential::new("offline-placeholder").expect("synthetic placeholder"),
        ),
        Box::new(NoSecretStore),
        PromptPolicy::new("Answer using the scripted provider."),
        Registry::new(Arc::new(EmptyContextProvider)),
        trogonai_harness_tooling::builtin_mode_set(ReadOnlyTools::none()),
        64,
        65_536,
        2_000,
        4_096,
        OutputLimit::DEFAULT,
        OutputLimit::DEFAULT,
        64,
    )
    .with_credential_override("offline-placeholder")
    .with_stream_provider(model)
    .with_tool_registry(tools)
    .with_workspace_root_override("/".into());
    config.permission_override = Some(trogonai_harness_contracts::PermissionMode::Ask);
    config.allow_acp_mcp = false;
    config.allow_native_tools = true;
    let timer: Arc<dyn Timer> = Arc::new(ParkTimer);
    let host = ServerHost {
        clock: clock.clone(),
        timer: timer.clone(),
        entropy: Arc::new(FixedEntropy::repeating(identity.to_le_bytes())),
        files: Arc::new(MemoryFileSystem::new()),
        environment: Arc::new(NoEnvironment),
        cancel: CancelToken::new(),
        tracer: Arc::new(Tracer::disabled()),
        home: None,
        search: Arc::new(NoSearch::default()),
        log_options: Options::default(),
        platform: memory_host(MemoryFileSystem::new()),
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            clock,
            timer,
            trogonai_harness_acp::server::current_target_os(),
        )),
        login_shell: None,
        usage_ledger: None,
        language: None,
        contract_checker: None,
        telemetry: None,
    };
    SessionRuntime::open(
        ServerState::new(config, Box::new(Sink), host),
        Rc::new(WasmSessionBackend::new(SessionStore::default())),
        Rc::new(AcpPromptHandler),
    )
    .await
}
