#[test]
fn bounded_worker_holds_real_session_persistence_until_original_join() {

    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
    let turn_entered = Arc::new(AtomicBool::new(false));
    let turn_exited = Arc::new(AtomicBool::new(false));
    let observed_exited = Arc::clone(&turn_exited);
    let release_turn = Arc::new((Mutex::new(false), Condvar::new()));
    let observed_entered = Arc::clone(&turn_entered);
    let release_for_runner = Arc::clone(&release_turn);
    let home_handle = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let home = PrivateStore::new(home_handle.clone());
    let migration = Arc::new(WorkspaceMigrationSettings::new(
        home.clone(),
        PathBuf::from("/home/test"),
        Arc::new(MemoryFileSystem::new()),
        StoreHost::new(
            clock.clone(),
            timer.clone(),
            Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed()),
        ),
    ));
    let session_store = trogonai_harness_session::store::SessionStore::new(
        block_on(SessionsRoot::from_home(
            home_handle.as_ref(),
            Path::new("/home/test"),
            SessionOpenMode::Writable,
        ))
        .expect("writable in-memory sessions root"),
        SessionWorkspaceRoot::new("/workspace").expect("workspace root"),
        migration,
    );
    let interactive_files = MemoryFileSystem::new();
    let clipboard = RecordingClipboard::default();
    let url_opener = Arc::new(RecordingUrlOpener::new(trogonai_harness_host::LaunchOutcome::Opened));
    let mcp_commands = McpCommands::new(Arc::new(interactive_files.clone()));
    let tool_registry = builtin_registry("/managed/skills");
    let runtime = NativeAppRuntimeComposition {
        program_status: Arc::new(Mutex::default()),
        clock: clock.as_ref(),
        output: &output,
        window: &window,
        clock_handle: clock.clone(),
        model_cache: Arc::new(std::sync::Mutex::new(
            trogonai_harness_agent::model_cache_runtime::ModelCacheRuntime::new(MODELS_PATH, clock.clone()),
        )),
        timer: timer.clone(),
        entropy: Arc::new(trogonai_harness_host::memory::SequentialEntropy::new()),
        cancel: CancelToken::new(),
        session: Arc::new(Mutex::new(SessionRuntime::new(8))),
        session_persistence: Arc::new({
            let mut persistence = SessionPersistence::default();
            persistence.install_store(session_store.clone());
            Mutex::new(persistence)
        }),
        session_store,
        session_catalog_warmup: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        ),
        transcript: Arc::new(Mutex::new(TranscriptRuntime::default())),
        clipboard: &clipboard,
        url_opener: Arc::clone(&url_opener) as Arc<dyn UrlOpener>,
        #[allow(clippy::arc_with_non_send_sync)]
        mcp: Arc::new(Mutex::new(None)),
        mcp_commands: &mcp_commands,
        skills_commands: None,
        credits: None,
        model_catalog: None,
        model_catalog_warmup: None,
        session_commands: std::sync::Mutex::new(NativeSessionCommandState {
            model: SettingsModel::new(DEFAULT_MODEL).expect("the default model is a name"),
            effort: ReasoningEffort::default(),
            fast_mode: false,
            permission_mode: PermissionMode::Ask,
            prompt_history_enabled: true,
        }),
        settings_catalog: std::sync::Mutex::new(SettingsCatalogState::default()),
        settings_menu: std::sync::Mutex::new(SettingsMenu::default()),
        statusline_menu: std::sync::Mutex::new(trogonai_harness_config::menu::statusline_menu()),
        workspace_menu: std::sync::Mutex::new(DirectoryMenu::closed()),
        mcp_menu: std::sync::Mutex::new(trogonai_harness_mcp::menu_state::State::default()),
        mcp_menu_view: std::sync::Mutex::new(native_mcp_menu::NativeMcpMenuView::default()),
        help_menu: std::sync::Mutex::new(trogonai_harness_commands::HelpMenu::default()),
        usage_menu: std::sync::Mutex::new(UsageMenu::default()),
        fork_menu: std::sync::Mutex::default(),
        info_panel: std::sync::Mutex::default(),
        auth_picker: std::sync::Mutex::default(),
        usage_dashboard: None,
        skills: std::sync::Mutex::new(trogonai_harness_skills::runtime::SkillRuntime::new()),
        settings_store: None,
        snapshot_discarder: Arc::new(NativeSnapshotDiscarder::default()),
        auth_home: None,
        auth_secrets: Arc::new(NoSecretStore),
        auth_transport: Arc::new(trogonai_harness_auth::NoOAuthTransport),
        auth_loopback: Arc::new(trogonai_harness_host::memory::ScriptedLoopback::on_port(0)),
        mcp_seams: Rc::new(trogonai_harness_cli::ask::mcp_seams::AskMcpSeams::new(
            home_handle.clone(),
            Arc::new(trogonai_harness_host::memory::OfflineTransport),
            Arc::new(NoSecretStore),
            clock.clone(),
            timer.clone(),
            Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed()),
            "test",
        )),
        load_mcp_runtime: Arc::new(|_| Ok(None)),
        mcp_on_use: Mutex::default(),
        mcp_reload_pending: Mutex::new(None),
        mcp_authentication_pending: Mutex::new(None),
        mcp_startup_notice: Mutex::new(McpStartupNotice::Settled),
        mcp_availability: Arc::default(),
        environment: Arc::new(trogonai_harness_host::MapEnvironment::new()),
        host: trogonai_harness_host::memory::memory_host(interactive_files.clone()),
        files: Arc::new(interactive_files),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(move |_, _, _| {
            observed_entered.store(true, Ordering::SeqCst);
            let (lock, cv) = &*release_for_runner;
            let mut ready = lock.lock().unwrap();
            while !*ready {
                ready = cv.wait(ready).unwrap();
            }
            observed_exited.store(true, Ordering::SeqCst);
            Ok(())
        }),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: super::session_hooks::SessionHooks::default(),
        pending_notification_preferences: std::sync::Mutex::new(None),
        attention_queued: std::sync::atomic::AtomicBool::new(false),
        worker: Arc::new(Mutex::new(WorkerRuntime::new())),
        diagnostics: SessionTraceJournal::new(SessionTraceDiagnostics::new()),
        durable_queue: Arc::new(Mutex::new(native_turn_queue::NativeTurnQueue::default())),
        worker_cv: Arc::new(Condvar::new()),
        worker_shutdown: Arc::new(AtomicBool::new(false)),
        worker_join: Mutex::new(None),
        publication: Arc::new(Mutex::new(false)),
        publication_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        pending_finished_prompt: Arc::new(Mutex::new(None)),
        direct_commands: Arc::new(Mutex::new(std::collections::HashMap::new())),
        active_turn_cancel: Arc::new(Mutex::new(None)),
        approval_prompt: Mutex::new(ApprovalPrompt::new()),
        question_prompt: Mutex::new(QuestionPrompt::new()),
        input_limit_rejection: Mutex::new(RejectionNotice::new()),
        stream: Arc::new(Mutex::new(StreamState::default())),
        submission: Arc::new(Mutex::new(SubmissionState::default())),
        tracer: Arc::new(Tracer::disabled()),
        worker_started: AtomicBool::new(false),
        launch: Mutex::new(AppliedInteractiveLaunch::default()),
        handoff: Mutex::new(None),
        upgrade: native_upgrade::Runtime::default(),
        lifecycle_events: Arc::new(Mutex::new(Vec::new())),
        processed_prompts: Arc::new(Mutex::new(Vec::new())),
        historical_session_labels: RefCell::new(
            trogonai_harness_core::app_session_runtime::HistoricalSessionLabels::new("/workspace"),
        ),
        frame: Mutex::new(NativeFrameState::default()),
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(
            None,
            clock.clone(),
            timer.clone(),
        ),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(Some(Arc::new(
            trogonai_harness_cli::ask::test_fixtures::test_present_key_startup(
                DEFAULT_MODEL,
                MaxAgentSteps::default(),
            ),
        )))),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
    };
    let release_worker = || {
        let (lock, cv) = &*release_turn;
        *lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        cv.notify_all();
    };
    let cleanup = NativeWorkerFixtureGuard {
        runtime: &runtime,
        release: &release_worker,
        joined: None,
    };
    runtime.start_worker_loop().expect("worker starts");
    runtime
        .queue_prompt_text("blocked ownership probe")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !turn_entered.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "runner entered");
        std::thread::yield_now();
    }
    let held = Arc::strong_count(&runtime.session_persistence) > 1;
    let original = runtime.worker_join.lock().unwrap().take().unwrap();
    let (joined_tx, joined_rx) = mpsc::channel();
    let forward = std::thread::spawn(move || {
        let _ = joined_tx.send(original.join().is_ok());
    });
    struct OriginalJoinCleanup<'a> {
        release: &'a dyn Fn(),
        joined: mpsc::Receiver<bool>,
    }
    impl Drop for OriginalJoinCleanup<'_> {
        fn drop(&mut self) {
            (self.release)();
            let _ = self.joined.recv();
        }
    }
    let original_cleanup = OriginalJoinCleanup {
        release: &release_worker,
        joined: joined_rx,
    };
    *runtime.worker_join.lock().unwrap() = Some(forward);
    AppRuntimeComposition::shutdown(&runtime, false);
    assert!(
        !turn_exited.load(Ordering::SeqCst),
        "shutdown returned while runner blocked"
    );
    // Even the failing baseline retains every borrowed fixture through actual join.
    {
        let (lock, cv) = &*release_turn;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    drop(original_cleanup);
    drop(cleanup);
    assert!(turn_exited.load(Ordering::SeqCst));
    assert!(
        held,
        "worker must independently own the actual session persistence"
    );
}
