//! Unit tests for the `entry` module.

use super::*;
use trogonai_harness_contracts::ToolContext;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_tools::builtin_tools::builtin_registry;
use trogonai_harness_types::{ToolCallId, ToolName};

struct ClosedInput;

#[async_trait(?Send)]
impl AsyncByteSource for ClosedInput {
    async fn read(&mut self, _destination: &mut [u8]) -> usize {
        0
    }
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|item| (*item).to_owned()).collect()
}

fn environment(pairs: &[(&str, &str)]) -> MapEnvironment {
    pairs.iter().copied().collect()
}

fn test_deps(pairs: &[(&str, &str)]) -> Rc<EntryDeps> {
    test_deps_with_streams(pairs, Arc::new(RecordingAcpStreams::default()))
}

fn test_deps_with_streams(pairs: &[(&str, &str)], streams: Arc<dyn AcpStandardStreams>) -> Rc<EntryDeps> {
    let machine = Machine::over(
        Arc::new(environment(pairs)),
        std::env::current_dir().expect("a working directory"),
        SystemEntropy::open().expect("entropy opens"),
        streams,
    );
    let home = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let profile = ProfileSeams::over(&machine, home, PathBuf::from("/home/ada"));
    Rc::new(EntryDeps::over(machine, profile))
}

fn recording_provider_auth_deps(entry: &Rc<EntryDeps>) -> (RunDeps, Rc<RefCell<String>>, Rc<RefCell<String>>) {
    let stdout = Rc::new(RefCell::new(String::new()));
    let stderr = Rc::new(RefCell::new(String::new()));
    let out = Rc::clone(&stdout);
    let err = Rc::clone(&stderr);
    let deps = RunDeps {
        process: entry.machine.process.clone(),
        write_stdout: Rc::new(move |text| {
            out.borrow_mut().push_str(text);
            Ok(())
        }),
        write_stderr: Rc::new(move |text| {
            err.borrow_mut().push_str(text);
            Ok(())
        }),
        load_startup_state: Rc::new(|_, _| unreachable!("not exercised by provider auth soak")),
        load_catalog_startup_state: Rc::new(|_, _| unreachable!("not exercised by provider auth soak")),
        load_startup_state_without_credentials: Rc::new(|_, _| unreachable!("not exercised by provider auth soak")),
        load_startup_status: Rc::new(|_, _| unreachable!("not exercised by provider auth soak")),
        getenv: Rc::new(|_| unreachable!("not exercised by provider auth soak")),
        read_masked_key: Rc::new(|_| unreachable!("not exercised by provider auth soak")),
        setup_terminal_available: Rc::new(|| unreachable!("not exercised by provider auth soak")),
        run_login: Rc::new(|_| unreachable!("not exercised by provider auth soak")),
        run_logout: Rc::new(|_| unreachable!("not exercised by provider auth soak")),
        run_teams: Rc::new(|| unreachable!("not exercised by provider auth soak")),
        run_provider: Rc::new(|_, _| unreachable!("not exercised by provider auth soak")),
        run_acp_server: Rc::new(|_, _| unreachable!("not exercised by provider auth soak")),
        execute_workspace_command: Rc::new(|_, _| unreachable!("not exercised by provider auth soak")),
        collect_doctor: Rc::new(|_, _, _| unreachable!("not exercised by provider auth soak")),
        lint_guidance: Rc::new(|_| unreachable!("not exercised by this test")),
        usage_host: Rc::new(|_| unreachable!("not exercised by provider auth soak")),
        set_user_preferences: Rc::new(|_| unreachable!("not exercised by provider auth soak")),
        run_upgrade: Rc::new(|_| unreachable!("not exercised by provider auth soak")),
        run_replay: Rc::new(|_| unreachable!("not exercised by provider auth soak")),
        realpath_cwd: Rc::new(|| unreachable!("not exercised by provider auth soak")),
        load_latest_session_summary: Rc::new(|_| unreachable!("not exercised by provider auth soak")),
        load_session_detail: Rc::new(|_, _| unreachable!("not exercised by provider auth soak")),
        recover_session: Rc::new(|_, _| unreachable!("not exercised by provider auth soak")),
        migrate_session: Rc::new(|_, _, _| unreachable!("not exercised by provider auth soak")),
        list_sessions_page: Rc::new(|_, _, _, _| unreachable!("not exercised by provider auth soak")),
        run_ask: Rc::new(|_, _, _, _| unreachable!("not exercised by provider auth soak")),
    };
    (deps, stdout, stderr)
}

/// An [`AcpStandardStreams`] a test can build without opening real
/// process streams, keeping a count of how many readers and writers it
/// handed out and every frame any of those writers sent.
///
/// The call counts are what let a test tell "this ran over the seam"
/// apart from "this happened to work anyway": a regression back to a
/// hardcoded native input/output would still compile
/// against an `Arc<dyn AcpStandardStreams>` field, but it would leave
/// these counters at zero.
#[derive(Default)]
struct RecordingAcpStreams {
    reader_calls: std::sync::atomic::AtomicUsize,
    writer_calls: std::sync::atomic::AtomicUsize,
    frames: Arc<std::sync::Mutex<Vec<String>>>,
}

impl RecordingAcpStreams {
    fn reader_calls(&self) -> usize {
        self.reader_calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn writer_calls(&self) -> usize {
        self.writer_calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn frames(&self) -> Vec<String> {
        self.frames.lock().expect("frames not poisoned").clone()
    }
}

struct RecordingSink(Arc<std::sync::Mutex<Vec<String>>>);

impl FrameSink for RecordingSink {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        self.0.lock().expect("frames not poisoned").push(frame.to_owned());
        Ok(())
    }
}

impl AcpStandardStreams for RecordingAcpStreams {
    fn acp_reader(&self) -> Result<Box<dyn AsyncByteSource>, String> {
        self.reader_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Box::new(ClosedInput))
    }

    fn acp_writer(&self) -> Box<dyn FrameSink> {
        self.writer_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::new(RecordingSink(Arc::clone(&self.frames)))
    }
}

#[test]
fn enter_during_a_login_wait_requests_the_browser_and_consumes_the_line() {
    let input = trogonai_harness_host::terminal_input::ScriptedTerminalInput::new(b"open\n");

    assert!(browser_requested_within(&input, Duration::from_millis(100)));
    assert_eq!(
        input.polled_timeouts(),
        vec![PollTimeout::Until(Duration::from_millis(100))]
    );
    assert_eq!(input.read(&mut [0u8; 1]), Ok(0));
}

#[test]
fn full_config_is_reserved_for_the_agent_commands() {
    assert!(needs_full_entry_config(&args(&["ask", "hi"])));
    assert!(needs_full_entry_config(&args(&["acp"])));
    assert!(needs_full_entry_config(&args(&["pr", "1"])));
    assert!(needs_full_entry_config(&args(&["issue", "1"])));
    assert!(needs_full_entry_config(&args(&[
        "--context-limit=project_bytes=2048",
        "--no-additional-dirs",
        "acp"
    ])));
    assert!(!needs_full_entry_config(&args(&["upgrade"])));
    assert!(!needs_full_entry_config(&args(&["status"])));
    assert!(!needs_full_entry_config(&args(&["login"])));
    assert!(!needs_full_entry_config(&args(&[])));
    assert!(needs_full_entry_config(&args(&["--provider=grok", "ask",])));
    assert!(needs_full_entry_config(&args(&["--effort=high", "--no-fast", "ask",])));
}

#[test]
fn entry_config_kind_follows_the_argument_list() {
    assert_eq!(EntryConfigKind::for_args(&args(&[])), EntryConfigKind::Empty);
    assert_eq!(EntryConfigKind::for_args(&args(&["ask", "hi"])), EntryConfigKind::Full);
    assert_eq!(
        EntryConfigKind::for_args(&args(&["--add-dir", "/tmp/shared", "status"])),
        EntryConfigKind::Local
    );
}

#[test]
fn column_count_parses_positive_decimal_values() {
    assert_eq!(parse_column_count(" 120\t"), NonZeroUsize::new(120));
    assert_eq!(parse_column_count(""), None);
    assert_eq!(parse_column_count("   "), None);
    assert_eq!(parse_column_count("0"), None);
    assert_eq!(parse_column_count("-3"), None);
    assert_eq!(parse_column_count("wide"), None);
}

#[test]
fn help_style_needs_a_colorful_terminal() {
    assert_eq!(top_level_help_style_for_values(true, false, false), HelpStyle::Ansi);
    assert_eq!(top_level_help_style_for_values(false, false, false), HelpStyle::Plain);
    assert_eq!(top_level_help_style_for_values(true, true, false), HelpStyle::Plain);
    assert_eq!(top_level_help_style_for_values(true, false, true), HelpStyle::Plain);
}

#[test]
fn top_level_help_is_the_help_command_alone() {
    assert!(is_top_level_help(&args(&["help"])));
    assert!(is_top_level_help(&args(&["--help"])));
    assert!(!is_top_level_help(&args(&["ask", "--help"])));
    assert!(!is_top_level_help(&args(&[])));
}

#[test]
fn tui_selects_the_existing_interactive_launch_language() {
    let cli_args = args(&["tui", "--record"]);
    assert_eq!(explicit_tui_args(&cli_args), args(&["--record"]));
    assert_eq!(explicit_tui_args(&args(&["status"])), args(&["status"]));
    assert!(explicit_tui_args(&[]).is_empty());
}

#[test]
fn benchmark_needs_no_arguments_and_the_variable() {
    let bench = environment(&[("TROGONAI_AGENT_BENCH", "1")]);
    assert!(should_run_benchmark_no_arg(&args(&["trogonai"]), &bench));
    assert!(should_run_benchmark_no_arg(&args(&[]), &bench));
    assert!(!should_run_benchmark_no_arg(&args(&["trogonai", "status"]), &bench));
    assert!(!should_run_benchmark_no_arg(&args(&["trogonai"]), &environment(&[])));
    assert_eq!(benchmark_no_arg_exit_code(), 0);
}

#[test]
fn invalid_record_precedes_top_level_help_and_exits_one() {
    assert_eq!(
        pre_profile_action(
            &args(&["trogonai", "--help", "--record"]),
            &args(&["--help", "--record"]),
            &environment(&[]),
        ),
        PreProfileAction::RejectRecord
    );
}

#[test]
fn top_level_help_precedes_interactive_startup_and_exits_zero() {
    assert_eq!(
        pre_profile_action(&args(&["trogonai", "--help"]), &args(&["--help"]), &environment(&[]),),
        PreProfileAction::WriteHelp
    );
    assert_eq!(
        pre_profile_action(&args(&["trogonai"]), &[], &environment(&[])),
        PreProfileAction::WriteHelp
    );
    assert_eq!(
        pre_profile_action(&args(&["trogonai", "tui"]), &[], &environment(&[])),
        PreProfileAction::RejectInteractive
    );
}

#[test]
fn benchmark_environment_suppresses_interactive_startup_only() {
    let bench = environment(&[("TROGONAI_AGENT_BENCH", "1")]);
    assert_eq!(
        pre_profile_action(&args(&["trogonai"]), &[], &bench),
        PreProfileAction::ReturnBenchmark
    );
    assert_eq!(
        pre_profile_action(
            &args(&["trogonai", "--resume", "r-session"]),
            &args(&["--resume", "r-session"]),
            &bench,
        ),
        PreProfileAction::ReturnBenchmark
    );
    assert_eq!(
        pre_profile_action(&args(&["trogonai", "status"]), &args(&["status"]), &bench),
        PreProfileAction::Continue
    );
}

#[test]
fn before_interactive_maps_every_run_result() {
    let launch = InteractiveLaunch::default();
    assert_eq!(
        before_interactive_result(RunResult::Interactive(launch.clone()), false),
        BeforeInteractiveResult::Interactive(launch)
    );
    assert_eq!(
        before_interactive_result(RunResult::Interactive(InteractiveLaunch::default()), true),
        BeforeInteractiveResult::Returned
    );
    assert_eq!(
        before_interactive_result(RunResult::HandledSuccess, false),
        BeforeInteractiveResult::Returned
    );
    assert_eq!(
        before_interactive_result(RunResult::HandledFailure, false),
        BeforeInteractiveResult::Exit(1)
    );
    assert_eq!(
        before_interactive_result(RunResult::HandledExit(0), false),
        BeforeInteractiveResult::Returned
    );
    assert_eq!(
        before_interactive_result(RunResult::HandledExit(3), false),
        BeforeInteractiveResult::Exit(3)
    );
}

#[test]
fn masked_key_errors_keep_their_meaning() {
    assert_eq!(
        masked_key_io_error(MaskedKeyError::NotATerminal).kind(),
        io::ErrorKind::Unsupported
    );
    assert_eq!(
        masked_key_io_error(MaskedKeyError::Cancelled).kind(),
        io::ErrorKind::Interrupted
    );
    assert_eq!(
        masked_key_io_error(MaskedKeyError::TooLong).kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        masked_key_io_error(MaskedKeyError::Cancelled).to_string(),
        "setup was cancelled"
    );
}

#[test]
fn help_columns_fall_back_to_the_columns_variable() {
    let terminal = rustix::termios::tcgetwinsize(io::stdout())
        .ok()
        .and_then(|size| NonZeroUsize::new(usize::from(size.ws_col)));
    assert_eq!(top_level_help_columns(&environment(&[])), terminal);
    assert_eq!(
        top_level_help_columns(&environment(&[("COLUMNS", "132")])),
        terminal.or(NonZeroUsize::new(132))
    );
    assert_eq!(top_level_help_columns(&environment(&[("COLUMNS", "0")])), terminal);
}

#[test]
fn the_interactive_refusal_ends_with_a_newline() {
    assert!(INTERACTIVE_UNAVAILABLE_MESSAGE.ends_with('\n'));
    assert!(INTERACTIVE_UNAVAILABLE_MESSAGE.contains("trogonai-tui"));
}

#[test]
fn build_reads_the_package_version() {
    let build = Build::current();
    assert_eq!(build.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(build.channel, Channel::default());
}

#[test]
fn gateway_defaults_follow_the_config_kind() {
    let production = GatewayDefaults::production();
    assert_eq!(production.default_model.as_str(), DEFAULT_MODEL);
    assert_eq!(production.gateway_retry_count, 3);
    assert_eq!(production.models_path, MODELS_PATH);
    let empty = GatewayDefaults::empty();
    assert_eq!(empty.gateway_retry_count, 0);
    assert_eq!(empty.models_path, "");
    assert_eq!(EntryConfigKind::Empty.gateway(), empty);
    assert_eq!(EntryConfigKind::Local.gateway(), production);
}

/// `ProfileSeams` holds the home directory, and settings live one level
/// down in `.trogonai-agent`. This fixture puts a settings file on both sides of that
/// step, so a store opened over the home handle itself reads and writes
/// the wrong one instead of failing outright.

#[test]
fn a_bare_launch_is_decided_before_the_profile_is_needed() {
    // Read alongside `opening_the_profile_needs_home` above, this pins that a bare `trogonai` with no `HOME` set gets the interactive-unavailable message, not an unrelated missing-`HOME` failure.
    assert!(interactive_launch_requested(&[]));
    assert!(!interactive_launch_requested(&args(&["status"])));
    assert!(!interactive_launch_requested(&args(&["ask", "hi"])));
}

#[test]
fn provider_logout_routes_report_missing_sessions_for_vercel_codex_and_grok() {
    let entry = test_deps(&[]);
    for (provider, message) in [
        (ProviderId::Gateway, "No trogonai-agent login session found.\n"),
        (ProviderId::Codex, "No Codex login session found.\n"),
        (ProviderId::Grok, "No Grok login session found.\n"),
    ] {
        let (deps, stdout, stderr) = recording_provider_auth_deps(&entry);
        assert!(matches!(
            entry.run_logout(Some(provider), &deps),
            RunResult::HandledSuccess
        ));
        assert_eq!(*stdout.borrow(), message);
        assert!(stderr.borrow().is_empty());
    }
}

#[test]
fn run_deps_compose_over_an_empty_profile() {
    let streams = Arc::new(RecordingAcpStreams::default());
    let deps = test_deps_with_streams(&[("TROGONAI_AGENT_BENCH", "1")], streams.clone());
    let run_deps = deps.run_deps();
    assert_eq!((run_deps.getenv)("TROGONAI_AGENT_BENCH").as_deref(), Some("1"));
    assert_eq!((run_deps.getenv)("HOME"), None);
    // `run_login`, `run_logout` and `run_teams` are composed over the
    // real OAuth transport (`ProfileSeams::over` does not take a test
    // double for it), so calling them here would reach the network;
    // dialogue composition is covered by reading the closures' bodies
    // against `dialogue::run_login`'s already-tested seams instead.
    //
    // `run_acp_server` now composes a real `NativeSessionBackend` (the
    // in-memory profile opens its sessions directory the same as a real
    // one would) over the `AcpStandardStreams` seam on `Machine`, so this
    // reaches a real `ServerState::serve` without ever touching real
    // process stdio. The reader reports EOF on its first read, so the
    // server sees a closed connection immediately; `finish_serving`
    // sends nothing back for a session that never opened, so the
    // meaningful assertion is that the seam was actually used (the
    // reader and writer factories were each called exactly once) and
    // that the composed server ran the shutdown path to completion
    // rather than blocking on real stdin the way it used to.
    assert_eq!(
        (run_deps.run_acp_server)(AcpOptions::default(), LaunchModifiers::default()),
        RunResult::HandledSuccess
    );
    assert_eq!(streams.reader_calls(), 1);
    assert_eq!(streams.writer_calls(), 1);
    assert!(streams.frames().is_empty());
    let resolver = deps.profile.resolver(&deps.machine);
    let cfg = deps
        .config(EntryConfigKind::Local, &resolver)
        .expect("the fixture settings load");
    let runtime =
        (cfg.load_mcp_runtime)(ElicitationCapabilities::default()).expect("an absent config loads as no runtime");
    assert!(runtime.is_none());
    assert_eq!(cfg.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(cfg.build_channel, Channel::default());
}

/// A headless `trogonai-agent ask` run has nobody to put a question to.
#[test]
fn ask_user_question_registered_by_native_tool_registry_answers_the_noninteractive_sentinel() {
    let home = std::env::temp_dir().join(format!(
        "trogonai-ask-user-question-native-tool-registry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&home).expect("a fresh temp HOME directory can be created");
    let home = home.canonicalize().expect("the fresh temp HOME exists");

    let deps = test_deps(&[("HOME", home.to_str().expect("a temp path is utf8"))]);
    let registry = deps.native_tool_registry(
        Arc::new(ResolvedCredential::unresolved()),
        trogonai_harness_skills::SharedSymlinkAuthorities::default(),
        trogonai_harness_skills::SkillLoadLog::default(),
    );
    let ask_user_question = registry
        .get(&ToolName::new("ask_user_question").expect("a shipped tool name"))
        .expect("ask_user_question is registered by the production headless composition root");

    let context = ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: trogonai_harness_host::memory::memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("native-headless-test").expect("a valid session id"),
        call_id: ToolCallId::new("ask-1").expect("a call id is a name"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/repo")],
        home: Some(PathBuf::from("/home/dev")),
        tool_result_store: None,
    };

    let outcome = block_on(ask_user_question.call(
        serde_json::json!({
            "questions": [
                {"question": "which path?", "options": [{"label": "a"}, {"label": "b"}]}
            ]
        }),
        &context,
    ))
    .expect("a headless call through the production registration still succeeds");

    assert_eq!(
        outcome.content,
        trogonai_harness_agent::question_tool::NOT_AVAILABLE_SENTINEL,
        "nobody is registered to ask headlessly, so the call answers the configured \
             noninteractive sentinel rather than failing or blocking"
    );

    let _ = std::fs::remove_dir_all(&home);
}

/// `run_native_interactive` itself blocks on real terminal input/output/
/// mode/window objects until the session ends, so nothing in this file
/// calls it directly even to build a `NativeAppRuntimeComposition` for a
/// test (the existing composition fixtures assemble that struct's fields
/// by hand instead). What is tested here is `register_install_skill`,
/// the free function `run_native_interactive` itself calls to register
/// the tool: the same production call, not a copy of its body, over a
/// `Machine` built the same way and the real `managed_skill_locks` seam.
#[test]
fn install_skill_registered_the_way_run_native_interactive_registers_it_actually_installs() {
    let home = std::env::temp_dir().join(format!(
        "trogonai-install-skill-run-native-interactive-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&home).expect("a fresh temp HOME directory can be created");
    let home = home.canonicalize().expect("the scratch HOME was just created");

    let machine = Machine::over(
        Arc::new(environment(&[("HOME", home.to_str().expect("a temp path is utf8"))])),
        std::env::current_dir().expect("a working directory"),
        SystemEntropy::open().expect("entropy opens"),
        Arc::new(RecordingAcpStreams::default()),
    );
    let skill_locks = machine
        .managed_skill_locks()
        .expect("HOME resolves to the freshly created temp directory");

    let mut registry = builtin_registry("/managed/skills");
    register_install_skill(&mut registry, &machine, PathBuf::from("/managed/skills"), skill_locks);
    let install_skill = registry
        .get(&ToolName::new("install_skill").expect("a shipped tool name"))
        .expect("register_install_skill registers install_skill under its shipped name");

    let files = MemoryFileSystem::new().with_file(
        "/repo/workflow/SKILL.md",
        "---\nname: workflow\ndescription: a helper\n---\n\nsteps\n",
    );
    let context = ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: trogonai_harness_host::memory::memory_host(files.clone()),
        session_id: SessionId::new("native-interactive-test").expect("a valid session id"),
        call_id: ToolCallId::new("install-1").expect("a call id is a name"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/repo")],
        home: Some(PathBuf::from("/home/dev")),
        tool_result_store: None,
    };

    let outcome = block_on(install_skill.call(serde_json::json!({"source": "/repo", "skill": "workflow"}), &context))
        .expect("a real install call through the interactive registration succeeds");

    assert_eq!(outcome.content, "Installed 1 skill(s) into trogonai.\n- workflow\n");
    let installed = block_on(files.read(Path::new("/managed/skills/workflow/SKILL.md")))
        .expect("the skill was written to the managed skills directory");
    assert!(
        String::from_utf8(installed).expect("text").contains("name: workflow"),
        "the file written under the managed skills dir should be the skill trogonai just installed"
    );

    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn run_before_interactive_reports_what_the_surface_answered() {
    let deps = test_deps(&[]);
    let seen: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let answer = |args: &[String], _: &Config<'_, NativeHttpTransport>, _: &RunDeps| {
        seen.borrow_mut().extend(args.iter().cloned());
        Ok(RunResult::HandledExit(4))
    };
    assert_eq!(
        run_before_interactive(&deps, &args(&["status"]), EntryConfigKind::Local, &answer),
        BeforeInteractiveResult::Exit(4)
    );
    assert_eq!(seen.borrow().as_slice(), &args(&["status"]));

    let unknown =
        |_: &[String], _: &Config<'_, NativeHttpTransport>, _: &RunDeps| Err(DispatchError::UnknownCliCommand);
    assert_eq!(
        run_before_interactive(&deps, &args(&["nope"]), EntryConfigKind::Local, &unknown),
        BeforeInteractiveResult::Exit(1)
    );

    let interactive = |_: &[String], _: &Config<'_, NativeHttpTransport>, _: &RunDeps| {
        Ok(RunResult::Interactive(InteractiveLaunch::default()))
    };
    assert_eq!(
        run_before_interactive(&deps, &args(&[]), EntryConfigKind::Empty, &interactive),
        BeforeInteractiveResult::Interactive(InteractiveLaunch::default())
    );
}

#[test]
fn dispatch_errors_use_the_stable_prefixed_message() {
    let written = Rc::new(RefCell::new(Vec::new()));
    let capture = written.clone();
    let writer: WriteFn = Rc::new(move |text| {
        capture.borrow_mut().push(text.to_owned());
        Ok(())
    });

    try_write_error_message(&writer, &DispatchError::RetiredSandbox);

    assert_eq!(
        written.borrow().concat(),
        "trogonai-agent: sandbox values `vercel` and `just-bash` are not supported as public sandbox modes in this build. Choose `os` or `none`.\n"
    );
    assert_eq!(written.borrow().len(), 3);
}

#[test]
fn dispatch_error_reporting_attempts_every_fragment() {
    let attempts = Rc::new(RefCell::new(Vec::new()));
    let capture = attempts.clone();
    let writer: WriteFn = Rc::new(move |text| {
        capture.borrow_mut().push(text.to_owned());
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
    });

    try_write_error_message(&writer, &DispatchError::Failed("RunFailed".to_owned()));

    assert_eq!(attempts.borrow().as_slice(), ["trogonai-agent: ", "RunFailed", "\n"]);
}
