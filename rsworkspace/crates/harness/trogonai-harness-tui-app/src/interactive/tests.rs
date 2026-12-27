//! Tests for the interactive application.

#[test]
fn profile_settings_are_read_and_written_inside_the_profile_directory() {
    let machine = Machine::over(
        Arc::new(environment(&[])),
        std::env::current_dir().expect("a working directory"),
        SystemEntropy::open().expect("entropy opens"),
        Arc::new(RecordingAcpStreams::default()),
    );
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let beside = br#"{"model":"vendor/beside-the-profile"}"#;
    home.put_file("settings.json", beside.to_vec(), Mode::PRIVATE_FILE);
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR).put_file(
        "settings.json",
        br#"{"model":"vendor/inside-the-profile"}"#.to_vec(),
        Mode::PRIVATE_FILE,
    );
    let handle: Arc<dyn PrivateDirHandle> = home.clone();
    let profile = ProfileSeams::over(&machine, handle, PathBuf::from("/home/ada"));
    let deps = EntryDeps::over(machine, profile);

    let store = deps
        .profile()
        .settings_store(deps.machine())
        .expect("a home with a profile directory opens for reading");
    assert_eq!(store.display_root(), Path::new("/home/ada/.trogonai-agent"));
    let trogonai_harness_config::PrimaryLoad::Valid(read_back) =
        block_on(store.load_primary()).expect("the profile settings file loads")
    else {
        panic!("the profile settings file holds a JSON object");
    };
    assert!(String::from_utf8_lossy(&read_back).contains("inside-the-profile"));

    (deps.attempt_project_mcp_mutation())(
        Path::new("/workspace"),
        trogonai_harness_core::app_mcp_menu_runtime::ProjectMcpAction::Approve("docs".to_owned()),
    )
    .expect("a writable profile store commits the mutation");

    let written = home
        .dir(Profile::DIR_NAME)
        .expect("the profile directory")
        .read("settings.json")
        .expect("settings inside the profile directory");
    assert!(String::from_utf8_lossy(&written).contains("enabledMcpjsonServers"));
    assert_eq!(
        home.read("settings.json").as_deref(),
        Some(beside.as_slice()),
        "the file beside the profile directory is not trogonai's to write"
    );
}

fn saved_mcp_fixture_loader(files: &MemoryFileSystem, runtime: &mut McpRuntime) -> LoadMcpRuntimeFn {
    let path = Path::new("/home/test/.trogonai-agent/mcp.json");
    let configs: Vec<_> = runtime.servers.iter().map(|server| server.config.clone()).collect();
    block_on(trogonai_harness_mcp::config_store::save_configs_to_path(
        files, path, &configs,
    ))
    .expect("the fixture config is valid and saved");
    let loaded = block_on(trogonai_harness_mcp::config_store::load_config_from_path(files, path))
        .expect("the saved fixture config reloads");
    for server in &mut runtime.servers {
        server.config = loaded
            .iter()
            .find(|config| config.name == server.config.name)
            .expect("each configured fixture server survives parsing")
            .clone();
    }
    let files = files.clone();
    Arc::new(move |capabilities| {
        futures_util::FutureExt::now_or_never(trogonai_harness_mcp::config_runtime::load_transport_runtime(
            &files,
            &trogonai_harness_host::MapEnvironment::new(),
            Some(path),
            Path::new("/workspace"),
            trogonai_harness_mcp::config_runtime::ChoiceLoadInput::Unavailable,
            capabilities,
        ))
        .expect("in-memory profile reads are ready without a nested executor")
        .map_err(|error| LoadMcpRuntimeError {
            message: error.to_string(),
        })
    })
}

fn collect_native_mcp_configuration(runtime: &NativeAppRuntimeComposition<'_>) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let pending = {
            let state = runtime.mcp_on_use.lock().unwrap();
            state.pending() || !state.commands.is_empty()
        };
        if !pending {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "native configuration use did not settle"
        );
        runtime.collect_loop_facts().expect("native loop facts collect");
        std::thread::sleep(Duration::from_millis(1));
    }
}

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};

use std::time::{Duration, Instant};
use trogonai_harness_host::Command as HostCommand;

use trogonai_harness_agent::finalization::{TurnClosing, TurnClosingError, TurnFinalizationGuard};
use trogonai_harness_agent::{AttentionRequiredCheckpoint, LifecycleContext};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem, RecordingUrlOpener};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{MapEnvironment, Mode};
use trogonai_harness_permissions::SessionGrants;
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_tools::builtin_tools::builtin_registry;
use trogonai_harness_types::{
    Channel, Disposition, FinishedPrompt, HistoryTurn, Message, ToolCallId, ToolName, TurnId, TurnPresentationOutcome,
};
use trogonai_harness_upgrade::{AutoUpgrade, CurrentBuild};

use std::future::Future;
use std::io::{Read as _, Write as _};
use std::num::{NonZeroU64, NonZeroUsize};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::task::{Context, Poll};
use trogonai_harness_contracts::Tool as _;
use trogonai_harness_contracts::hook::{
    HandlerError, HandlerName, Hook, SessionEndHandler, SessionEndInput, SessionStartHandler, SessionStartInput,
};
use trogonai_harness_core::app_submission_composition::SubmissionCompositionApplication as _;
use trogonai_harness_render::transcript_blocks::{TranscriptEntryClass, entry_class_for_entry};
use trogonai_harness_session::interrupted_observation::InterruptedObservation;
use trogonai_harness_tooling::command_artifact::CommandArtifacts as _;
use trogonai_harness_tooling::command_replay::ReplaySpoolStore as _;
use trogonai_harness_tui::event_loop::EventLoopCallbacks as _;
use trogonai_harness_types::{
    CommandProcessOutcome, CommittedFileContent, CommittedFileKind, CommittedFileLine, CommittedFilePresentation,
    DiffStat, PersistedToolStatus, ToolResultMemory,
};

use super::*;

/// The turns a session has committed, read back from its directory: a session
/// in the conversation format keeps them on disk rather than in its state.
fn persisted_turns(writable: &trogonai_harness_session::NativeWritableSession) -> Vec<HistoryTurn> {
    block_on(
        trogonai_harness_session::conversation_storage::load_conversation_state_if_present(
            writable.store(),
            writable.active_id(),
        ),
    )
    .expect("a session that reads back")
    .expect("a session in the conversation format")
    .history
    .turns()
    .to_vec()
}

#[test]
fn native_resume_cache_removes_only_complete_hyperlink_wrappers() {
    let cache = |text: String| trogonai_harness_session::View {
        session_id: SessionId::new("resume-cache-session").unwrap(),
        boundary: trogonai_harness_session::Boundary {
            log_generation: trogonai_harness_session::event_log::EventIdentifier::from_bytes([1; 16]),
            seq: 1,
            event_log_bytes: 1,
        },
        capture: trogonai_harness_session::Capture {
            terminal_rows: NonZeroU16::new(24).unwrap(),
            terminal_cols: NonZeroU16::new(80).unwrap(),
            complete: true,
        },
        text,
    };
    for terminator in ["\x07", "\x1b\\"] {
        let source =
            format!("\x1b[1m\x1b]8;;file:///workspace/image.png{terminator}image label\x1b]8;;{terminator}\x1b[0m\n");
        let captured = trogonai_harness_session::resume_view::RenderedText::capture(&source).unwrap();
        assert!(captured.complete());
        let view = cache(captured.into_text());
        assert_eq!(view.text, "\x1b[1mimage label\x1b[0m\n");
        let restored = trogonai_harness_session::View::decode(&view.encode().unwrap()).unwrap();
        assert_eq!(restored, view);
    }
    for source in ["label\x1b]8;;unfinished", "label\x1b]0;title\x07", "label\x1b[2J"] {
        assert!(
            trogonai_harness_session::resume_view::RenderedText::capture(source).is_err(),
            "the cache must still reject unsupported or malformed controls"
        );
        assert!(
            cache(source.to_owned()).encode().is_err(),
            "the cache must still reject unsupported or malformed controls"
        );
    }
}

#[derive(Default)]
struct RecordingClipboard(Mutex<Vec<String>>);

#[async_trait]
impl Clipboard for RecordingClipboard {
    async fn copy(&self, text: &str) -> Result<(), trogonai_harness_host::ClipboardError> {
        self.0.lock().unwrap().push(text.to_owned());
        Ok(())
    }

    async fn image(&self) -> Result<Option<Vec<u8>>, trogonai_harness_host::ClipboardError> {
        Ok(Some(ONE_PIXEL_PNG.to_vec()))
    }
}

/// A one-pixel PNG: enough header for the reader to recognize the format,
/// which is what the image commands turn away an unusable file on.
const ONE_PIXEL_PNG: &[u8] =
    b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89";

/// Records the `/skills` lines the native adapter hands to a provider.
///
/// The managed provider reaches the real filesystem, which a composition
/// test has no root for, so coverage here is of the routing seam: that the
/// line is parsed and the provider's answer reaches the transcript.
#[derive(Default)]
struct RecordingSkills(Mutex<Vec<String>>);

impl RecordingSkills {
    fn asked(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// A catalog naming two models: one plain, one that offers both the
/// controls `/model` and `/fast` consult.
#[derive(Default)]
struct RecordingCatalog(Mutex<usize>);

impl RecordingCatalog {
    fn fetches(&self) -> usize {
        *self.0.lock().unwrap()
    }
}

#[async_trait]
impl CatalogSource for RecordingCatalog {
    async fn fetch(
        &self,
        _request: &CatalogRequest<'_>,
    ) -> Result<Vec<CatalogEntry>, trogonai_harness_gateway::model_catalog::CatalogFailureError> {
        *self.0.lock().unwrap() += 1;
        let mut capable = CatalogEntry {
            name: None,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            id: ModelId::new("vendor/capable").expect("a static model id"),
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: true,
            has_reasoning: true,
            reasoning_efforts: vec![ReasoningEffort::default()],
            supports_fast_mode: true,
            has_vision: false,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 0,
            max_tokens: 0,
            web_search_price: None,
        };
        let plain = CatalogEntry {
            name: None,
            id: ModelId::new(DEFAULT_MODEL).expect("the default model is an id"),
            has_reasoning: false,
            reasoning_efforts: Vec::new(),
            supports_fast_mode: false,
            ..capable.clone()
        };
        capable.released = 1;
        Ok(vec![plain, capable])
    }
}

/// Answers `/credits` with a fixed report, recording that it was asked.
#[derive(Default)]
struct RecordingCredits(Mutex<usize>);

impl RecordingCredits {
    fn lookups(&self) -> usize {
        *self.0.lock().unwrap()
    }
}

#[async_trait]
impl CreditsSource for RecordingCredits {
    async fn look_up(
        &self,
        _request: &trogonai_harness_gateway::CreditsRequest<'_>,
    ) -> trogonai_harness_gateway::CreditsReport {
        *self.0.lock().unwrap() += 1;
        trogonai_harness_gateway::CreditsReport::Reported {
            balance: Some("10".to_owned()),
            used: None,
            plan: None,
            raw_json: None,
        }
    }
}

#[async_trait]
impl SkillsCommandProvider for RecordingSkills {
    fn parse<'input>(&self, rest: &'input str) -> trogonai_harness_skills::commands::Command<'input> {
        trogonai_harness_skills::commands::Command::parse(rest)
    }

    async fn execute(
        &self,
        command: trogonai_harness_skills::commands::Command<'_>,
        request: SkillsCommandRequest<'_>,
    ) -> Result<SkillsCommandResult, trogonai_harness_skills::commands::ProviderError> {
        self.0.lock().unwrap().push(format!("{command:?}"));
        let _ = request;
        Ok(SkillsCommandResult::Notice(
            trogonai_harness_skills::commands::Notice::reporting("stub skills answer"),
        ))
    }
}

fn wait_for_processed_prompts(runtime: &NativeAppRuntimeComposition<'_>, count: usize, within: Duration) -> bool {
    // Read the synced `stream.active`, not a fresh `is_processing()`, so
    // readiness matches the flag later commands gate on.
    let ready = |runtime: &NativeAppRuntimeComposition<'_>| {
        runtime.processed_prompts.lock().unwrap().len() >= count
            && !runtime.stream.lock().unwrap().active
            && runtime.worker.lock().unwrap().pending_event_count() == 0
    };
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        trogonai_harness_core::app::AppRuntimeComposition::collect_worker_events(runtime, &NoopNotifications)
            .expect("the real worker reducer consumes queued lifecycle events");
        if ready(runtime) {
            return true;
        }
        runtime.worker_cv.notify_one();
        std::thread::sleep(Duration::from_millis(5));
    }
    ready(runtime)
}

/// Draws worker events, as the UI loop does, until `reached` holds. A turn
/// starts only once its prompt card is drawn.
fn draw_until(runtime: &NativeAppRuntimeComposition<'_>, what: &str, mut reached: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        native_worker::collect(runtime, &NoopNotifications).expect("the worker events are drawn");
        if reached() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::yield_now();
    }
}

fn worker_drain_debug(runtime: &NativeAppRuntimeComposition<'_>) -> String {
    let worker = runtime.worker.lock().unwrap();
    let pending = runtime
        .submission
        .lock()
        .unwrap()
        .pending
        .as_ref()
        .map(|pending| format!("{:?}", pending.phase()));
    format!(
        "processed={:?} queued={} processing={} held={} pending={pending:?} events={:?}",
        runtime.processed_prompts.lock().unwrap(),
        worker.queued_prompt_count(),
        worker.is_processing(),
        worker.is_turn_start_held(),
        runtime.lifecycle_events.lock().unwrap()
    )
}

fn environment(pairs: &[(&str, &str)]) -> MapEnvironment {
    pairs.iter().copied().collect()
}

struct Closing;

#[async_trait(?Send)]
impl TurnClosing for Closing {
    async fn finalize_turn(
        &self,
        _turn: TurnId,
        _outcome: TurnPresentationOutcome,
        _disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        Ok(())
    }

    async fn propagate_history_turn(&self, _turn: HistoryTurn) -> Result<(), TurnClosingError> {
        Ok(())
    }

    async fn publish_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        Ok(())
    }
}

#[test]
fn production_notification_hooks_fire_from_the_turn_lifecycle() {
    let machine = Machine::open().expect("the native test host opens");
    let notifications = NativeNotifications::new(&machine, &OutputBell);
    notifications.set_preferences(Preferences {
        turn_end: true,
        attention_required: true,
        max: false,
    });
    let view = notifications
        .configure_lifecycle()
        .expect("the production handlers register");
    assert!(view.has_post_turn_end());
    assert!(view.has_attention_required());

    let scope = Scope::interactive(machine.working_directory.clone());
    let lifecycle = LifecycleContext::new(&view, &scope);
    let tracer = Tracer::disabled();
    let mut finalization = TurnFinalizationGuard::new(&Closing, &tracer, TurnId::new(7), lifecycle);
    block_on(finalization.finish(TurnPresentationOutcome::Completed, Some(Disposition::Completed), None))
        .expect("the turn finishes");

    block_on(trogonai_harness_agent::dispatch_attention_required_checkpoint(
        &LifecycleContext::new(&view, &scope),
        AttentionRequiredCheckpoint {
            turn: TurnId::new(8),
            kind: AttentionKind::Question,
        },
    ));

    let ready = notifications
        .sink
        .queue
        .lock()
        .expect("the notification queue is available")
        .take_ready(true);
    assert_eq!(ready.turn_end_success, 0);
    assert_eq!(ready.attention_required, 1);

    notifications.presentation_finished();
    let ready = notifications
        .sink
        .queue
        .lock()
        .expect("the notification queue is available")
        .take_ready(false);
    assert_eq!(ready.turn_end_success, 1);
    assert_eq!(ready.attention_required, 0);
}

#[derive(Default)]
struct PipelineProbe {
    commands: Mutex<Vec<HostCommand>>,
    saw_cancelled_token: AtomicBool,
}

#[async_trait]
impl PipelineSpawn for PipelineProbe {
    async fn start(
        &self,
        pipeline: Pipeline,
    ) -> Result<trogonai_harness_host::PipelineEvents, trogonai_harness_host::ProcessError> {
        self.saw_cancelled_token
            .store(pipeline.cancel.is_cancelled(), Ordering::SeqCst);
        self.commands
            .lock()
            .expect("the probe lock is available")
            .extend(pipeline.stages);
        Ok(Box::pin(futures_util::stream::iter([Ok(PipelineEvent::Ended {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::ExitStatus::Code(0),
        })])))
    }
}

fn fetcher_files() -> Arc<dyn FileSystem> {
    Arc::new(MemoryFileSystem::new().with_file(trogonai_harness_workspace::TRUSTED_GIT_PROGRAMS[0], "#!/bin/sh\n"))
}

#[test]
fn native_skill_fetcher_uses_shallow_git_clone_and_shared_cancellation() {
    let probe = Arc::new(PipelineProbe::default());
    let cancel = CancelToken::new();
    cancel.cancel();
    let fetcher = NativeSkillFetcher::new(probe.clone(), fetcher_files(), cancel);

    block_on(fetcher.clone_into("https://github.com/acme/skills.git", Path::new("/tmp/trogonai-skills")))
        .expect("the scripted clone succeeds");

    assert!(probe.saw_cancelled_token.load(Ordering::SeqCst));
    let commands = probe.commands.lock().expect("the commands were recorded");
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].program, trogonai_harness_workspace::TRUSTED_GIT_PROGRAMS[0]);
    let mut expected: Vec<String> = trogonai_harness_workspace::CLONE_PROGRAMS_OFF
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect();
    expected.extend(
        [
            "clone",
            "--no-local",
            "--no-hardlinks",
            "--no-recurse-submodules",
            "--depth",
            "1",
            "https://github.com/acme/skills.git",
            "/tmp/trogonai-skills",
        ]
        .map(str::to_owned),
    );
    assert_eq!(commands[0].args, expected);
}

#[test]
fn native_skill_fetcher_refuses_a_local_path_or_a_non_https_source() {
    let probe = Arc::new(PipelineProbe::default());
    let fetcher = NativeSkillFetcher::new(probe.clone(), fetcher_files(), CancelToken::new());

    for refused in [
        "/etc/passwd",
        "../escaped-repo",
        "file:///etc/passwd",
        "http://example.test/acme/skills.git",
    ] {
        block_on(fetcher.clone_into(refused, Path::new("/tmp/trogonai-skills")))
            .expect_err("a local path or a non-https source is refused");
    }

    assert!(
        probe.commands.lock().expect("the commands were recorded").is_empty(),
        "a refused source never reaches git"
    );
}

#[test]
fn full_entry_limits_use_configured_defaults() {
    let full = ToolLimits::FULL;
    assert_eq!(full.max_list_entries, 100);
    assert_eq!(full.max_read_file_bytes, 50 * 1024);
    assert_eq!(full.max_read_file_lines, 400);
    assert_eq!(full.max_read_file_line_len, 2000);
    assert_eq!(full.max_command_output_bytes.max_bytes, 64 * 1024);
    assert_eq!(full.max_tool_result_bytes, OutputLimit::DEFAULT);
    assert_eq!(full.max_history_turns, 8);
    assert_eq!(ToolLimits::NONE.max_tool_result_bytes.max_bytes, 0);
}

/// An [`AsyncByteSource`] that reports the far end already closed, on the
/// very first read. Never touches real stdin.
struct ClosedInput;

#[async_trait(?Send)]
impl AsyncByteSource for ClosedInput {
    async fn read(&mut self, _destination: &mut [u8]) -> usize {
        0
    }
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

#[test]
fn unit_tests_do_not_install_the_real_platform_secret_store() {
    let deps = test_deps(&[]);
    assert_eq!(
        deps.profile().profile_secret_store().backend_label(),
        "profile file",
        "trogonai-cli tests compile with cfg(test), so they keep the profile file \
             rather than talking to the Keychain"
    );
}

#[test]
fn opening_the_profile_needs_home() {
    let machine = Machine::over(
        Arc::new(environment(&[])),
        std::env::current_dir().expect("a working directory"),
        SystemEntropy::open().expect("entropy opens"),
        Arc::new(RecordingAcpStreams::default()),
    );
    assert!(matches!(ProfileSeams::open(&machine), Err(EntryError::NoHome)));
    assert_eq!(
        EntryError::NoHome.to_string(),
        "HOME is not set, so the profile directory is unavailable"
    );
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

/// A loopback issuer answering the four device-flow requests `trogonai-agent login`
/// makes, by URL: discovery, the device code, the token poll, and the
/// teams fetch. The teams fetch hands back exactly one team, so
/// `team_choice` (`teams.rs`) picks it automatically
/// (`TeamChoice::Only`) without a terminal prompt: a Gateway credential
/// with no team blocks provider activation
/// (`credential_blocks_preparation` in `credentials.rs` requires
/// `gateway_team()` to be `Some`), so a teamless session would not reach
/// `RunResult::HandledSuccess` here.
struct DeviceFlowIssuer {
    issuer: String,
    token_gate: Option<Arc<TokenGate>>,
}

/// Holds the token endpoint back so a test can look at a sign-in that is
/// still waiting for approval.
struct TokenGate {
    open: std::sync::Mutex<bool>,
    changed: std::sync::Condvar,
}

impl TokenGate {
    fn closed() -> Arc<Self> {
        Arc::new(Self {
            open: std::sync::Mutex::new(false),
            changed: std::sync::Condvar::new(),
        })
    }

    fn open(&self) {
        *self.open.lock().expect("gate lock") = true;
        self.changed.notify_all();
    }

    fn wait_until_open(&self) {
        let open = self.open.lock().expect("gate lock");
        let _ = self
            .changed
            .wait_timeout_while(open, std::time::Duration::from_secs(10), |open| !*open)
            .expect("gate wait");
    }
}

impl DeviceFlowIssuer {
    fn device_endpoint(&self) -> String {
        format!("{}/device", self.issuer)
    }

    fn token_endpoint(&self) -> String {
        format!("{}/token", self.issuer)
    }

    fn teams_endpoint(&self) -> String {
        format!("{}/v2/teams", self.issuer)
    }
}

#[async_trait]
impl OAuthTransport for DeviceFlowIssuer {
    async fn execute(
        &self,
        request: trogonai_harness_auth::Request<'_>,
    ) -> Result<trogonai_harness_auth::Response, trogonai_harness_auth::TransportError> {
        if request.url == format!("{}/.well-known/openid-configuration", self.issuer) {
            assert_eq!(request.method, trogonai_harness_auth::Method::Get);
            return Ok(trogonai_harness_auth::Response::accepted(
                trogonai_harness_auth::SecretBytes::from_text(&format!(
                    "{{\"issuer\":\"{}\",\"device_authorization_endpoint\":\"{}\",\
                         \"token_endpoint\":\"{}\"}}",
                    self.issuer,
                    self.device_endpoint(),
                    self.token_endpoint(),
                )),
            ));
        }
        if request.url == self.device_endpoint() {
            assert_eq!(request.method, trogonai_harness_auth::Method::PostForm);
            return Ok(trogonai_harness_auth::Response::accepted(
                trogonai_harness_auth::SecretBytes::from_text(
                    "{\"device_code\":\"dc_test_1\",\"user_code\":\"ABCD-EFGH\",\
                     \"verification_uri\":\"http://localhost:43123/activate\",\
                     \"expires_in\":600,\"interval\":1}",
                ),
            ));
        }
        if request.url == self.token_endpoint() {
            assert_eq!(request.method, trogonai_harness_auth::Method::PostForm);
            if let Some(gate) = &self.token_gate {
                gate.wait_until_open();
            }
            return Ok(trogonai_harness_auth::Response::accepted(
                trogonai_harness_auth::SecretBytes::from_text(
                    "{\"token_type\":\"Bearer\",\"access_token\":\"at_test_1\",\
                     \"refresh_token\":\"rt_test_1\",\"expires_in\":3600,\
                     \"scope\":\"openid offline_access\"}",
                ),
            ));
        }
        if request.url == self.teams_endpoint() {
            assert_eq!(request.method, trogonai_harness_auth::Method::Get);
            return Ok(trogonai_harness_auth::Response::accepted(
                trogonai_harness_auth::SecretBytes::from_text(
                    "{\"teams\":[{\"id\":\"r-team\",\"slug\":\"acme\",\"name\":\"Acme\"}]}",
                ),
            ));
        }
        Err(trogonai_harness_auth::TransportError::Failed(format!(
            "device-flow test double answers only discovery, the device endpoint, the \
                 token endpoint and the teams endpoint, not {}",
            request.url
        )))
    }
}

/// An `HttpTransport` answering the one request `trogonai-agent login`'s catalog
/// validation makes: a `GET` for the Gateway model catalog.
fn gateway_catalog_http() -> Arc<dyn HttpTransport> {
    Arc::new(trogonai_harness_host::memory::ScriptedTransport::new().answering(
        trogonai_harness_host::memory::ScriptedReply::json(
            r#"{"data":[{"id":"vercel/rust-model","type":"language"}]}"#,
        ),
    ))
}

fn test_deps_with_login_seams(pairs: &[(&str, &str)]) -> Rc<EntryDeps> {
    let machine = Machine::over(
        Arc::new(environment(pairs)),
        std::env::current_dir().expect("a working directory"),
        SystemEntropy::open().expect("entropy opens"),
        Arc::new(RecordingAcpStreams::default()),
    );
    let home = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let transport: Arc<dyn OAuthTransport> = Arc::new(DeviceFlowIssuer {
        issuer: "http://localhost:43123".to_owned(),
        token_gate: None,
    });
    let profile = ProfileSeams::over_with_seams(
        &machine,
        home,
        PathBuf::from("/home/ada"),
        transport,
        gateway_catalog_http(),
    );
    Rc::new(EntryDeps::over(machine, profile))
}

#[test]
fn trogonai_login_reaching_run_login_signs_in_through_the_device_flow_and_saves_the_session() {
    let entry = test_deps_with_login_seams(&[(trogonai_harness_auth::E2E_ISSUER_VARIABLE, "http://localhost:43123")]);
    let (deps, stdout, stderr) = recording_provider_auth_deps(&entry);

    let outcome = entry.run_login(Some(ProviderId::Gateway), &deps);

    assert!(matches!(outcome, RunResult::HandledSuccess));
    assert_eq!(
        *stdout.borrow(),
        "Signed in to Vercel.\nAI Gateway access may still require billing or API setup \
             for the selected account.\n"
    );
    assert!(stderr.borrow().is_empty());

    let saved = block_on(entry.profile().sessions().read()).expect("a session was saved");
    assert_eq!(saved.issuer, "http://localhost:43123");
    assert_eq!(saved.client_id, trogonai_harness_auth::DEFAULT_CLIENT_ID);
    assert_eq!(saved.access_token.expose(), "at_test_1");
    assert_eq!(saved.refresh_token.expose(), "rt_test_1");
    assert_eq!(saved.scope, "openid offline_access");
    assert_eq!(saved.token_type, "Bearer");
    assert_eq!(saved.team_id.as_deref(), Some("r-team"));
    assert_eq!(saved.team_slug.as_deref(), Some("acme"));
}

/// `native_tool_registry` is the production headless composition root
/// (`run_before_interactive` reaches it through `deps.config` for every
/// headless subcommand, `ask` included). Registry membership is not the
/// claim: the call below runs through the tool this function actually
/// returns, over the real `Machine::managed_skill_locks` seam against a
/// real directory on disk, the same as a shipped binary would.
#[test]
fn install_skill_registered_by_native_tool_registry_actually_installs() {
    let home = std::env::temp_dir().join(format!(
        "trogonai-install-skill-native-tool-registry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&home).expect("a fresh temp HOME directory can be created");
    let home = home.canonicalize().expect("the scratch HOME was just created");

    let deps = test_deps(&[("HOME", home.to_str().expect("a temp path is utf8"))]);
    let registry = deps.native_tool_registry(
        Arc::new(ResolvedCredential::unresolved()),
        trogonai_harness_skills::SharedSymlinkAuthorities::default(),
        trogonai_harness_skills::SkillLoadLog::default(),
    );
    let install_skill = registry
        .get(&ToolName::new("install_skill").expect("a shipped tool name"))
        .expect("install_skill is registered by the production headless composition root");

    let files = MemoryFileSystem::new().with_file(
        "/repo/workflow/SKILL.md",
        "---\nname: workflow\ndescription: a helper\n---\n\nsteps\n",
    );
    let context = ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: trogonai_harness_host::memory::memory_host(files.clone()),
        session_id: SessionId::new("native-headless-test").expect("a valid session id"),
        call_id: ToolCallId::new("install-1").expect("a call id is a name"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/repo")],
        home: Some(PathBuf::from("/home/dev")),
        tool_result_store: None,
    };

    let outcome = block_on(install_skill.call(serde_json::json!({"source": "/repo", "skill": "workflow"}), &context))
        .expect("a real install call through the production registration succeeds");

    assert_eq!(outcome.content, "Installed 1 skill(s) into trogonai.\n- workflow\n");
    let installed_at = deps.profile.managed_skills_dir().join("workflow/SKILL.md");
    let installed = block_on(files.read(&installed_at))
        .expect("the skill was written to the profile's real managed skills directory");
    assert!(
        String::from_utf8(installed).expect("text").contains("name: workflow"),
        "the file written under the managed skills dir should be the skill trogonai just installed"
    );

    let _ = std::fs::remove_dir_all(&home);
}

/// A future that is `Pending` exactly once, then `Ready`, giving a race
/// built on it one real yield point. [`FixedTimer::sleep`] resolves on
/// first poll with no genuine suspension, which would otherwise let
/// [`trogonai_harness_cli::ask::question_asker::NativeWorkerAsker::ask`]'s own
/// cancellation-poll loop spin to completion inside a single `poll` call
/// without ever handing control back to `select` to notice the answer
/// future resolving. Same pattern as `crate::launcher`'s and
/// `trogonai_harness_cli::ask::question_asker`'s own `StepOnce`, needed here for the
/// same reason: a call driven on a background thread while this test
/// thread submits the answer or cancels the token.
struct StepOnce {
    stepped: bool,
}

impl std::future::Future for StepOnce {
    type Output = ();

    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        if self.stepped {
            std::task::Poll::Ready(())
        } else {
            self.stepped = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

struct YieldingTimer {
    inner: FixedTimer,
}

#[async_trait]
impl Timer for YieldingTimer {
    async fn sleep(&self, duration: Duration) {
        StepOnce { stepped: false }.await;
        self.inner.sleep(duration).await;
    }
}

fn yielding_timer() -> Arc<dyn Timer> {
    Arc::new(YieldingTimer {
        inner: FixedTimer::default(),
    })
}

/// Waits until `worker` shows the batch `ask_user_question.call(...)`
/// just put on it, then runs `act` on a background thread so the test
/// thread stays free to `block_on` the call itself. `dyn Tool` is not
/// `Sync`, so the call has to be driven on the thread that owns it; what
/// moves to the background here is only ever the worker handle a person
/// answering (or the surface cancelling) would touch.
fn act_on_pending_batch_in_background(
    worker: Arc<Mutex<WorkerRuntime>>,
    act: impl FnOnce(&Arc<Mutex<WorkerRuntime>>) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for _ in 0..1000 {
            if worker
                .lock()
                .expect("the worker lock is not poisoned")
                .snapshot_pending_question_batch()
                .is_some()
            {
                act(&worker);
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("no question batch appeared on the worker in time");
    })
}

/// Ending the TUI with two presses of Ctrl-C writes the line that says when
/// the exit was requested, through the tracer the machine's environment
/// selects. This runs the whole native composition over a scripted terminal,
/// since the tracer is chosen where the application is composed.
#[test]
fn a_ctrl_c_exit_writes_its_shutdown_line_to_the_configured_trace_log() {
    let home = std::env::temp_dir().join(format!(
        "trogonai-tui-shutdown-trace-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos()
    ));
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).expect("a fresh temp HOME directory can be created");
    let home = home.canonicalize().expect("the scratch HOME was just created");
    let workspace = home.join("workspace");
    let trace = home.join("trace.log");
    // A provider on this machine, so startup asks no outside service for models.
    let profile = home.join(Profile::DIR_NAME);
    let settings = profile.join("settings.json");
    std::fs::create_dir(&profile).expect("the profile directory can be created");
    std::fs::write(
        &settings,
        serde_json::json!({
            "context": false,
            "session_titles": false,
            "provider": "local",
            "models": {"local": "local/model"},
            "providers": {"local": {
                "protocol": "openai-chat-completions",
                "base_url": "http://127.0.0.1:9/v1",
                "auth": {"type": "none"},
                "tool_choice_mode": "send"
            }}
        })
        .to_string(),
    )
    .expect("the settings can be written");
    // The profile is refused when its group can write to it, as a umask of 002 allows.
    #[cfg(unix)]
    for (path, mode) in [(&profile, 0o700), (&settings, 0o600)] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("the profile can be made private");
    }
    let machine = Machine::over(
        Arc::new(environment(&[
            ("HOME", home.to_str().expect("a temp path is utf8")),
            ("PATH", "/usr/bin:/bin"),
            ("SHELL", "/bin/sh"),
            ("TERM", "xterm-256color"),
            // Detecting the theme reads the terminal's reply from the input,
            // which would take the scripted presses for that reply.
            ("TROGONAI_AGENT_THEME", "dark"),
            ("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1"),
            ("TROGONAI_AGENT_AUTO_UPGRADE", "0"),
            ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().expect("a temp path is utf8")),
            ("TROGONAI_AGENT_TRACE_SCOPES", "shutdown"),
        ])),
        workspace,
        SystemEntropy::open().expect("entropy opens"),
        Arc::new(RecordingAcpStreams::default()),
    );
    // Hangs up once both presses are read, so a missed exit fails the test
    // instead of leaving it waiting for input.
    let input = trogonai_harness_host::terminal_input::ScriptedTerminalInput::closing(b"\x03\x03");

    let code = run_native_interactive(
        InteractiveLaunch::default(),
        &machine,
        &trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode,
        &input,
        &trogonai_harness_host::terminal_output::CapturingTerminalOutput::new(),
        &trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
            trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
        ),
        &trogonai_harness_host::NoTerminalTitle,
    );

    let traced = std::fs::read_to_string(&trace).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&home);
    assert_eq!(code, 0, "the session ends without an error");
    assert_eq!(
        traced.matches("event=ctrl_c_exit_activated active_turn=false").count(),
        1,
        "the exit request is traced once: {traced:?}"
    );
}

/// Tests `register_ask_user_question_interactive`, the free
/// function `run_native_interactive` itself calls to register the tool
/// with a real asker: the same production call, not a copy of its body,
/// driven through a real `call()` that blocks on the same
/// `WorkerRuntime::ask_question_batch` the footer question panel would
/// answer, then resolves once this test submits an answer to it.
#[test]
fn ask_user_question_registered_the_way_run_native_interactive_registers_it_answers_from_the_worker() {
    let worker = Arc::new(Mutex::new(WorkerRuntime::new()));
    let transcript = Arc::new(std::sync::Mutex::new(TranscriptRuntime::default()));
    let timer = yielding_timer();
    let tracer = Arc::new(Tracer::disabled());
    let cancel = CancelToken::new();

    let mut registry = builtin_registry("/managed/skills");
    register_ask_user_question_interactive(&mut registry, &worker, &transcript, &timer, &tracer, &cancel)
        .expect("ask_user_question has a distinct shipped name");
    let ask_user_question = registry
        .get(&ToolName::new("ask_user_question").expect("a shipped tool name"))
        .expect(
            "register_ask_user_question_interactive registers ask_user_question under its \
                 shipped name",
        );

    let context = ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: trogonai_harness_host::memory::memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("native-interactive-ask-test").expect("a valid session id"),
        call_id: ToolCallId::new("ask-1").expect("a call id is a name"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/repo")],
        home: Some(PathBuf::from("/home/dev")),
        tool_result_store: None,
    };

    let handle = act_on_pending_batch_in_background(Arc::clone(&worker), |worker| {
        worker
            .lock()
            .expect("the worker lock is not poisoned")
            .submit_question_batch_answer(Some(vec!["a".to_owned()]), &Tracer::disabled());
    });

    let outcome = block_on(ask_user_question.call(
        serde_json::json!({
            "questions": [
                {"question": "which path?", "options": [{"label": "a"}, {"label": "b"}]}
            ]
        }),
        &context,
    ))
    .expect("a real answer through the interactive registration succeeds");
    handle.join().expect("the answering thread does not panic");

    let expected = trogonai_harness_agent::question_answer::encode(
        &[trogonai_harness_types::question::QuestionBatchEntry::new(
            "which path?",
            vec![
                trogonai_harness_types::question::QuestionOption::new("a"),
                trogonai_harness_types::question::QuestionOption::new("b"),
            ],
        )],
        &["a".to_owned()],
    )
    .expect("one question paired with one answer encodes");
    assert_eq!(
        outcome.content, expected,
        "the answer submitted on the worker should come back as the same encoded \
             question/answer pairing ask_question_batch produces for any other asker"
    );

    assert!(
        transcript
            .lock()
            .expect("the transcript lock is not poisoned")
            .render_requests
            .has_reason(Reason::Modal),
        "asking should have woken the transcript's modal render the same way the footer \
             question panel expects to notice a pending batch"
    );
}

/// Cancelling the turn while `ask_user_question` is waiting on the
/// worker withdraws the pending batch and comes back as
/// [`ToolError::Cancelled`], the same mapping
/// [`trogonai_harness_agent::question_tool::AskUserQuestionTool::call`] gives any
/// other asker's [`trogonai_harness_agent::question_tool::AskFailureError::Interrupted`].
#[test]
fn ask_user_question_registered_the_way_run_native_interactive_registers_it_is_cancelled_by_the_composition_wide_token()
{
    let worker = Arc::new(Mutex::new(WorkerRuntime::new()));
    let transcript = Arc::new(std::sync::Mutex::new(TranscriptRuntime::default()));
    let timer = yielding_timer();
    let tracer = Arc::new(Tracer::disabled());
    let cancel = CancelToken::new();

    let mut registry = builtin_registry("/managed/skills");
    register_ask_user_question_interactive(&mut registry, &worker, &transcript, &timer, &tracer, &cancel)
        .expect("ask_user_question has a distinct shipped name");
    let ask_user_question = registry
        .get(&ToolName::new("ask_user_question").expect("a shipped tool name"))
        .expect(
            "register_ask_user_question_interactive registers ask_user_question under its \
                 shipped name",
        );

    let context = ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: trogonai_harness_host::memory::memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("native-interactive-ask-cancel-test").expect("a valid session id"),
        call_id: ToolCallId::new("ask-2").expect("a call id is a name"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/repo")],
        home: Some(PathBuf::from("/home/dev")),
        tool_result_store: None,
    };

    // The composition-wide token, not the per-call `ToolContext.cancel`:
    // `AskUserQuestionTool::call`'s `_context` parameter is unused, so
    // the asker baked in at registration is the only thing that can stop
    // this call, matching `NativeLiveMcpCaller`'s own
    // `cancel: self.cancel.clone()` precedent.
    let handle = act_on_pending_batch_in_background(Arc::clone(&worker), move |_worker| {
        cancel.cancel();
    });

    let outcome = block_on(ask_user_question.call(
        serde_json::json!({
            "questions": [
                {"question": "which path?", "options": [{"label": "a"}, {"label": "b"}]}
            ]
        }),
        &context,
    ));
    handle.join().expect("the cancelling thread does not panic");
    assert!(
        matches!(outcome, Err(trogonai_harness_contracts::ToolError::Cancelled)),
        "cancelling the composition-wide token should surface as ToolError::Cancelled, not \
             a hang or a different error: got {outcome:?}"
    );
    assert!(
        worker
            .lock()
            .expect("the worker lock is not poisoned")
            .snapshot_pending_question_batch()
            .is_none(),
        "the withdrawn batch should not still be pending after cancellation"
    );
}

#[test]
fn applied_interactive_launch_preserves_resume_and_modifiers() {
    let launch = InteractiveLaunch {
        requested_resume: Some(trogonai_harness_cli::surface::parse::ResumeTarget::Id("sess-1".into())),
        upgrade_relaunch: true,
        record_requested: true,
        modifiers: trogonai_harness_cli::surface::parse::LaunchModifiers {
            context_limit_overrides: Vec::new(),
            additional_directories: vec![std::path::PathBuf::from("/tmp/extra")],
            saved_directories_suppressed: true,
            ..trogonai_harness_cli::surface::parse::LaunchModifiers::default()
        },
    };
    let applied = applied_interactive_launch(&launch);
    assert_eq!(applied.requested_resume, Some(LaunchResumeTarget::Id("sess-1".into())));
    assert!(applied.upgrade_relaunch);
    assert!(applied.record_requested);
    assert_eq!(
        applied.additional_directories,
        vec![std::path::PathBuf::from("/tmp/extra")]
    );
    assert!(applied.saved_directories_suppressed);
}

#[test]
fn native_clear_probe_uses_shadow_cursor_row_and_cools_down_between_keys() {
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(80, 24).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    assert_eq!(native_clear_probe_expected_row(&mut frame, Duration::ZERO), Some(1));
    assert_eq!(
        native_clear_probe_expected_row(&mut frame, Duration::from_secs(1)),
        None
    );
    assert_eq!(
        native_clear_probe_expected_row(&mut frame, NATIVE_CLEAR_PROBE_COOLDOWN),
        Some(1)
    );
}

#[test]
fn native_clear_resets_only_the_visual_epoch_and_keeps_live_frame_state() {
    let mut transcript = TranscriptRuntime::default();
    transcript.write_transcript(b"old visible history", true);
    let pinned_id = transcript.store.append_pinned_tool_status_atomic(b"live tool status");
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(80, 24).expect("valid terminal grid")),
        composer: "held draft".to_owned(),
        pending_images: vec![trogonai_harness_types::ImageAttachment {
            id: 1,
            path: "draft.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: Some("draft.snapshot".to_owned()),
            snapshot_sha256: Some("hash".to_owned()),
        }],
        ..NativeFrameState::default()
    };
    let theme = RenderTheme::default();
    let welcome = trogonai_harness_render::facade::welcome_message(env!("CARGO_PKG_VERSION"), &theme);

    reset_native_visual_epoch(&mut transcript, &mut frame, &theme);

    assert!(transcript.terminal_reset_pending);
    assert!(frame.shadow.is_none());
    assert_eq!(frame.composer, "held draft");
    assert_eq!(frame.pending_images.len(), 1);
    assert!(transcript.entries().iter().any(|entry| matches!(
        entry,
        trogonai_harness_render::transcript_blocks::TranscriptEntry::RawBytes {
            bytes,
            class: RawEntryClass::Welcome,
            ..
        } if bytes == welcome.as_bytes()
    )));
    assert!(transcript.entries().iter().any(|entry| matches!(
        entry,
        trogonai_harness_render::transcript_blocks::TranscriptEntry::RawBytes {
            id,
            lifecycle_pinned: true,
            bytes,
            ..
        } if *id == pinned_id && bytes == b"live tool status"
    )));
    assert!(!transcript.entries().iter().any(|entry| matches!(
        entry,
        trogonai_harness_render::transcript_blocks::TranscriptEntry::RawBytes { bytes, .. }
            if bytes == b"old visible history"
    )));
}

#[test]
fn native_frame_flush_emits_transcript_mutations_without_redundant_frames() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    transcript.write_transcript(b"retained transcript mutation", true);
    assert_eq!(
        flush_native_frame(
            &output,
            &mut transcript,
            &mut frame,
            &frame_session_state(),
            1,
            StreamState::default(),
            false,
            1,
            None,
            None,
            false,
            false,
            false,
            SessionMenuProjection::default(),
            SettingsMenuProjection::default(),
            StatuslineMenuProjection::default(),
            WorkspaceMenuProjection::default(),
            HelpMenuProjection::default(),
            SkillsMenuProjection::default(),
            UsageMenuProjection::default(),
            ModelMenuProjection::default(),
            McpMenuRows::default(),
            trogonai_harness_auth::PickerView::default(),
            InfoPanelRows::default(),
        )
        .expect("first frame commits"),
        trogonai_harness_core::app_render_runtime::FrameFlush::Committed
    );
    let first_frame = output.written();
    assert!(
        first_frame
            .windows(b"retained transcript mutation".len())
            .any(|window| window == b"retained transcript mutation")
    );

    transcript
        .write_user_prompt_card(trogonai_harness_types::UserTurn::new("hello"), false, &[])
        .expect("user prompt card is retained");
    assert_eq!(
        flush_native_frame(
            &output,
            &mut transcript,
            &mut frame,
            &frame_session_state(),
            2,
            StreamState::default(),
            false,
            2,
            None,
            None,
            false,
            false,
            false,
            SessionMenuProjection::default(),
            SettingsMenuProjection::default(),
            StatuslineMenuProjection::default(),
            WorkspaceMenuProjection::default(),
            HelpMenuProjection::default(),
            SkillsMenuProjection::default(),
            UsageMenuProjection::default(),
            ModelMenuProjection::default(),
            McpMenuRows::default(),
            trogonai_harness_auth::PickerView::default(),
            InfoPanelRows::default(),
        )
        .expect("user prompt frame commits"),
        trogonai_harness_core::app_render_runtime::FrameFlush::Committed
    );
    let prompt_frame = output.written();
    assert!(prompt_frame.windows(b"hello".len()).any(|window| window == b"hello"));

    transcript.render_requests.request(Reason::Footer);
    assert_eq!(
        flush_native_frame(
            &output,
            &mut transcript,
            &mut frame,
            &frame_session_state(),
            3,
            StreamState::default(),
            false,
            3,
            None,
            None,
            false,
            false,
            false,
            SessionMenuProjection::default(),
            SettingsMenuProjection::default(),
            StatuslineMenuProjection::default(),
            WorkspaceMenuProjection::default(),
            HelpMenuProjection::default(),
            SkillsMenuProjection::default(),
            UsageMenuProjection::default(),
            ModelMenuProjection::default(),
            McpMenuRows::default(),
            trogonai_harness_auth::PickerView::default(),
            InfoPanelRows::default(),
        )
        .expect("unchanged frame commits"),
        trogonai_harness_core::app_render_runtime::FrameFlush::Committed
    );
    assert_eq!(output.written(), prompt_frame);
}

/// A first Ctrl-C arms `Gestures`, not the footer directly, so this starts
/// from that real gesture state and flows it through `flush_native_frame`
/// the way `App::flush_requested_frame` does, rather than hand-building a
/// `RenderContext` with the bit already set.
#[test]
fn a_first_ctrl_c_arms_the_gesture_and_the_flushed_frame_shows_the_exit_confirmation_hint() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let mut gestures = trogonai_harness_input::Gestures::default();
    assert_eq!(
        gestures.press_ctrl_c_exit(trogonai_harness_types::UnixMillis::new(0)),
        trogonai_harness_input::Press::Armed
    );
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        gestures.is_ctrl_c_exit_armed(),
        gestures.is_escape_clear_armed(),
        gestures.is_escape_interrupt_armed(),
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        UsageMenuProjection::default(),
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("armed ctrl-c frame commits");

    let painted = output.written();
    assert!(
        painted
            .windows(b"press ctrl+c again to exit".len())
            .any(|window| window == b"press ctrl+c again to exit"),
        "a user who presses ctrl+c once should see the exit confirmation hint in the footer"
    );
}

const TMUX_MODE_SAFE_HISTORY_CLEAR: &str = "#{?pane_in_mode,,clear-history -t #{pane_id}}";

#[derive(Default)]
struct RecordingTmuxProcess {
    commands: Mutex<Vec<Vec<String>>>,
    refuse: bool,
}

impl RecordingTmuxProcess {
    fn commands(&self) -> Vec<Vec<String>> {
        self.commands.lock().expect("a test lock").clone()
    }
}

#[async_trait::async_trait]
impl ProcessSpawn for RecordingTmuxProcess {
    async fn run(
        &self,
        command: HostCommand,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        let mut argv = vec![command.program.clone()];
        argv.extend(command.args.iter().cloned());
        self.commands.lock().expect("a test lock").push(argv);
        if self.refuse {
            return Err(trogonai_harness_host::ProcessError::NotFound("tmux".to_owned()));
        }
        Ok(trogonai_harness_host::ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::ExitStatus::Code(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
}

fn tmux_reset_frame_state(process: &Arc<RecordingTmuxProcess>, environment: MapEnvironment) -> NativeFrameState {
    NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        tmux_reset: Some(NativeTmuxReset {
            process: Arc::clone(process) as Arc<dyn ProcessSpawn>,
            timer: Arc::new(FixedTimer::default()),
            environment: Arc::new(environment),
            tracer: Arc::new(Tracer::disabled()),
        }),
        ..NativeFrameState::default()
    }
}

fn reset_pending_transcript() -> TranscriptRuntime {
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    }
}

fn frame_session_state() -> NativeSessionCommandState {
    NativeSessionCommandState {
        model: SettingsModel::new(DEFAULT_MODEL).expect("the default model is valid"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
        permission_mode: PermissionMode::default(),
        prompt_history_enabled: true,
    }
}

fn flush_footer_frame(
    output: &trogonai_harness_host::terminal_output::CapturingTerminalOutput,
    transcript: &mut TranscriptRuntime,
    frame: &mut NativeFrameState,
) -> Result<trogonai_harness_core::app_render_runtime::FrameFlush, String> {
    transcript.render_requests.request(Reason::Footer);
    flush_native_frame(
        output,
        transcript,
        frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        false,
        false,
        false,
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        UsageMenuProjection::default(),
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
}

fn inside_tmux_pane(pane: &str) -> MapEnvironment {
    MapEnvironment::new()
        .with("TMUX", "/tmp/tmux-test/default,1,0")
        .with("TMUX_PANE", pane)
}

#[test]
fn a_terminal_resetting_frame_inside_tmux_lets_the_server_decide_the_history_clear() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let process = Arc::new(RecordingTmuxProcess::default());
    let mut transcript = reset_pending_transcript();
    let mut frame = tmux_reset_frame_state(&process, inside_tmux_pane("%7"));

    flush_footer_frame(&output, &mut transcript, &mut frame).expect("reset frame commits");

    assert_eq!(
        process.commands(),
        vec![
            vec!["tmux", "capture-pane", "-p", "-t", "%7"],
            vec!["tmux", "run-shell", "-C", "-t", "%7", TMUX_MODE_SAFE_HISTORY_CLEAR],
        ],
        "the pane mode is evaluated by the tmux server, never by a separate client query"
    );
    assert!(
        output.written().starts_with(b"\x1b[0m\x1b[3J\x1b[2J\x1b[H"),
        "tmux is cleared before the reset frame paints"
    );
    assert!(!transcript.terminal_reset_pending);
}

#[test]
fn a_terminal_resetting_frame_outside_tmux_runs_no_tmux_command() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let process = Arc::new(RecordingTmuxProcess::default());
    let mut transcript = reset_pending_transcript();
    let mut frame = tmux_reset_frame_state(&process, MapEnvironment::new().with("TMUX_PANE", "%7"));

    flush_footer_frame(&output, &mut transcript, &mut frame).expect("reset frame commits");

    assert!(process.commands().is_empty());
}

#[test]
fn a_frame_that_does_not_reset_the_terminal_leaves_tmux_history_alone() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let process = Arc::new(RecordingTmuxProcess::default());
    let mut transcript = reset_pending_transcript();
    let mut frame = tmux_reset_frame_state(&process, inside_tmux_pane("%7"));
    flush_footer_frame(&output, &mut transcript, &mut frame).expect("reset frame commits");
    let after_reset = process.commands().len();

    flush_footer_frame(&output, &mut transcript, &mut frame).expect("footer frame commits");

    assert_eq!(process.commands().len(), after_reset);
}

#[test]
fn a_terminal_resetting_frame_under_the_full_transcript_leaves_tmux_alone() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let process = Arc::new(RecordingTmuxProcess::default());
    let mut transcript = reset_pending_transcript();
    transcript.transcript_depth = trogonai_harness_output::Depth::Full;
    let mut frame = tmux_reset_frame_state(&process, inside_tmux_pane("%7"));

    let _ = flush_footer_frame(&output, &mut transcript, &mut frame);

    assert!(process.commands().is_empty());
}

#[test]
fn a_tmux_that_cannot_run_does_not_fail_the_reset_frame() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let process = Arc::new(RecordingTmuxProcess {
        refuse: true,
        ..RecordingTmuxProcess::default()
    });
    let mut transcript = reset_pending_transcript();
    let mut frame = tmux_reset_frame_state(&process, inside_tmux_pane("%7"));

    assert_eq!(
        flush_footer_frame(&output, &mut transcript, &mut frame).expect("reset frame commits despite tmux failing"),
        trogonai_harness_core::app_render_runtime::FrameFlush::Committed
    );
    assert_eq!(process.commands().len(), 2);
    assert!(!transcript.terminal_reset_pending);
}

/// Same wiring as the Ctrl-C hint above, for the other gesture: a first
/// escape arms `Gestures::escape_clear`, and that has to reach the footer
/// through the same `flush_native_frame` path a real keystroke takes.
#[test]
fn a_first_escape_arms_the_gesture_and_the_flushed_frame_shows_the_clear_confirmation_hint() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let mut gestures = trogonai_harness_input::Gestures::default();
    assert_eq!(
        gestures.press_escape_clear(trogonai_harness_types::UnixMillis::new(0)),
        trogonai_harness_input::Press::Armed
    );
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        gestures.is_ctrl_c_exit_armed(),
        gestures.is_escape_clear_armed(),
        gestures.is_escape_interrupt_armed(),
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        UsageMenuProjection::default(),
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("armed escape frame commits");

    let painted = output.written();
    assert!(
        painted
            .windows(b"esc again to clear".len())
            .any(|window| window == b"esc again to clear"),
        "a user who presses escape once should see the clear confirmation hint in the footer"
    );
}

#[test]
fn a_first_escape_arms_the_gesture_and_the_flushed_frame_shows_the_interrupt_confirmation_hint() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let mut gestures = trogonai_harness_input::Gestures::default();
    assert_eq!(
        gestures.press_escape_interrupt(trogonai_harness_types::UnixMillis::new(0)),
        trogonai_harness_input::Press::Armed
    );
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        gestures.is_ctrl_c_exit_armed(),
        gestures.is_escape_clear_armed(),
        gestures.is_escape_interrupt_armed(),
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        UsageMenuProjection::default(),
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("armed escape-interrupt frame commits");

    let painted = output.written();
    assert!(
        painted
            .windows(b"esc again to interrupt".len())
            .any(|window| window == b"esc again to interrupt"),
        "a user who presses escape once to interrupt should see the interrupt confirmation hint in the footer"
    );
}

/// `/usage` flows its menu state through `flush_native_frame` the way
/// `App::render` does, so the footer paints the dashboard rather than an
/// inactive default projection.
#[test]
fn opening_the_usage_menu_without_a_sign_in_flushes_a_frame_saying_so() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let dashboard = offline_usage_dashboard(&clock, &timer);
    dashboard.open_unavailable(trogonai_harness_usage::credential::Unavailable::NoGatewaySignIn);
    let mut usage = UsageMenu::default();
    usage.open(dashboard.snapshot(), dashboard.generation());
    let usage_menu = usage_menu_projection(&usage);
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        false,
        false,
        false,
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        usage_menu,
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("usage-menu frame commits");

    let painted = output.written();
    let expected = b"not signed in to AI Gateway";
    assert!(
        painted.windows(expected.len()).any(|window| window == expected),
        "a user who opens /usage without a sign-in should read why in the footer"
    );
}

/// `open_statusline_menu` calls `ChoiceMenu::open`, so this starts from
/// a real `StatuslineMenu` and flows it through `flush_native_frame` the
/// way `App::render` does, rather than hand-building a `RenderContext`
/// with `statusline_menu.active` already set. Counterfactual: if
/// `NativeFrameRenderer`'s `statusline_menu` field, or the
/// `RenderContext` construction that threads it through, were reverted
/// to `StatuslineMenuProjection::default()`, this test goes red (no
/// "Status line" header painted) while `menu.is_open()` alone would
/// still read true -- exactly the gap a state-only assertion on
/// `runtime.statusline_menu` cannot see.
#[test]
fn opening_the_statusline_menu_flushes_a_frame_showing_its_header() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let mut menu = trogonai_harness_config::menu::statusline_menu();
    menu.open();
    assert!(menu.is_open(), "open must leave the menu open");
    let statusline_menu = statusline_menu_projection(&menu, SettingsCatalogState::default());
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        false,
        false,
        false,
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        statusline_menu,
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        UsageMenuProjection::default(),
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("statusline-menu frame commits");

    let painted = output.written();
    assert!(
        painted
            .windows(b"Status line".len())
            .any(|window| window == b"Status line"),
        "a user who opens /statusline should see the \"Status line\" header in the footer, not an empty (default, inactive) statusline menu"
    );
}

/// `open_workspace_menu` calls `DirectoryMenu::open`, so this starts
/// from a real `DirectoryMenu` and flows it through `flush_native_frame`
/// the way `App::render` does, rather than hand-building a
/// `RenderContext` with `workspace_menu.active` already set.
/// Counterfactual: if `NativeFrameRenderer`'s `workspace_menu` field, or
/// the `RenderContext` construction that threads it through, were
/// reverted to `WorkspaceMenuProjection::default()`, this test goes red
/// (no "Workspace" header painted) while `menu.is_open()` alone would
/// still read true -- exactly the gap a state-only assertion on
/// `runtime.workspace_menu` cannot see.
#[test]
fn opening_the_workspace_menu_flushes_a_frame_showing_its_header() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let mut menu = DirectoryMenu::closed();
    menu.open();
    assert!(menu.is_open(), "open must leave the menu open");
    let workspace_access = WorkspaceAccess::empty(false);
    let workspace_menu = workspace_menu_projection(&menu, "/workspace", &workspace_access);
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        false,
        false,
        false,
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        workspace_menu,
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        UsageMenuProjection::default(),
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("workspace-menu frame commits");

    let painted = output.written();
    assert!(
        painted.windows(b"Workspace".len()).any(|window| window == b"Workspace"),
        "a user who opens /workspace should see the \"Workspace\" header in the footer, not an empty (default, inactive) workspace menu"
    );
}

/// Counterfactual: if `NativeFrameRenderer` stopped threading its
/// `auth_picker` view into the `RenderContext`, the opened picker would
/// stay invisible while `picker.view().active` alone still read true.
#[test]
fn opening_the_auth_picker_flushes_a_frame_showing_its_choices() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let mut state = native_auth_picker::NativeAuthPicker::default();
    state.picker.open(&state.auth);
    assert!(state.view().active, "open must leave the picker active");
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        false,
        false,
        false,
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        UsageMenuProjection::default(),
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        state.view(),
        InfoPanelRows::default(),
    )
    .expect("auth-picker frame commits");

    let painted = output.written();
    assert!(
        painted
            .windows(b"Connections".len())
            .any(|window| window == b"Connections"),
        "a user who opens the credential picker should see its Connections row in the footer"
    );
}

#[test]
fn an_empty_catalog_dollar_query_does_not_claim_a_footer_menu() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let mut skills = trogonai_harness_skills::runtime::SkillRuntime::new();
    skills.open_menu_with_query(trogonai_harness_skills::menu::MenuOrigin::Dollar, None, "");
    assert!(skills.menu().is_active(), "open must leave the menu open");
    let skills_menu = skills_menu_projection(&skills);
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        false,
        false,
        false,
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        skills_menu,
        UsageMenuProjection::default(),
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("skills-menu frame commits");

    let painted = output.written();
    assert!(
        !painted.windows(b"Skills 0".len()).any(|window| window == b"Skills 0"),
        "a mention with no candidates does not own the footer"
    );
}

/// This starts from a real `MemoryFileSystem` holding an actual `SKILL.md` under the resolved home -- a real discovery, not a hand-fed catalog -- and flows the result through `flush_native_frame` the same way opening the "$" menu does.
#[test]
fn interactive_startup_discovers_skills_and_a_dollar_menu_shows_a_non_zero_count() {
    let files = MemoryFileSystem::new().with_file(
        "/home/ada/.trogonai-agent/skills/demo/SKILL.md",
        "---\nname: demo\ndescription: Demo skill\n---\nUse this for tests.",
    );
    let environment = MapEnvironment::new().with("HOME", "/home/ada");
    let tracer = Tracer::disabled();

    let mut discovered = discover_interactive_skill_runtime(
        &environment,
        SkillHost::new(&files, Some(&files)),
        std::path::Path::new("/home/ada/workspace"),
        &tracer,
        &trogonai_harness_skills::SymlinkAuthorities::default(),
    );
    discovered.open_menu_with_query(trogonai_harness_skills::menu::MenuOrigin::Dollar, None, "");
    assert!(discovered.menu().is_active(), "open must leave the menu open");
    let painted_discovered = render_skills_menu_header(discovered);
    assert!(
        painted_discovered
            .windows(b"Skills 1".len())
            .any(|window| window == b"Skills 1"),
        "a workspace whose home has one real skill on disk should show \"Skills 1\" once interactive startup has run discovery, not \"Skills 0\""
    );

    let mut reverted = trogonai_harness_skills::runtime::SkillRuntime::new();
    reverted.open_menu_with_query(trogonai_harness_skills::menu::MenuOrigin::Dollar, None, "");
    let painted_reverted = render_skills_menu_header(reverted);
    assert!(
        !painted_reverted
            .windows(b"Skills 0".len())
            .any(|window| window == b"Skills 0")
    );
}

/// Shared by the skills-menu tests above: opens a footer frame from the
/// given (already menu-opened) `SkillRuntime` and returns what got
/// painted.
fn render_skills_menu_header(skills: trogonai_harness_skills::runtime::SkillRuntime) -> Vec<u8> {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };
    let skills_menu = skills_menu_projection(&skills);
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        false,
        false,
        false,
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        skills_menu,
        UsageMenuProjection::default(),
        ModelMenuProjection::default(),
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("skills-menu frame commits");

    output.written()
}

/// `ModelCacheRuntime::open_menu` is what `App::handle_decoded_terminal_action`
/// calls for `InputAction::OpenModelCatalog` (Ctrl-P), so this starts from a
/// real `ModelCacheRuntime` and flows it through `flush_native_frame` the same
/// way that handler does, rather than hand-building a `RenderContext` with
/// `model_menu.active` already set.
/// Counterfactual: if `NativeFrameRenderer`'s `model_menu` field, or the
/// `RenderContext` construction that threads it through, were reverted to
/// `ModelMenuProjection::default()`, this test goes red (no "Models 0" header
/// painted) while `menu.active` alone would still read true -- exactly the gap
/// a state-only assertion on `runtime.model_menu_active()` cannot see.
#[test]
fn opening_the_model_menu_with_ctrl_p_flushes_a_frame_showing_its_header() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 120, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(120, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(FixedClock::new());
    let mut model_cache = trogonai_harness_agent::model_cache_runtime::ModelCacheRuntime::new(MODELS_PATH, clock);
    model_cache.open_menu();
    assert!(model_cache.menu.active, "open must leave the menu open");
    let model_menu_items = render_model_menu_items(&model_cache.menu.items);
    let model_menu = model_menu_projection(ModelMenuSource {
        active: model_cache.menu.active,
        load_state: render_model_menu_load_state(model_cache.menu.load_state),
        catalog_state: render_model_menu_catalog_state(model_cache.menu.catalog_state),
        items: &model_menu_items,
        provider_index: model_cache.menu.provider_index(),
        selected_index: model_cache.menu.selected_index,
        window_start: model_cache.menu.window_start,
        query: model_cache.menu.query(),
        options: None,
    });
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        false,
        false,
        false,
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        UsageMenuProjection::default(),
        model_menu,
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("model-menu frame commits");

    let painted = output.written();
    assert!(
        painted.windows(b"Models 0".len()).any(|window| window == b"Models 0"),
        "a user who presses Ctrl-P should see the \"Models\" header in the footer, not an empty (default, inactive) model menu"
    );
}

#[test]
fn the_open_model_menus_hint_row_at_fifty_columns_uses_the_five_variant_palette() {
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let layout = Layout::from_size(40, 50, trogonai_harness_core::app::FOOTER_ROWS).expect("valid terminal layout");
    let mut transcript = TranscriptRuntime {
        layout,
        viewport: trogonai_harness_render::viewport_runtime::ViewportRuntimeState::new(layout),
        terminal_reset_pending: true,
        ..TranscriptRuntime::default()
    };
    let mut frame = NativeFrameState {
        shadow: Some(Grid::new(50, 40).expect("valid terminal grid")),
        ..NativeFrameState::default()
    };

    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(FixedClock::new());
    let mut model_cache = trogonai_harness_agent::model_cache_runtime::ModelCacheRuntime::new(MODELS_PATH, clock);
    model_cache.open_menu();
    let model_menu_items = render_model_menu_items(&model_cache.menu.items);
    let model_menu = model_menu_projection(ModelMenuSource {
        active: model_cache.menu.active,
        load_state: render_model_menu_load_state(model_cache.menu.load_state),
        catalog_state: render_model_menu_catalog_state(model_cache.menu.catalog_state),
        items: &model_menu_items,
        provider_index: model_cache.menu.provider_index(),
        selected_index: model_cache.menu.selected_index,
        window_start: model_cache.menu.window_start,
        query: model_cache.menu.query(),
        options: None,
    });
    transcript.render_requests.request(Reason::Footer);

    flush_native_frame(
        &output,
        &mut transcript,
        &mut frame,
        &frame_session_state(),
        1,
        StreamState::default(),
        false,
        1,
        None,
        None,
        false,
        false,
        false,
        SessionMenuProjection::default(),
        SettingsMenuProjection::default(),
        StatuslineMenuProjection::default(),
        WorkspaceMenuProjection::default(),
        HelpMenuProjection::default(),
        SkillsMenuProjection::default(),
        UsageMenuProjection::default(),
        model_menu,
        McpMenuRows::default(),
        trogonai_harness_auth::PickerView::default(),
        InfoPanelRows::default(),
    )
    .expect("model-menu frame commits");

    let painted = String::from_utf8_lossy(&output.written()).into_owned();
    assert!(
        painted.contains("↑↓ navigate  tab provider  enter use  esc close"),
        "a 50-column footer should show the five-variant palette's second hint row, not \
             skip to a narrower one the way the deleted three-variant palette would have -- \
             got {painted:?}"
    );
}

/// Tier B headless soak: worker queue, live theme update, MCP reload/approval,
/// resume projection, and shutdown wiring without a real terminal session.
#[test]
fn a_custom_theme_flip_retints_its_own_escapes_and_leaves_command_output() {
    let mut dark = trogonai_harness_text::theme::Theme::trogonai_dark();
    dark.name = "ocean-dark".into();
    dark.inline_code_open = "\x1b[38;2;200;100;50m".into();
    let mut light = trogonai_harness_text::theme::Theme::trogonai_light();
    light.name = "ocean-light".into();
    light.inline_code_open = "\x1b[38;2;10;20;30m".into();
    let mut render_theme = RenderTheme::default();
    render_theme.apply_theme(dark, None);
    let mut transcript = TranscriptRuntime::default();
    transcript.append_raw_transcript_entry_classified(
        b"\x1b[38;2;200;100;50mstatus\x1b[39m\n",
        trogonai_harness_render::transcript_blocks::RawEntryClass::ToolStatus,
    );
    transcript.append_raw_transcript_entry_classified(
        b"\x1b[38;2;200;100;50moutput\x1b[39m\n",
        trogonai_harness_render::transcript_blocks::RawEntryClass::CommandOutput,
    );

    retheme_transcript(&mut transcript, &mut render_theme, light, None).expect("retheme");

    let bytes: Vec<&[u8]> = transcript
        .entries()
        .iter()
        .map(|entry| match entry {
            trogonai_harness_render::transcript_blocks::TranscriptEntry::RawBytes { bytes, .. } => bytes.as_slice(),
            other => panic!("unexpected entry {other:?}"),
        })
        .collect();
    assert_eq!(
        bytes,
        [
            b"\x1b[38;2;10;20;30mstatus\x1b[39m\n".as_slice(),
            b"\x1b[38;2;200;100;50moutput\x1b[39m\n".as_slice(),
        ]
    );
    assert_eq!(render_theme.theme.name, "ocean-light");
    assert_eq!(trogonai_harness_text::theme::current().name, "ocean-light");
}

#[derive(Default)]
struct CatalogProbe {
    fetches: std::sync::atomic::AtomicUsize,
}

impl CatalogProbe {
    fn fetches(&self) -> usize {
        self.fetches.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl trogonai_harness_agent::model_cache_runtime::ModelCatalogSource for CatalogProbe {
    fn fetch(
        &self,
        _request: &CatalogRequest<'_>,
        _cancel: &CancelToken,
    ) -> Result<Vec<CatalogEntry>, trogonai_harness_gateway::CatalogFailureError> {
        self.fetches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Vec::new())
    }

    fn refresh_interval(&self) -> Option<Duration> {
        Some(Duration::from_secs(300))
    }
}

impl NativeAppRuntimeComposition<'_> {
    fn settle_model_catalog(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let mut cache = self.model_cache.lock().unwrap();
            cache.poll_load_transition();
            if !cache.in_flight() {
                return;
            }
            drop(cache);
            assert!(std::time::Instant::now() < deadline, "catalog load settles");
            std::thread::yield_now();
        }
    }
}

#[test]
fn a_settled_catalog_does_not_wait_for_a_consumed_notification() {
    with_native_writable_tool_result_runtime(|runtime| {
        runtime
            .model_cache
            .lock()
            .unwrap()
            .adopt_owned_catalog(trogonai_harness_auth::CatalogAccess::HostManaged, Vec::new());
        runtime.poll_model_catalog();
        assert!(
            !runtime.model_cache.lock().unwrap().poll_load_transition(),
            "the native collector already consumed the completion notification"
        );
        runtime.settle_model_catalog();
    });
}

struct NativeWorkerFixtureGuard<'runtime, 'host> {
    runtime: &'runtime NativeAppRuntimeComposition<'host>,
    release: &'runtime dyn Fn(),
    joined: Option<&'runtime AtomicBool>,
}

impl Drop for NativeWorkerFixtureGuard<'_, '_> {
    fn drop(&mut self) {
        self.runtime.worker_shutdown.store(true, Ordering::SeqCst);
        self.runtime.cancel_active_turn();
        (self.release)();
        self.runtime.worker_cv.notify_all();
        let handle = self
            .runtime
            .worker_join
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let joined = handle.join().is_ok();
            if let Some(acknowledged) = self.joined {
                acknowledged.store(joined, Ordering::SeqCst);
            }
        }
        self.runtime.worker_started.store(false, Ordering::SeqCst);
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_runtime_composition_owns_a_worker_and_forwards_queued_prompts() {
    let clock = Arc::new(FixedClock::new());
    let catalog_probe = Arc::new(CatalogProbe::default());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
    let turn_runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed_turn_runs = Arc::clone(&turn_runs);
    let (hello_started_tx, hello_started_rx) = mpsc::channel();
    let (resume_hello_tx, resume_hello_rx) = mpsc::channel();
    let resume_hello_rx = Mutex::new(resume_hello_rx);
    // Held open the same way as "hello" below, but used later to keep the
    // worker busy while the image-only prompt is admitted, so that
    // checking `queued_prompt_drafts()` afterward is not racing an idle
    // worker thread that could otherwise dequeue and finish the turn
    // before the synchronous read runs.
    let (hold_started_tx, hold_started_rx) = mpsc::channel();
    let (resume_hold_tx, resume_hold_rx) = mpsc::channel();
    let resume_hold_rx = Mutex::new(resume_hold_rx);
    let session = SessionRuntime::new(8);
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
    let interactive_files = MemoryFileSystem::new()
        .with_file("/workspace/file", "before")
        .with_bytes("/workspace/shot.png", ONE_PIXEL_PNG.to_vec());
    let clipboard = RecordingClipboard::default();
    let url_opener = Arc::new(RecordingUrlOpener::new(trogonai_harness_host::LaunchOutcome::Opened));
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let model_catalog = RecordingCatalog::default();
    let settings_store = futures_util::lock::Mutex::new(
        block_on(Store::open(
            home_handle.clone(),
            PathBuf::from("/home/test/.trogonai-agent"),
            OpenMode::Writable,
            StoreHost::new(
                clock.clone(),
                timer.clone(),
                Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed()),
            ),
        ))
        .expect("the in-memory home opens writable"),
    );
    let mcp_commands = McpCommands::new(Arc::new(interactive_files.clone()));
    let mut tool_registry = builtin_registry("/managed/skills");
    // The file tools are components, as the native composition serves them.
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut tool_registry,
            &["write_file"],
            std::path::Path::new("/workspace"),
            Arc::new(interactive_files.clone()),
            Arc::new(interactive_files.clone()),
        ),
        "the file tools are components; run mise run harness:components"
    );
    native_web::register_native_web_tools(
        &mut tool_registry,
        Arc::new(UnavailableSearchProvider::default()),
        Arc::new(Tracer::disabled()),
        Arc::new(FixedClock::new()),
        Arc::new(FixedTimer::default()),
    );
    trogonai_harness_cli::ask::subagent_registry::register_native_subagent_tool(
        &mut tool_registry,
        trogonai_harness_cli::ask::subagent_provider::AskSubagentProvider::<
            trogonai_harness_host::memory::OfflineTransport,
        >::new(),
        false,
    );
    {
        let names: Vec<_> = tool_registry
            .tools()
            .map(|tool| tool.spec().name.as_str().to_owned())
            .collect();
        assert!(
            names.iter().any(|name| name == "web_search") && names.iter().any(|name| name == "web_fetch"),
            "native composition registers the production web tools: {names:?}"
        );
        assert!(
            names.iter().any(|name| name == "subagent"),
            "native composition registers the production subagent tool: {names:?}"
        );
    }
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
        session: Arc::new(Mutex::new(session)),
        session_persistence: Arc::new({
            let mut persistence = SessionPersistence::default();
            persistence.install_store(session_store.clone());
            std::sync::Mutex::new(persistence)
        }),
        session_store,
        session_catalog_warmup: Mutex::new(None),
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
        transcript: Arc::new(std::sync::Mutex::new(TranscriptRuntime::default())),
        clipboard: &clipboard,
        url_opener: Arc::clone(&url_opener) as Arc<dyn UrlOpener>,
        #[allow(clippy::arc_with_non_send_sync)]
        mcp: Arc::new(Mutex::new(Some(McpRuntime::new(ElicitationCapabilities::default())))),
        mcp_commands: &mcp_commands,
        skills_commands: Some(&skills_commands),
        credits: Some(&credits),
        model_catalog: Some(&model_catalog),
        model_catalog_warmup: Some(
            Arc::clone(&catalog_probe) as Arc<dyn trogonai_harness_agent::model_cache_runtime::ModelCatalogSource>
        ),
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
        usage_dashboard: Some(offline_usage_dashboard(&clock, &timer)),
        skills: std::sync::Mutex::new(trogonai_harness_skills::runtime::SkillRuntime::new()),
        settings_store: Some(&settings_store),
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
        // Honours the capabilities it is handed rather than discarding
        // them, so a test can see what the caller asked for.
        load_mcp_runtime: Arc::new(|capabilities| Ok(Some(McpRuntime::new(capabilities)))),
        mcp_on_use: Mutex::default(),
        mcp_reload_pending: std::sync::Mutex::new(None),
        mcp_authentication_pending: std::sync::Mutex::new(None),
        mcp_startup_notice: std::sync::Mutex::new(McpStartupNotice::Settled),
        mcp_availability: Arc::default(),
        environment: Arc::new(trogonai_harness_host::MapEnvironment::new()),
        host: trogonai_harness_host::memory::memory_host(interactive_files.clone()),
        files: Arc::new(interactive_files.clone()),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: std::sync::Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(move |prompt, live, _startup| {
            observed_turn_runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if prompt.prompt == "hello" {
                let _ = hello_started_tx.send(());
                let _ = resume_hello_rx.lock().unwrap().recv();
            }
            if prompt.prompt == "hold for queue check" {
                let _ = hold_started_tx.send(());
                let _ = resume_hold_rx.lock().unwrap().recv();
            }
            live.session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .append_assistant_history_turn("shared", "turn");
            Ok(())
        }),
        resizes: std::sync::Mutex::new(None),
        lifecycle_view: std::sync::Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        launch: std::sync::Mutex::new(AppliedInteractiveLaunch::default()),
        handoff: std::sync::Mutex::new(None),
        upgrade: native_upgrade::Runtime::default(),
        lifecycle_events: Arc::new(std::sync::Mutex::new(Vec::new())),
        processed_prompts: Arc::new(std::sync::Mutex::new(Vec::new())),
        historical_session_labels: RefCell::new(
            trogonai_harness_core::app_session_runtime::HistoricalSessionLabels::new("/workspace"),
        ),
        frame: std::sync::Mutex::new(NativeFrameState::default()),
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(Some(Arc::new(
            trogonai_harness_cli::ask::test_fixtures::test_present_key_startup(DEFAULT_MODEL, MaxAgentSteps::default()),
        )))),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };
    assert!(AppRuntimeComposition::native_clear_probe_eligible(&runtime, b'x'));
    AppRuntimeComposition::submit_direct_terminal(&runtime, "printf 'queued direct'")
        .expect("human authority is queued before the worker starts");
    let direct_turn = runtime.worker.lock().unwrap().queued_prompt_drafts()[0].turn_id;
    let mut direct_effects = NativeSubmissionEffects { runtime: &runtime };
    assert!(
        trogonai_harness_core::app_pending_submission_runtime::PendingSubmissionEffects::delete_queued_prompt(
            &mut direct_effects,
            direct_turn,
            &[],
        )
    );
    assert!(!runtime.direct_commands.lock().unwrap().contains_key(&direct_turn));
    AppRuntimeComposition::submit_direct_terminal(&runtime, "printf 'cleared direct'")
        .expect("another human authority is queued");
    trogonai_harness_core::app_pending_submission_runtime::PendingSubmissionEffects::clear_queued_prompts(
        &mut direct_effects,
        &[],
    );
    assert!(runtime.direct_commands.lock().unwrap().is_empty());
    assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
    runtime
        .transcript
        .lock()
        .unwrap()
        .set_transcript_presentation_depth(trogonai_harness_output::Depth::Full);
    assert!(!AppRuntimeComposition::native_clear_probe_eligible(&runtime, b'x'));
    runtime
        .transcript
        .lock()
        .unwrap()
        .set_transcript_presentation_depth(trogonai_harness_output::Depth::Inline);
    runtime
        .apply_launch(&AppliedInteractiveLaunch {
            requested_resume: Some(LaunchResumeTarget::Last),
            ..AppliedInteractiveLaunch::default()
        })
        .expect("launch applies");
    runtime.start_mcp_discovery();
    runtime.rebind_after_init();
    runtime.start_resumed_session_warmup();
    runtime.start_auto_upgrade(
        Arc::new(AutoUpgrade::new()),
        CurrentBuild::new(Channel::Stable, "0.0.1", "0123456789ab"),
    );
    futures_executor::block_on(runtime.start_file_index()).expect("file index");
    assert_eq!(
        catalog_probe.fetches(),
        0,
        "resuming a session must not contact the catalog endpoint"
    );
    runtime.start_model_cache_warmup();
    runtime.settle_model_catalog();
    assert_eq!(catalog_probe.fetches(), 1);
    clock.advance(Duration::from_secs(300));
    runtime.open_model_menu().expect("model menu opens");
    runtime.settle_model_catalog();
    assert_eq!(
        catalog_probe.fetches(),
        2,
        "opening the picker revalidates a stale catalog"
    );
    clock.advance(Duration::from_secs(300));
    let release_worker = || {
        let _ = resume_hello_tx.send(());
        let _ = resume_hold_tx.send(());
    };
    let worker_cleanup = NativeWorkerFixtureGuard {
        runtime: &runtime,
        release: &release_worker,
        joined: None,
    };
    runtime.start_worker_loop().expect("worker starts");
    runtime
        .configure_frame_geometry(24, 80)
        .expect("the capturing window has a layout");
    let command_entries = runtime.transcript.lock().unwrap().entries().len();
    for command in ["/help", "/version", "/mcp list", "/usage"] {
        futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, command))
            .expect("the production command adapter routes the command");
    }
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        command_entries + 2,
        "help and version publish through the production transcript; \
             MCP list and usage open footer menus instead of publishing a notice"
    );
    assert!(
        runtime.mcp_menu.lock().unwrap().active,
        "/mcp list opens the MCP menu rather than publishing a transcript notice"
    );
    {
        let usage = runtime.usage_menu.lock().unwrap();
        assert!(
            usage.active,
            "/usage opens the usage dashboard menu rather than publishing a transcript notice"
        );
        assert!(
            usage.snapshot.is_some(),
            "/usage shows the dashboard's snapshot at once"
        );
    }
    let prior_light = runtime
        .render_theme
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_light();
    AppRuntimeComposition::apply_theme_update(
        &runtime,
        !prior_light,
        Some(trogonai_harness_tui::Rgb::new(250, 250, 250)),
    )
    .expect("live theme updates retint and reinitialize");
    assert_ne!(
        runtime
            .render_theme
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_light(),
        prior_light
    );
    assert!(
        runtime
            .admit_submitted_text_prompt("hello", &[])
            .expect("pending prompt installs")
    );
    assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
    assert!(runtime.submission.lock().unwrap().pending.is_some());
    runtime.note_submitted_prompt_frame_committed();
    runtime.collect_pending_submission_facts();
    runtime.collect_pending_submission_facts();
    // Generous because this waits on a real worker thread: a whole-
    // workspace run competing for cores can take far longer than the
    // handoff itself does, and a timeout here would say nothing about
    // whether the prompt reached the worker.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while hello_started_rx.try_recv().is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "hello reaches the worker while the first turn is held open"
        );
        runtime
            .collect_loop_facts()
            .expect("the UI collector admits the pending prompt");
        native_worker::collect(&runtime, &NoopNotifications).expect("the prompt card is drawn");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        runtime
            .admit_submitted_text_prompt("second", &[])
            .expect("busy worker admits immediately")
    );
    futures_executor::block_on(runtime.process_next_cooperative_prompt()).expect("prompt wake is recorded");
    resume_hello_tx.send(()).expect("the first turn is allowed to finish");
    assert!(
        wait_for_processed_prompts(&runtime, 2, Duration::from_secs(15)),
        "the worker thread drains both queued prompts ({})",
        worker_drain_debug(&runtime)
    );
    assert_eq!(
        runtime.processed_prompts.lock().unwrap().as_slice(),
        ["hello", "second"]
    );
    runtime.settle_model_catalog();
    assert_eq!(
        catalog_probe.fetches(),
        3,
        "a submitted prompt revalidates a stale catalog exactly once"
    );
    assert_eq!(
        turn_runs.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the queue boundary must enter the assembled turn runner"
    );
    assert!(
        runtime.has_prior_session_turns(),
        "the queued turn composer must mutate the application's live session"
    );
    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/copy"))
        .expect("copy routes through the production clipboard");
    assert_eq!(clipboard.0.lock().unwrap().as_slice(), ["turn"]);
    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/feedback"))
        .expect("feedback routes through the production URL opener");
    assert_eq!(url_opener.asked(), [trogonai_harness_commands::feedback::URL]);
    let before_ready = runtime.transcript.lock().unwrap().entries().len();
    for command in [
        "/alias",
        "/stats",
        "/status",
        "/credits",
        "/models",
        "/compact",
        "/workspace",
        "/appearance",
        "/sandbox",
        "/undo",
        "/trace",
        "/resume",
        "/login",
        "/logout",
        "/setup",
    ] {
        futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, command))
            .unwrap_or_else(|error| panic!("{command} routes to a handler: {error}"));
        if command == "/workspace" {
            assert!(
                runtime.workspace_menu.lock().unwrap().is_open(),
                "the bare /workspace command above must have opened the menu \
                     rather than publishing a notice"
            );
        }
        if command == "/status" {
            let panel = runtime.info_panel.lock().unwrap();
            assert!(
                panel.is_open(),
                "/status must open the footer panel rather than publishing a notice"
            );
            let shown = panel.lines(80).join("\n");
            assert!(
                shown.contains("Session"),
                "the status panel leads with the session: {shown}"
            );
            drop(panel);
            AppRuntimeComposition::close_info_panel(&runtime);
            assert!(!AppRuntimeComposition::info_panel_active(&runtime));
        }
        if command == "/undo" {
            let transcript = runtime.transcript.lock().unwrap();
            let entries = format!("{:?}", transcript.entries().last());
            assert!(
                entries.contains("Nothing to undo"),
                "an empty change tracker answers /undo with nothing to undo: {entries}"
            );
        }
    }
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        before_ready + 13,
        "each newly wired command publishes exactly one notice, except \
             bare /workspace and /status, which open a menu or panel instead"
    );
    assert_eq!(credits.lookups(), 1, "/credits reaches the production credits source");
    assert_eq!(
        futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/rename")).err(),
        None,
        "an empty /rename is answered with usage rather than an error"
    );
    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/model vendor/capable"))
        .expect("model routes through the session command host");
    assert_eq!(
        runtime.session_commands.lock().unwrap().model.as_str(),
        "vendor/capable",
        "/model changes the model a turn queued afterwards runs on"
    );
    assert!(
        model_catalog.fetches() > 0,
        "/model resolves the name against the production catalog source"
    );
    assert_eq!(
        runtime.live_prompt_route().expect("a live route").0.model.as_str(),
        "vendor/capable",
        "the queueing path reads the switched model rather than the startup default"
    );

    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/fast"))
        .expect("fast routes through the session command host");
    assert!(
        runtime.session_commands.lock().unwrap().fast_mode,
        "/fast turns on for a catalog model that offers it"
    );

    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/permissions yolo"))
        .expect("permissions routes through the session command host");
    assert_eq!(
        runtime.session_commands.lock().unwrap().permission_mode,
        PermissionMode::Yolo,
        "/permissions changes the mode the next turn is queued under"
    );
    assert_eq!(
        runtime.live_prompt_route().expect("a live route").1.mode,
        PermissionMode::Yolo,
        "the queueing path reads the changed permission mode"
    );

    let before_panel = runtime.transcript.lock().unwrap().entries().len();
    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/permissions"))
        .expect("a bare /permissions opens the panel");
    assert!(
        AppRuntimeComposition::info_panel_active(&runtime),
        "a bare /permissions opens the footer panel"
    );
    let shown = runtime.info_panel.lock().unwrap().lines(80).join("\n");
    assert!(
        shown.contains("Permissions") && shown.contains("Mode") && shown.contains("yolo"),
        "the panel names the mode in force: {shown}"
    );
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        before_panel,
        "the panel replaces the transcript row"
    );
    AppRuntimeComposition::close_info_panel(&runtime);

    futures_executor::block_on(AppRuntimeComposition::handle_command(
        &runtime,
        "/allowlist add command git status",
    ))
    .expect("allowlist routes through the session command host");
    assert!(
        !runtime.permission_rules.lock().unwrap().rules().is_empty(),
        "/allowlist writes through the settings store and reloads the live rule set"
    );

    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/settings"))
        .expect("settings routes through the session command host");

    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/statusline context"))
        .expect("statusline routes through the settings command host");
    assert!(
        runtime.settings_catalog.lock().unwrap().statusline_context,
        "/statusline toggles the item in the live settings catalog"
    );

    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/sound max"))
        .expect("sound routes through the settings command host");
    assert_eq!(
        runtime.settings_catalog.lock().unwrap().sound_level,
        SoundLevel::Max,
        "/sound records the level it was asked for"
    );
    assert_eq!(
        block_on(runtime.reread_settings())
            .expect("the settings file reads back")
            .settings
            .notification_max,
        Some(true),
        "/sound writes through the production settings store"
    );
    assert_eq!(
        *runtime.pending_notification_preferences.lock().unwrap(),
        Some(Preferences {
            turn_end: true,
            attention_required: true,
            max: true,
        }),
        "a saved /sound reaches the App's sounds on the next loop pass"
    );
    if let Some(startup) = runtime.startup() {
        assert!(
            startup.notification_turn_end && startup.notification_attention_required && startup.notification_max,
            "a saved /sound reaches the next turn's bells"
        );
    }

    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/images"))
        .expect("images routes through the image composer");
    assert!(
        runtime.frame.lock().unwrap().pending_images.is_empty(),
        "nothing is pending before an image is attached"
    );

    // An image is captured into the session that will carry it, so the
    // session has to be the one an interactive run would have started.
    block_on(runtime.start_fresh_writable()).expect("a writable session starts");
    {
        // The session records the provider and model it starts on, so
        // resuming it under other settings returns to them.
        let startup = runtime.startup().expect("the fixture has startup state");
        let writable = runtime.writable.lock().unwrap();
        let preferences = &writable.as_ref().expect("a writable session").state().preferences;
        assert_eq!(preferences.provider.as_deref(), Some(&startup.active_provider));
        assert_eq!(preferences.model.as_str(), startup.selected_model);
    }
    futures_executor::block_on(AppRuntimeComposition::handle_command(
        &runtime,
        "/image /workspace/shot.png",
    ))
    .expect("image routes through the image composer");
    {
        let frame = runtime.frame.lock().unwrap();
        assert_eq!(
            frame.pending_images.len(),
            1,
            "/image leaves the attachment waiting for the next turn"
        );
        let attached = &frame.pending_images[0];
        assert_eq!(attached.id, 1, "the first image takes the first id");
        assert_eq!(attached.media_type, "image/png");
        assert!(
            attached.snapshot_path.is_some(),
            "/image captures the bytes into the session rather than \
                 keeping only the path the person typed"
        );
        assert!(
            frame.composer.contains("[Image #1]"),
            "the draft carries the placeholder that names the attachment"
        );
    }

    // A pasted picture has no file behind it, so it is captured from the
    // bytes the clipboard handed over rather than from a path.
    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/paste"))
        .expect("paste routes through the image composer");
    {
        let frame = runtime.frame.lock().unwrap();
        assert_eq!(
            frame.pending_images.len(),
            2,
            "/paste attaches beside what /image already attached"
        );
        let pasted = &frame.pending_images[1];
        assert_eq!(pasted.id, 2, "the pasted image takes the next id");
        assert!(
            pasted.snapshot_path.is_some(),
            "a clipboard image is captured from its bytes"
        );
        assert!(frame.composer.contains("[Image #2]"));
    }
    runtime.frame.lock().unwrap().pending_images.truncate(1);

    // The application collects what the command attached, because the
    // draft that gets submitted is the application's, not the frame's.
    let handed_over = <NativeAppRuntimeComposition<'_> as AppRuntimeComposition>::take_command_attachment(&runtime);
    assert_eq!(
        handed_over.images.len(),
        1,
        "the attachment is handed to the application that owns the draft"
    );
    assert!(handed_over.composer_text.contains("[Image #1]"));
    assert!(
        runtime.frame.lock().unwrap().pending_images.is_empty(),
        "the runtime does not keep a second copy once it has handed one over"
    );

    let snapshot_path = handed_over.images[0]
        .snapshot_path
        .clone()
        .expect("the attachment recorded a snapshot");

    // An idle worker can dequeue and finish a turn near-instantly (this
    // one only appends assistant history), so admitting straight into an
    // idle worker races the synchronous `queued_prompt_drafts()` read
    // below against the worker thread. Hold it busy on another turn
    // first so the image prompt is admitted behind a turn that cannot be
    // dequeued yet, the same way "second" above is proven queued behind
    // "hello".
    assert!(
        runtime
            .admit_submitted_text_prompt("hold for queue check", &[])
            .expect("holding prompt installs")
    );
    runtime.note_submitted_prompt_frame_committed();
    runtime.collect_pending_submission_facts();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while hold_started_rx.try_recv().is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "the holding turn reaches the worker before the image prompt is admitted"
        );
        runtime
            .collect_loop_facts()
            .expect("the UI collector admits the holding prompt");
        native_worker::collect(&runtime, &NoopNotifications).expect("the prompt card is drawn");
        std::thread::sleep(Duration::from_millis(1));
    }

    // An image-only prompt is the placeholder and nothing else, and it
    // reaches the worker queue carrying the image the catalog authorizes.
    assert!(
        runtime
            .admit_submitted_text_prompt(&handed_over.composer_text, &handed_over.images)
            .expect("an image-only prompt is admitted")
    );
    runtime.note_submitted_prompt_frame_committed();
    runtime.collect_pending_submission_facts();
    assert_eq!(
        runtime
            .worker
            .lock()
            .unwrap()
            .queued_prompt_drafts()
            .last()
            .expect("the image prompt reached the queue")
            .images
            .len(),
        1,
        "the queued prompt carries the image rather than rejecting it"
    );

    // Release the holding turn so nothing is left blocked on the worker
    // thread when shutdown runs later in this test, and drain both turns
    // before the session transition below clears whatever is still queued.
    resume_hold_tx.send(()).expect("the holding turn is allowed to finish");
    assert!(
        wait_for_processed_prompts(&runtime, 4, Duration::from_secs(15)),
        "the worker thread drains the holding turn and the image prompt ({})",
        worker_drain_debug(&runtime)
    );

    runtime
        .frame
        .lock()
        .unwrap()
        .pending_images
        .push(handed_over.images[0].clone());

    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/images clear"))
        .expect("images clear routes through the image composer");
    assert!(
        runtime.frame.lock().unwrap().pending_images.is_empty(),
        "/images clear lets go of what was waiting"
    );

    // A snapshot nothing points at any more is litter, and the native
    // runtime is the only thing under the composition with a filesystem to
    // remove it with.
    let before =
        block_on(NativeImageAdmission::new(&runtime).snapshots()).expect("the session holds an images directory");
    let files_before = block_on(before.handle().children())
        .expect("the images directory lists")
        .len();
    assert!(
        files_before > 0,
        "the captures left files for the drain to have something to delete"
    );

    trogonai_harness_images::SnapshotDiscarder::discard(runtime.snapshot_discarder.as_ref(), &snapshot_path);
    block_on(runtime.drain_discarded_snapshots());
    let images =
        block_on(NativeImageAdmission::new(&runtime).snapshots()).expect("the session holds an images directory");
    let left = block_on(images.handle().children()).expect("the images directory lists");
    assert_eq!(
        left.len(),
        files_before - 1,
        "the drain deletes exactly the one snapshot it was given"
    );
    assert!(
        !left.iter().any(|entry| snapshot_path.ends_with(entry.as_str())),
        "the drain deletes the snapshot file the cancelled draft left behind"
    );

    let skills_entries = runtime.transcript.lock().unwrap().entries().len();
    futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, "/skills show review"))
        .expect("skills routes through the production provider");
    assert_eq!(
        skills_commands.asked(),
        ["Show(\"review\")"],
        "the adapter parses the line and hands the command to the provider"
    );
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        skills_entries + 1,
        "the provider answer publishes through the production transcript"
    );
    let transcript_entries = runtime.transcript.lock().unwrap().entries().len();
    (runtime.live_turn_state().write_output)("turn output")
        .expect("the turn output reaches the interactive transcript");
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        transcript_entries + 1,
        "the production turn composer must use the application's transcript seam"
    );
    assert!(
        runtime.session_persistence.lock().unwrap().store().is_some(),
        "interactive composition installs a writable session store"
    );
    runtime
        .write_transcript(b"live transcript", true)
        .expect("transcript callback");
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        transcript_entries + 2,
        "the production transcript runtime receives callbacks"
    );
    clock.advance(Duration::from_secs(1));
    for command in ["/new", "/reset", "/clear"] {
        futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, command))
            .expect("the production command adapter performs the session transition");
    }
    assert!(!runtime.has_prior_session_turns());
    assert!(
        runtime.acquire_mcp_runtime().is_some(),
        "the installed MCP runtime is published"
    );
    let before_reload = runtime.acquire_mcp_runtime().unwrap().generation;
    runtime.mcp.lock().unwrap().as_mut().unwrap().servers.push(
        trogonai_harness_mcp::server_runtime::server::McpServer::configured(
            trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                name: "removed-by-reload".to_owned(),
                enabled: false,
                ..Default::default()
            },
        ),
    );
    let leased = runtime.mcp.lock().unwrap().take().unwrap();
    let leased_retiring = leased.retiring();
    let removed_authority = leased.servers[0].authority.clone();
    runtime.mcp_seams.publish_lease(&runtime.mcp, &leased, &runtime.cancel);
    assert!(runtime.mcp_seams.leased_catalog(&runtime.mcp).is_some());
    block_on(runtime.begin_mcp_reload()).expect("reload begins");
    assert!(
        !leased_retiring.load(std::sync::atomic::Ordering::Acquire),
        "unchanged runtime authority survives a roster update"
    );
    assert!(
        removed_authority.is_retiring(),
        "the removed server is fenced before its borrower returns"
    );
    assert!(runtime.mcp_seams.leased_catalog(&runtime.mcp).is_some());
    assert_eq!(
        runtime.take_mcp_reload_completion().unwrap(),
        None,
        "the roster waits for the whole-runtime query lease"
    );
    runtime.mcp_seams.return_lease(&runtime.mcp, leased);
    assert_eq!(
        runtime.take_mcp_reload_completion().unwrap(),
        Some(trogonai_harness_core::app::McpReloadCompletion::Published(Some(
            before_reload
        )))
    );
    assert_eq!(
        runtime.acquire_mcp_runtime().unwrap().generation,
        before_reload,
        "applying the queued roster retains the runtime identity"
    );
    assert_eq!(
        runtime
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(McpRuntime::elicitation),
        Some(ElicitationCapabilities { form: true, url: true }),
        "an interactive reload has to offer both elicitation modes, or no \
             server can ever put a question on the footer panel"
    );
    assert!(
        futures_executor::block_on(runtime.call_mcp_tool(
            "mcp__missing__tool",
            "{}",
            1024,
            trogonai_harness_core::app::McpAccess::Unrestricted,
        ))
        .expect("the live MCP call path runs")
        .is_none()
    );
    let permission_call = ToolCall::local(
        ToolCallId::new("permission-call").expect("tool call id"),
        ToolName::new("missing_tool").expect("tool name"),
        "{}".to_owned(),
    );
    let permission_model = ModelId::new(DEFAULT_MODEL).expect("the default model is valid");
    let pending_assistant = Message::assistant(None, vec![permission_call.clone()]);
    let advertised_dynamic_tool_names = Vec::new();
    assert!(matches!(
        AppRuntimeComposition::request_tool_permission_sync(
            &runtime,
            trogonai_harness_core::app::ToolPermissionRequest {
                call: &permission_call,
                review_turn: trogonai_harness_permissions::classification::ReviewTurnContext {
                    model: &permission_model,
                    pending_assistant: &pending_assistant,
                    target_call_id: &permission_call.id,
                    origin: ReviewOrigin::Root,
                    review_attempt_available: true,
                    trusted_root_context: "run the tool",
                    current_turn_untrusted_messages: &[],
                    current_root_request: "run the tool",
                    calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
                },
                permission_mode: PermissionMode::Ask,
                local_grants: &[],
                live_authority: None,
                revalidation: None,
                advertised_dynamic_tool_names: &advertised_dynamic_tool_names,
            },
        )
        .expect("the synchronous permission runtime runs"),
        trogonai_harness_tooling::command_admission::PermissionOutcome::Admitted { .. }
    ));
    let mutation_call = ToolCall::local(
        ToolCallId::new("mutation-call").expect("tool call id"),
        ToolName::new("write_file").expect("tool name"),
        r#"{"path":"/workspace/file","content":"after"}"#.to_owned(),
    );
    let prepared = block_on(trogonai_harness_tooling::prepare_file_mutation_call(
        &runtime.tool_registry,
        &trogonai_harness_permissions::mutation::FileTargetPreparer::new(Arc::new(interactive_files.clone())),
        &WorkspaceRoot::new("/workspace").expect("workspace root"),
        &mutation_call,
    ))
    .expect("file mutation prepares once");
    let held = trogonai_harness_tooling::HeldChange::new();
    let pending_mutation = Message::assistant(None, vec![mutation_call.clone()]);
    assert!(matches!(
        AppRuntimeComposition::request_prepared_file_mutation_permission_sync(
            &runtime,
            trogonai_harness_core::app::PreparedFileMutationPermissionRequest {
                call: &mutation_call,
                prepared: &prepared,
                held: &held,
                review_turn: trogonai_harness_permissions::classification::ReviewTurnContext {
                    model: &permission_model,
                    pending_assistant: &pending_mutation,
                    target_call_id: &mutation_call.id,
                    origin: ReviewOrigin::Root,
                    review_attempt_available: true,
                    trusted_root_context: "write the file",
                    current_turn_untrusted_messages: &[],
                    current_root_request: "write the file",
                    calls: trogonai_harness_permissions::review_calls::ReviewCalls::unrecorded(),
                },
                permission_mode: PermissionMode::Yolo,
                local_grants: &[],
                live_authority: None,
                advertised_dynamic_tool_names: &advertised_dynamic_tool_names,
            },
        )
        .expect("prepared mutation permission runs"),
        trogonai_harness_tooling::command_admission::PermissionOutcome::Admitted {
            authority: ToolExecutionAuthority::FileMutation(_),
            ..
        }
    ));
    let projection_entries = runtime.transcript.lock().unwrap().entries().len();
    let mut projection = runtime.begin_resume_projection().expect("resume projection begins");
    projection
        .append_raw_classified(b"resumed projection\n", RawEntryClass::UnknownRaw)
        .expect("projection accepts transcript");
    projection.finalize().expect("projection finalizes");
    runtime
        .install_resume_projection(projection)
        .expect("resume projection publishes");
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        projection_entries + 1
    );
    runtime
        .writable
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
        .expect("active writable session")
        .mark_resume_view_stale();
    runtime
        .flush_requested_frame(false, false, false)
        .expect("the installed resume projection commits a frame");
    runtime.persist_resume_view_after_frame();
    assert!(
        !runtime
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .expect("active writable session")
            .resume_view_stale(),
        "post-frame persistence writes the durable resume view"
    );
    let grants = SessionGrants::default();
    let advertised = Vec::new();
    let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
        ToolCall::local(
            ToolCallId::new("q-call").expect("tool call id"),
            ToolName::new("missing_tool").expect("tool name"),
            "{}".to_owned(),
        ),
        ToolExecutionAuthority::Ordinary,
        &grants,
        &advertised,
        1024,
    );
    let result = futures_executor::block_on(runtime.execute_tool_call(request))
        .expect("the real dispatcher returns a model-facing result");
    assert_ne!(
        result.model_output, "Tools are unavailable in the current JavaScript host.",
        "tool execution must not inherit the unavailable-host default"
    );
    // `execute_tool_call` is the only production caller that can drive
    // `SessionDiagnostics::record_tool_call`, through the journal handed
    // to its `ToolMachine`. A `/trace` report built from this session's
    // `runtime.diagnostics` after a real call must show that call, not
    // just an empty ring nobody ever wrote into.
    {
        let diagnostics = runtime.diagnostics.lock();
        let tool_calls = diagnostics.tool_calls();
        assert_eq!(
            tool_calls.len(),
            1,
            "the real dispatch path journals the call it just ran"
        );
        assert_eq!(tool_calls[0].name().text(), "missing_tool");
        assert!(
            !tool_calls[0].succeeded(),
            "a call to a tool that does not exist is journalled as a failure, not dropped"
        );
        // Render the same report `/trace` writes, from `finish_trace`
        // (`build_trace_report`), rather than stopping at the recorder:
        // the item is that the report's sections read as unexercised even
        // when they were not, so the report text itself is the evidence.
        let report = trace_report::build_trace_report(
            runtime.clock.now(),
            &TraceSummary {
                version: "test",
                revision: "",
                platform: "test",
                build: "test",
                model: "rust-model",
                fast_mode: false,
                permission_mode: "ask",
                sandbox: "none",
                workspace: "test-workspace",
            },
            &diagnostics,
            TraceSections::default(),
        );
        assert!(
            report.contains("name=missing_tool"),
            "the rendered /trace report must show the call that was just run, not an \
                 empty tool-calls section: {report}"
        );
    }
    let events = runtime.lifecycle_events.lock().unwrap().clone();
    for required in [
        "apply_launch",
        "start_mcp_discovery",
        "rebind_after_init",
        "start_resumed_session_warmup",
        "start_auto_upgrade",
        "start_file_index",
        "start_model_cache_warmup",
        "start_worker_loop",
        "sync_worker_after_prompt_queue",
        "process_next_cooperative_prompt",
        "process_queued_prompt",
        "new_session",
        "reset_session",
        "clear_session",
        "request_tool_permission_sync",
        "request_prepared_file_mutation_permission_sync",
        "begin_resume_projection",
        "install_resume_projection",
        "persist_resume_view_after_frame",
        "call_mcp_tool",
    ] {
        assert!(events.contains(&required), "missing {required} in {events:?}");
    }
    assert!(runtime.worker.lock().unwrap().try_hold_turn_start(&runtime.tracer));
    AppRuntimeComposition::submit_direct_terminal(&runtime, "printf 'shutdown direct'")
        .expect("shutdown owns queued human authority");
    drop(worker_cleanup);
    let _ =
        <NativeAppRuntimeComposition as trogonai_harness_core::app::AppRuntimeComposition>::shutdown(&runtime, false);
    assert!(runtime.direct_commands.lock().unwrap().is_empty());
}

fn catalog_entry(id: &str) -> trogonai_harness_gateway::CatalogEntry {
    trogonai_harness_gateway::CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: ModelId::new(id).expect("a catalog model id"),
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: true,
        has_reasoning: true,
        reasoning_efforts: vec![ReasoningEffort::default()],
        supports_fast_mode: true,
        has_vision: false,
        has_file_input: false,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: 0,
        max_tokens: 0,
        web_search_price: None,
    }
}

fn plain_catalog_entry(id: &str) -> trogonai_harness_gateway::CatalogEntry {
    trogonai_harness_gateway::CatalogEntry {
        has_reasoning: false,
        reasoning_efforts: Vec::new(),
        supports_fast_mode: false,
        ..catalog_entry(id)
    }
}

fn named_effort(name: &str) -> ReasoningEffort {
    name.parse().expect("an effort name")
}

fn staged_model_menu(runtime: &NativeAppRuntimeComposition<'_>) {
    runtime.model_cache.lock().unwrap().adopt_owned_catalog(
        trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
        vec![trogonai_harness_gateway::CatalogEntry {
            reasoning_efforts: vec![named_effort("high"), named_effort("xhigh")],
            ..catalog_entry("vendor/capable")
        }],
    );
    runtime.open_model_menu().expect("the menu opens");
}

#[test]
fn the_model_menu_asks_effort_then_speed_and_applies_all_three_together() {
    with_native_writable_tool_result_runtime(|runtime| {
        let before = runtime.session_commands.lock().unwrap().clone();
        assert!(!before.fast_mode);
        staged_model_menu(runtime);

        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::Advanced)
        );
        assert_eq!(runtime.model_menu_stage(), ModelPickerStage::Effort);
        runtime.set_model_menu_query("xhigh").expect("the query is accepted");
        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::Advanced)
        );
        assert_eq!(runtime.model_menu_stage(), ModelPickerStage::Fast);
        let mid_way = runtime.session_commands.lock().unwrap().clone();
        assert_eq!(mid_way.model, before.model, "nothing applies mid-way");
        assert_eq!(mid_way.effort, before.effort);
        assert_eq!(mid_way.fast_mode, before.fast_mode);

        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::Applied),
            "Fast opens highlighted"
        );
        let after = runtime.session_commands.lock().unwrap().clone();
        assert_eq!(after.model.as_str(), "vendor/capable");
        assert_eq!(after.effort, named_effort("xhigh"));
        assert!(after.fast_mode);
    });
}

#[test]
fn public_effort_command_discards_abandoned_model_authority_and_changes_only_effort() {
    with_native_writable_tool_result_runtime(|runtime| {
        let before = runtime.session_commands.lock().unwrap().clone();
        runtime.model_cache.lock().unwrap().adopt_owned_catalog(
            trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
            vec![
                trogonai_harness_gateway::CatalogEntry {
                    id: ModelId::new(before.model.as_str()).unwrap(),
                    reasoning_efforts: vec![named_effort("current-tier")],
                    ..catalog_entry("unused/current")
                },
                trogonai_harness_gateway::CatalogEntry {
                    reasoning_efforts: vec![named_effort("staged-tier")],
                    ..catalog_entry("vendor/staged")
                },
            ],
        );
        runtime.open_model_menu().unwrap();
        runtime.set_model_menu_query("vendor/staged").unwrap();
        assert_eq!(block_on(runtime.accept_model_menu()), Ok(ModelMenuAcceptance::Advanced));
        block_on(runtime.handle_command("/effort")).unwrap();
        {
            let cache = runtime.model_cache.lock().unwrap();
            let view = cache.menu.options_view().unwrap();
            assert_eq!(view.model.as_str(), before.model.as_str());
            assert_eq!(view.labels, ["default", "current-tier"]);
        }
        assert!(!runtime.step_back_model_menu());
        runtime.set_model_menu_query("current-tier").unwrap();
        assert_eq!(block_on(runtime.accept_model_menu()), Ok(ModelMenuAcceptance::Applied));
        let after = runtime.session_commands.lock().unwrap().clone();
        assert_eq!(after.model, before.model);
        assert_eq!(after.fast_mode, before.fast_mode);
        assert_eq!(after.permission_mode, before.permission_mode);
        assert_eq!(after.effort, named_effort("current-tier"));
        assert_eq!(
            runtime.worker.lock().unwrap().effective_agent_turn_settings().effort,
            after.effort
        );
    });
}

#[test]
fn closing_the_model_menu_part_way_applies_nothing_and_starts_over_next_time() {
    with_native_writable_tool_result_runtime(|runtime| {
        let before = runtime.session_commands.lock().unwrap().clone();
        staged_model_menu(runtime);
        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::Advanced)
        );
        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::Advanced)
        );

        runtime.close_model_menu().expect("the menu closes");
        runtime.open_model_menu().expect("the menu reopens");

        assert_eq!(runtime.model_menu_stage(), ModelPickerStage::Model);
        let after = runtime.session_commands.lock().unwrap().clone();
        assert_eq!(after.model, before.model);
        assert_eq!(after.effort, before.effort);
        assert_eq!(after.fast_mode, before.fast_mode);
    });
}

#[test]
fn stepping_back_from_the_speed_question_returns_to_effort_then_the_models() {
    with_native_writable_tool_result_runtime(|runtime| {
        staged_model_menu(runtime);
        assert!(!runtime.step_back_model_menu());
        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::Advanced)
        );
        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::Advanced)
        );

        assert!(runtime.step_back_model_menu());
        assert_eq!(runtime.model_menu_stage(), ModelPickerStage::Effort);
        assert!(runtime.step_back_model_menu());
        assert_eq!(runtime.model_menu_stage(), ModelPickerStage::Model);
        assert!(runtime.model_menu_active());
    });
}

#[test]
fn the_model_menu_switches_only_the_model_and_waits_for_a_ready_row() {
    with_native_writable_tool_result_runtime(|runtime| {
        let before = runtime.session_commands.lock().unwrap().clone();
        runtime.open_model_menu().expect("the menu opens");
        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::NothingSelected),
            "no catalog has loaded, so there is no row to choose"
        );
        assert_eq!(runtime.session_commands.lock().unwrap().model, before.model);

        runtime.model_cache.lock().unwrap().adopt_owned_catalog(
            trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
            vec![
                plain_catalog_entry("vendor/first"),
                plain_catalog_entry("vendor/second"),
            ],
        );
        runtime.open_model_menu().expect("the menu reopens on the catalog");
        runtime.set_model_menu_query("vendor").expect("the query is accepted");
        assert_eq!(runtime.model_menu_query(), "vendor");
        assert!(runtime.move_model_menu(trogonai_harness_types::MenuStep::Next));

        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::Applied)
        );
        let after = runtime.session_commands.lock().unwrap().clone();
        assert_eq!(after.model.as_str(), "vendor/second");
        assert_eq!(after.effort, before.effort);
        assert_eq!(after.fast_mode, before.fast_mode);
    });
}

#[test]
fn native_model_search_renders_and_accepts_the_same_ranked_model() {
    with_native_writable_tool_result_runtime(|runtime| {
        runtime.model_cache.lock().unwrap().adopt_owned_catalog(
            trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
            vec![
                plain_catalog_entry("openai/gpt-4.5-preview"),
                plain_catalog_entry("openai/gpt-5"),
                plain_catalog_entry("anthropic/claude-opus-4.8"),
                plain_catalog_entry("acme/gpt5-lite"),
            ],
        );
        runtime.open_model_menu().unwrap();
        runtime.set_model_menu_query("gpt5").unwrap();
        {
            let cache = runtime.model_cache.lock().unwrap();
            let items = render_model_menu_items(&cache.menu.items);
            let projection = model_menu_projection(ModelMenuSource {
                active: cache.menu.active,
                load_state: render_model_menu_load_state(cache.menu.load_state),
                items: &items,
                provider_index: cache.menu.provider_index(),
                selected_index: cache.menu.selected_index,
                query: cache.menu.query(),
                ..ModelMenuSource::default()
            });
            assert_eq!(projection.filtered_item_count(), 3);
            for (index, id) in ["acme/gpt5-lite", "openai/gpt-5", "openai/gpt-4.5-preview"]
                .into_iter()
                .enumerate()
            {
                assert_eq!(projection.item_at(index).unwrap().id.as_str(), id);
            }
        }
        assert!(runtime.move_model_menu(trogonai_harness_types::MenuStep::Next));
        assert_eq!(
            runtime
                .model_cache
                .lock()
                .unwrap()
                .menu
                .selected_model()
                .unwrap()
                .as_str(),
            "openai/gpt-5",
        );
        assert_eq!(
            futures_executor::block_on(runtime.accept_model_menu()),
            Ok(ModelMenuAcceptance::Applied),
        );
        assert_eq!(runtime.session_commands.lock().unwrap().model.as_str(), "openai/gpt-5");
    });
}

/// A run with no session open must not claim a tool-result store, and a
/// run with one open must actually be able to read back through it: the
/// two facts a hardcoded `None` and a silently-always-`None` method are
/// each separately indistinguishable from, until something reads through
/// them.
pub(super) fn with_native_writable_tool_result_runtime(assertions: impl FnOnce(&NativeAppRuntimeComposition<'_>)) {
    with_native_writable_tool_result_runtime_and_faults(|runtime, _| assertions(runtime));
}

pub(super) fn with_native_writable_tool_result_runtime_and_faults(
    assertions: impl FnOnce(&NativeAppRuntimeComposition<'_>, &trogonai_harness_host::private_state::memory::Faults),
) {
    with_native_writable_tool_result_runtime_and_home(|home| home, assertions);
}

fn with_native_writable_tool_result_runtime_and_home(
    wrap_home: impl FnOnce(Arc<MemoryPrivateDir>) -> Arc<dyn PrivateDirHandle>,
    assertions: impl FnOnce(&NativeAppRuntimeComposition<'_>, &trogonai_harness_host::private_state::memory::Faults),
) {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
    let session = SessionRuntime::new(8);
    let memory_home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let faults = memory_home.faults().clone();
    let home_handle = wrap_home(memory_home);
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let model_catalog = RecordingCatalog::default();
    let settings_store = futures_util::lock::Mutex::new(
        block_on(Store::open(
            home_handle.clone(),
            PathBuf::from("/home/test/.trogonai-agent"),
            OpenMode::Writable,
            StoreHost::new(
                clock.clone(),
                timer.clone(),
                Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed()),
            ),
        ))
        .expect("the in-memory home opens writable"),
    );
    let mcp_commands = McpCommands::new(Arc::new(interactive_files.clone()));
    let mut tool_registry = builtin_registry("/managed/skills");
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
    )]
    let shell = Arc::new(trogonai_harness_tools::shell::ShellTool::new());
    tool_registry
        .register(shell)
        .expect("the shell tool has a distinct shipped name");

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
        session: Arc::new(Mutex::new(session)),
        session_persistence: Arc::new({
            let mut persistence = SessionPersistence::default();
            persistence.install_store(session_store.clone());
            std::sync::Mutex::new(persistence)
        }),
        session_store,
        session_catalog_warmup: Mutex::new(None),
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
        transcript: Arc::new(std::sync::Mutex::new(TranscriptRuntime::default())),
        clipboard: &clipboard,
        url_opener: Arc::clone(&url_opener) as Arc<dyn UrlOpener>,
        #[allow(clippy::arc_with_non_send_sync)]
        mcp: Arc::new(Mutex::new(Some(McpRuntime::new(ElicitationCapabilities::default())))),
        mcp_commands: &mcp_commands,
        skills_commands: Some(&skills_commands),
        credits: Some(&credits),
        model_catalog: Some(&model_catalog),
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
        settings_store: Some(&settings_store),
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
        // Honours the capabilities it is handed rather than discarding
        // them, so a test can see what the caller asked for.
        load_mcp_runtime: Arc::new(|capabilities| Ok(Some(McpRuntime::new(capabilities)))),
        mcp_on_use: Mutex::default(),
        mcp_reload_pending: std::sync::Mutex::new(None),
        mcp_authentication_pending: std::sync::Mutex::new(None),
        mcp_startup_notice: std::sync::Mutex::new(McpStartupNotice::Settled),
        mcp_availability: Arc::default(),
        environment: Arc::new(trogonai_harness_host::MapEnvironment::new()),
        host: trogonai_harness_host::memory::memory_host(interactive_files.clone()),
        files: Arc::new(interactive_files.clone()),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: std::sync::Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_prompt, _live, _startup| Ok(())),
        resizes: std::sync::Mutex::new(None),
        lifecycle_view: std::sync::Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        launch: std::sync::Mutex::new(AppliedInteractiveLaunch::default()),
        handoff: std::sync::Mutex::new(None),
        upgrade: native_upgrade::Runtime::default(),
        lifecycle_events: Arc::new(std::sync::Mutex::new(Vec::new())),
        processed_prompts: Arc::new(std::sync::Mutex::new(Vec::new())),
        historical_session_labels: RefCell::new(
            trogonai_harness_core::app_session_runtime::HistoricalSessionLabels::new("/workspace"),
        ),
        frame: std::sync::Mutex::new(NativeFrameState::default()),
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(Some(Arc::new(
            startup_state::load_libtrogonai_startup_state("/workspace", DEFAULT_MODEL, MaxAgentSteps::default())
                .expect("the composition test workspace root is valid"),
        )))),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    // Before any session is open, the field's fallback is what production
    // relied on before this row: a hardcoded `None`. A method that stayed
    // `None` on every path would look identical from here.
    assert!(
        runtime.tool_result_store().is_none(),
        "a run with no writable session open must not claim a tool-result store"
    );

    // Start a real writable session the way `ensure_turn_writable` does in
    // production, so `self.writable` carries an installed
    // `SessionChildCapability` the way every live session does.
    let (conversation_language, permissions) = {
        let session = runtime
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (session.conversation_language().clone(), session.permissions().clone())
    };
    let state = trogonai_harness_cli::ask::run::fresh_ask_state(
        runtime.clock,
        runtime.entropy.as_ref(),
        &runtime.workspace_root,
        &conversation_language,
        &permissions,
        trogonai_harness_session::DurableSessionPreferences::new(
            ModelId::new(DEFAULT_MODEL).expect("the default model is valid"),
        ),
    );
    let session_cancel = CancelToken::new();
    let session_tracer = Arc::new(Tracer::disabled());
    let host = SessionHost {
        clock: &runtime.clock_handle,
        timer: runtime.timer.as_ref(),
        entropy: runtime.entropy.as_ref(),
        cancel: &session_cancel,
        tracer: &session_tracer,
    };
    let wait = HeldCommitWait {
        within: Duration::from_secs(5),
        clock: Arc::clone(&runtime.clock_handle),
        timer: Arc::clone(&runtime.timer),
        cancel: session_cancel.clone(),
    };
    let writable = block_on(trogonai_harness_session::start::start_writable_session(
        &runtime.session_store,
        state,
        &SessionLogOptions::default(),
        wait,
        &host,
    ))
    .expect("an in-memory writable session starts");
    *runtime
        .writable
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(
        trogonai_harness_session::NativeWritableSession::from_conversation(writable),
    );

    // File a result directly under the session's own tool-results child,
    // the same way a turn whose output was too large for the transcript
    // would.
    let stored_text = "needle-in-a-stored-result ".repeat(64);
    let handle = {
        let mut writable_guard = runtime
            .writable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let writable = writable_guard.as_mut().expect("the session just started is open");
        let capability = writable
            .child_capability()
            .expect("a freshly started session carries an installed child capability");
        block_on(trogonai_harness_tools::result_store::store_large_result(
            capability,
            "q-call",
            "grep_files",
            &stored_text,
        ))
        .expect("the in-memory session store accepts the write")
    };

    // The production path: this is the same call `execute_tool_call`
    // makes to build a `ToolContext`.
    let store = runtime
        .tool_result_store()
        .expect("a run with an open, capability-bearing session returns a store");
    let context = ToolContext {
        cancel: runtime.cancel.clone(),
        trace_parent: None,
        host: runtime.host.clone(),
        session_id: SessionId::new("native-interactive").expect("the native interactive session id is valid"),
        call_id: ToolCallId::new("t-read").expect("a call id is a name"),
        mode: PermissionMode::Ask,
        workspace_roots: vec![runtime.workspace_root.clone()],
        home: None,
        tool_result_store: Some(store),
    };

    let outcome = block_on(
        trogonai_harness_tools::ReadToolResultTool::default()
            .call(serde_json::json!({ "handle": handle.as_str() }), &context),
    )
    .expect("the stored result is read back, not refused as absent");

    assert!(
        outcome.content.contains("needle-in-a-stored-result"),
        "the window read back should contain what was actually stored: {}",
        outcome.content
    );
    assertions(&runtime, &faults);
}

mod missing_key_tests;
mod replay_hardness_tests;

use trogonai_harness_core::app::AppRuntimeComposition;
use trogonai_harness_core::app_bootstrap_runtime::BootstrapApplication;

/// Blocks the first caller of [`Self::wait_once`] until
/// [`GateRelease::release`] lets it through.
///
/// A real skill discovery over an in-memory filesystem, or a credential
/// read with nothing to read, finishes near instantly, so whether it is
/// still running the instant bootstrap returns is a race with the
/// scheduler, not a real property of the test. This seam makes "still
/// running" a fact the test controls instead of one it hopes for.
struct StartupGate {
    hold: Mutex<Option<mpsc::Receiver<()>>>,
}

impl StartupGate {
    fn wait_once(&self) {
        let receiver = self
            .hold
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(receiver) = receiver {
            // A hang guard, not a time limit: every test releases its
            // gates within milliseconds, so this only fires when something
            // waits on a held startup task, such as bootstrap reading the
            // credential inline, and then fails instead of hanging.
            if let Err(mpsc::RecvTimeoutError::Timeout) = receiver.recv_timeout(Duration::from_secs(60)) {
                panic!("a startup task waited on a gate the test never released");
            }
        }
    }
}

/// Lets a [`StartupGate`] through, exactly once.
///
/// Dropping an unreleased handle releases it too, so a test that never
/// calls [`Self::release`] does not leak the blocked thread.
struct GateRelease {
    sender: Mutex<Option<mpsc::Sender<()>>>,
}

impl GateRelease {
    fn release(&self) {
        if let Some(sender) = self
            .sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = sender.send(());
        }
    }
}

impl Drop for GateRelease {
    fn drop(&mut self) {
        self.release();
    }
}

fn startup_gate() -> (Arc<StartupGate>, GateRelease) {
    let (sender, receiver) = mpsc::channel();
    (
        Arc::new(StartupGate {
            hold: Mutex::new(Some(receiver)),
        }),
        GateRelease {
            sender: Mutex::new(Some(sender)),
        },
    )
}

/// A [`FileSystem`] that blocks the first call it receives on a shared
/// [`StartupGate`], then delegates every call, gated or not, to
/// `inner`.
///
/// Wraps only the filesystem handed to skill discovery: the rest of the
/// composition keeps talking to the unwrapped in-memory filesystem, so
/// nothing else in bootstrap or the assertions below waits on the gate.
struct GatedFileSystem {
    inner: Arc<dyn FileSystem>,
    gate: Arc<StartupGate>,
}

#[async_trait::async_trait]
impl FileSystem for GatedFileSystem {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.read(path).await
    }

    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.write(path, contents).await
    }

    async fn metadata(&self, path: &Path) -> Result<trogonai_harness_host::Metadata, trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.metadata(path).await
    }

    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.read_dir(path).await
    }

    async fn remove(&self, path: &Path) -> Result<(), trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.remove(path).await
    }

    async fn remove_dir(&self, path: &Path) -> Result<(), trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.remove_dir(path).await
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.create_dir_all(path).await
    }

    async fn rename(&self, from: &Path, to: &Path) -> Result<(), trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.rename(from, to).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.canonicalize(path).await
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.read_link(path).await
    }

    async fn entry_identity(
        &self,
        path: &Path,
    ) -> Result<trogonai_harness_types::FileIdentity, trogonai_harness_host::FsError> {
        self.gate.wait_once();
        self.inner.entry_identity(path).await
    }
}

/// The two startup tasks [`with_freshly_bootstrapped_native_runtime`]
/// holds open, each released on its own.
///
/// The fixture's last local, so it drops, and releases whatever is
/// still held, before the runtime, the app and the bootstrap providers,
/// any of which may join a startup task on drop: a held task joined
/// first would hang the test, on a panic as much as on a normal return.
struct StartupHolds {
    discovery: GateRelease,
    credential: GateRelease,
}

/// Whether the fixture's deferred stored-credential read resolves as
/// soon as it starts, or only once the test releases
/// [`StartupHolds::credential`].
#[derive(Clone, Copy)]
enum CredentialRead {
    Immediate,
    Held,
}

/// Builds a real native composition, pre-seeds `pending_credential` with
/// a background task that resolves at once or only when released (see
/// [`CredentialRead`]), and then runs the actual production bootstrap
/// (`native_bootstrap::bootstrap_native_application`) over it.
///
/// Only the stored-credential read is a double here: everything else,
/// including real skill discovery over an in-memory filesystem and the
/// real `AppBootstrapRuntime::bootstrap` call that `request_first_frame`
/// comes from, runs for real, so what the three tests below observe is
/// what bootstrap itself does, not a mock of it.
///
/// Skill discovery is held at a [`StartupGate`] until `assertions`
/// releases it (or returns, which releases it too): the real discovery
/// over an in-memory filesystem is fast enough to finish before
/// bootstrap even returns, so without the gate, whether it is still
/// pending by the time `assertions` runs would be a scheduling race
/// rather than a fact the test controls. The bootstrap environment names
/// a `HOME` for the same reason: with none, discovery answers the empty
/// catalog without asking the filesystem anything, so the gate would
/// never engage.
fn with_freshly_bootstrapped_native_runtime(
    credential_read: CredentialRead,
    assertions: impl FnOnce(&NativeAppRuntimeComposition<'_>, &StartupHolds),
) {
    with_freshly_bootstrapped_native_runtime_resolving_to(
        credential_read,
        StartupCredentialOutcome {
            credential: None,
            stored_key_status: StoredKeyReadStatus::NotFound,
        },
        assertions,
    );
}

/// As [`with_freshly_bootstrapped_native_runtime`], but the deferred
/// credential read resolves to `credential_outcome` rather than always
/// to a missing credential, so a test can observe what happens once a
/// real credential lands after the first frame.
fn with_freshly_bootstrapped_native_runtime_resolving_to(
    credential_read: CredentialRead,
    credential_outcome: StartupCredentialOutcome,
    assertions: impl FnOnce(&NativeAppRuntimeComposition<'_>, &StartupHolds),
) {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let (discovery_gate, discovery_release) = startup_gate();
    let (credential_gate, credential_release) = startup_gate();
    if matches!(credential_read, CredentialRead::Immediate) {
        credential_release.release();
    }
    let clipboard = RecordingClipboard::default();
    let url_opener = Arc::new(RecordingUrlOpener::new(trogonai_harness_host::LaunchOutcome::Opened));
    let mcp_commands = McpCommands::new(Arc::new(interactive_files.clone()));
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
    let interactive_startup = Arc::new(trogonai_harness_cli::ask::test_fixtures::test_missing_key_startup(
        DEFAULT_MODEL,
        MaxAgentSteps::default(),
    ));
    let credential_task = native_bootstrap::PendingCredential::new(BackgroundTask::spawn(move || {
        credential_gate.wait_once();
        credential_outcome
    }));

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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
        transcript: Arc::new(Mutex::new(TranscriptRuntime::default())),
        clipboard: &clipboard,
        url_opener: Arc::clone(&url_opener) as Arc<dyn UrlOpener>,
        #[allow(clippy::arc_with_non_send_sync)]
        mcp: Arc::new(Mutex::new(None)),
        mcp_commands: &mcp_commands,
        skills_commands: Some(&skills_commands),
        credits: Some(&credits),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
        auth_home: Some(home.clone()),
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
        files: Arc::new(interactive_files.clone()),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: std::sync::Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_prompt, _live, _startup| Ok(())),
        resizes: std::sync::Mutex::new(None),
        lifecycle_view: std::sync::Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        launch: std::sync::Mutex::new(AppliedInteractiveLaunch::default()),
        handoff: std::sync::Mutex::new(None),
        upgrade: native_upgrade::Runtime::default(),
        lifecycle_events: Arc::new(std::sync::Mutex::new(Vec::new())),
        processed_prompts: Arc::new(std::sync::Mutex::new(Vec::new())),
        historical_session_labels: RefCell::new(
            trogonai_harness_core::app_session_runtime::HistoricalSessionLabels::new("/workspace"),
        ),
        frame: std::sync::Mutex::new(NativeFrameState::default()),
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(Some(Arc::clone(&interactive_startup)))),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(Some(credential_task)),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };
    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let mut app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    let mut bootstrap_providers = native_bootstrap::NativeBootstrapProviders::new(
        Arc::clone(&interactive_startup),
        Arc::new(trogonai_harness_host::MapEnvironment::new().with("HOME", "/home/test")),
        Arc::new(GatedFileSystem {
            inner: Arc::new(interactive_files.clone()),
            gate: Arc::clone(&discovery_gate),
        }),
        Arc::new(|_| Ok(None)),
        Rc::new(trogonai_harness_cli::ask::mcp_seams::AskMcpSeams::new(
            home_handle.clone(),
            Arc::new(trogonai_harness_host::memory::OfflineTransport),
            Arc::new(NoSecretStore),
            clock.clone(),
            timer.clone(),
            Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed()),
            "test",
        )),
        runtime.cancel.clone(),
        runtime.host.clone(),
        Arc::clone(&runtime.clock_handle),
        Arc::clone(&runtime.timer),
        Arc::clone(&runtime.tracer),
        Arc::clone(&runtime.render_theme),
        false,
    );
    let bootstrap_config = trogonai_harness_core::app_bootstrap_runtime::BootstrapConfig {
        footer_rows: FOOTER_ROWS,
        default_model: DEFAULT_MODEL,
        default_agent_step_limit: MaxAgentSteps::default(),
        trogonai_version: env!("CARGO_PKG_VERSION"),
        record_requested: false,
    };
    native_bootstrap::bootstrap_native_application(&mut app, &runtime, &mut bootstrap_providers, bootstrap_config)
        .expect("bootstrap succeeds over a real in-memory host");

    let holds = StartupHolds {
        discovery: discovery_release,
        credential: credential_release,
    };
    assertions(&runtime, &holds);
}

/// Acceptance: the first frame renders while skill discovery and the
/// stored-credential read are both still pending.
///
/// `bootstrap_native_application` now hands `pending_skills` to the
/// render tick loop instead of joining it, and the credential read
/// seeded here deliberately outlives bootstrap, so both must still be
/// `Some` the instant bootstrap returns -- and bootstrap must have
/// requested the first frame anyway. A regression that went back to
/// joining either synchronously would make this `None` before the
/// assertions run, since `bootstrap_native_application` would block
/// until the slow credential task above finished.
#[test]
fn interrupted_hint_observation_is_nonblocking_publishes_once_and_cancels_on_transition() {
    struct ReleaseHeldObservation {
        gate: CancelToken,
        cancel: CancelToken,
    }
    impl Drop for ReleaseHeldObservation {
        fn drop(&mut self) {
            self.gate.cancel();
            self.cancel.cancel();
        }
    }
    struct HeldTimer;
    #[async_trait]
    impl Timer for HeldTimer {
        async fn sleep(&self, _: Duration) {
            std::future::pending::<()>().await;
        }
    }
    for release in [true, false] {
        with_freshly_bootstrapped_native_runtime(CredentialRead::Immediate, |runtime, _| {
            assert!(
                runtime
                    .transcript
                    .lock()
                    .unwrap()
                    .render_requests
                    .has_reason(Reason::FirstFrame)
            );
            let fresh_session = runtime.live_session_id().expect("bootstrap published a fresh session");
            let prior = trogonai_harness_session::latest_pointer::LatestPointer {
                session_id: SessionId::new("prior-interrupted").unwrap(),
                updated_at: UnixMillis::new(1),
            };
            let cancel = CancelToken::new();
            let worker_cancel = cancel.clone();
            let gate = CancelToken::new();
            let held = gate.clone();
            let (entered, entered_rx) = std::sync::mpsc::channel();
            let task = BackgroundTask::spawn(move || {
                block_on(bounded_interrupted_observation(
                    async {
                        entered.send(()).unwrap();
                        held.cancelled().await;
                        InterruptedObservation::Interrupted
                    },
                    &HeldTimer,
                    &worker_cancel,
                ))
            });
            let _release = ReleaseHeldObservation {
                gate: gate.clone(),
                cancel: cancel.clone(),
            };
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            *runtime.interrupted_hint.lock().unwrap() = Some(InterruptedHint::Running {
                prior,
                fresh_session,
                cancel: cancel.clone(),
                task,
            });
            runtime.poll_interrupted_hint().unwrap();
            assert!(
                runtime.interrupted_hint.lock().unwrap().is_some(),
                "held observation must not be joined by the loop poll"
            );
            assert!(runtime.session.try_lock().is_ok());
            assert!(runtime.session_persistence.try_lock().is_ok());
            assert!(runtime.transcript.try_lock().is_ok());
            let before = runtime.transcript.lock().unwrap().entries().len();
            if release {
                gate.cancel();
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                loop {
                    runtime.poll_interrupted_hint().unwrap();
                    if runtime.interrupted_hint.lock().unwrap().is_none() {
                        break;
                    }
                    assert!(std::time::Instant::now() < deadline, "released observer did not finish");
                    std::thread::yield_now();
                }
                runtime.poll_interrupted_hint().unwrap();
                assert_eq!(runtime.transcript.lock().unwrap().entries().len(), before + 1);
                let notices = runtime
                    .lifecycle_events
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|event| **event == "interrupted_hint_observed")
                    .count();
                assert_eq!(notices, 1);
            } else {
                runtime.prepare_live_session_transition();
                assert!(cancel.is_cancelled());
                assert!(runtime.interrupted_hint.lock().unwrap().is_none());
                assert_eq!(runtime.transcript.lock().unwrap().entries().len(), before);
                drop(gate);
            }
        });
    }
}

#[test]
fn the_first_frame_renders_while_discovery_and_the_credential_read_are_still_pending() {
    with_freshly_bootstrapped_native_runtime(CredentialRead::Held, |runtime, _holds| {
        assert!(
            runtime.pending_skills.lock().unwrap().is_some(),
            "skill discovery must still be pending right after bootstrap returns"
        );
        assert!(
            runtime.pending_credential.lock().unwrap().is_some(),
            "the stored-credential read must still be pending right after bootstrap returns"
        );
        {
            let transcript = runtime.transcript.lock().unwrap();
            assert!(
                transcript.render_requests.has_reason(Reason::FirstFrame),
                "bootstrap must request the first frame without waiting on either pending task"
            );
        }
        assert!(
            !native_bootstrap::NativeBootstrapApplication::for_pending_skills_poll(runtime, env!("CARGO_PKG_VERSION"),)
                .auth_needs_onboarding(),
            "onboarding must not trigger while the credential read is still pending"
        );
    });
}

/// Acceptance: a late skill result (and a late credential result)
/// installs on a later tick, through the same `poll_pending_skills`
/// and `poll_pending_credential` the real render tick loop calls.
#[test]
fn a_late_skill_and_credential_result_installs_on_a_later_tick() {
    with_freshly_bootstrapped_native_runtime(CredentialRead::Held, |runtime, holds| {
        assert!(runtime.pending_credential.lock().unwrap().is_some());
        holds.credential.release();
        while runtime.pending_credential.lock().unwrap().is_some() {
            runtime.poll_pending_credential();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Lets the gated discovery proceed so it can land "late", the
        // way this test's name promises, instead of leaving it blocked
        // forever on a gate nothing ever opens.
        assert!(runtime.pending_skills.lock().unwrap().is_some());
        holds.discovery.release();
        while runtime.pending_skills.lock().unwrap().is_some() {
            runtime.poll_pending_skills();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            runtime.pending_credential.lock().unwrap().is_none(),
            "a finished credential read must be consumed, not left pending forever"
        );
        assert!(
            runtime.pending_skills.lock().unwrap().is_none(),
            "a finished skill discovery must be consumed, not left pending forever"
        );
    });
}

/// Acceptance: quit during pending discovery and a pending credential
/// read joins both cleanly, through `shutdown`, rather than hanging or
/// leaking the still-running threads.
#[test]
fn quitting_during_pending_discovery_and_credential_resolution_joins_cleanly() {
    with_freshly_bootstrapped_native_runtime(CredentialRead::Held, |runtime, holds| {
        assert!(runtime.pending_skills.lock().unwrap().is_some());
        assert!(runtime.pending_credential.lock().unwrap().is_some());
        // `shutdown` joins both still-running threads, so their gates
        // must already be open before it blocks on those joins.
        holds.discovery.release();
        holds.credential.release();
        runtime.shutdown(false);
        assert!(
            runtime.pending_skills.lock().unwrap().is_none(),
            "shutdown must join, not abandon, a still-running skill discovery"
        );
        assert!(
            runtime.pending_credential.lock().unwrap().is_none(),
            "shutdown must join, not abandon, a still-running credential read"
        );
    });
}

/// Acceptance: once a deferred credential installs, the native web
/// search provider registered at bootstrap sees it for the rest of the
/// session.
///
/// Before this fix, `register_native_web_tools` was handed a one-time
/// `FixedSearchCredential` snapshot taken before the background
/// credential task was even spawned, so a credential that resolved
/// after the first frame was never visible to it. This boots through
/// the real `bootstrap_native_application`, lets the deferred
/// credential install via the same `poll_pending_credential` the render
/// tick loop calls, and asserts the exact `CredentialSeam` class
/// production registers (`LiveStartupCredentialSeam`, built here over
/// `runtime.startup`, the same cell `install_resolved_credential`
/// writes) goes from reporting no credential to reporting the resolved
/// one.
#[test]
fn a_credential_resolved_after_bootstrap_is_visible_to_the_native_search_provider() {
    let resolved = SelectedCredential::new(
        trogonai_harness_types::Credential::new("resolved-search-token").expect("a non-empty credential"),
        CredentialSource::AiGatewayApiKey,
    );
    with_freshly_bootstrapped_native_runtime_resolving_to(
        CredentialRead::Held,
        StartupCredentialOutcome {
            credential: Some(resolved),
            stored_key_status: StoredKeyReadStatus::NotAttempted,
        },
        |runtime, holds| {
            let seam = native_web::LiveStartupCredentialSeam::new(Arc::clone(&runtime.startup));
            assert_eq!(
                seam.credential(),
                None,
                "the credential has not resolved yet, so the seam must not invent one"
            );
            holds.credential.release();
            while runtime.pending_credential.lock().unwrap().is_some() {
                runtime.poll_pending_credential();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(
                seam.credential(),
                Some(trogonai_harness_types::Credential::new("resolved-search-token").expect("a non-empty credential")),
                "the search provider's seam must read the resolved credential once \
                     installation finishes, not the pre-resolution snapshot it was built with"
            );
        },
    );
}

/// Acceptance: once a deferred credential installs, the automatic
/// permission reviewer sees it for the rest of the session.
///
/// Before this fix, `permission_reviewer` was a field built once at
/// bootstrap from the pre-resolution snapshot, so a credential that
/// resolved afterward was never reviewed with for the rest of the
/// session. `automatic_reviewer` (this module) rebuilds it fresh from
/// live `startup()` state on every admission check instead, so this
/// asserts the method goes from `None` (no credential yet) to `Some`
/// once the same deferred-credential path the search-provider test
/// above exercises installs.
#[test]
fn a_credential_resolved_after_bootstrap_is_visible_to_the_automatic_reviewer() {
    let resolved = SelectedCredential::new(
        trogonai_harness_types::Credential::new("resolved-review-token").expect("a non-empty credential"),
        CredentialSource::AiGatewayApiKey,
    );
    with_freshly_bootstrapped_native_runtime_resolving_to(
        CredentialRead::Held,
        StartupCredentialOutcome {
            credential: Some(resolved),
            stored_key_status: StoredKeyReadStatus::NotAttempted,
        },
        |runtime, holds| {
            assert!(
                runtime.automatic_reviewer().is_none(),
                "the credential has not resolved yet, so there is no authority to review with"
            );
            holds.credential.release();
            while runtime.pending_credential.lock().unwrap().is_some() {
                runtime.poll_pending_credential();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(
                runtime.automatic_reviewer().is_some(),
                "the automatic reviewer must be built from the resolved credential once \
                     installation finishes, not stay absent for the rest of the session"
            );
        },
    );
}

#[test]
fn the_startup_mcp_notice_waits_for_discovery_and_is_posted_once() {
    with_native_writable_tool_result_runtime(|runtime| {
        {
            let mut mcp = runtime.mcp.lock().unwrap();
            let mcp = mcp.as_mut().expect("the fixture installs a runtime");
            let mut down = trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                trogonai_harness_mcp::contract::ServerConfig {
                    name: "down".to_owned(),
                    transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                    command: Some("server".to_owned()),
                    enabled: true,
                    ..trogonai_harness_mcp::contract::ServerConfig::default()
                },
            );
            down.state = trogonai_harness_mcp::server_runtime::catalog::ServerState::Failed;
            mcp.servers.push(down);
        }
        assert_eq!(
            runtime.take_mcp_startup_health_notice(),
            None,
            "nothing is owed before discovery starts"
        );

        runtime.start_mcp_discovery();
        runtime.mcp.lock().unwrap().as_mut().unwrap().discovery =
            trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Loading;
        assert_eq!(runtime.take_mcp_startup_health_notice(), None);
        assert_eq!(
            *runtime.mcp_startup_notice.lock().unwrap(),
            McpStartupNotice::Owed,
            "a notice is held, not dropped, while discovery runs"
        );

        runtime.mcp.lock().unwrap().as_mut().unwrap().discovery =
            trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Complete;
        let entries = runtime.transcript.lock().unwrap().entries().len();
        runtime.collect_loop_facts().expect("loop facts collect");
        assert_eq!(
            runtime.transcript.lock().unwrap().entries().len(),
            entries + 1,
            "the settled notice reaches the transcript"
        );
        runtime.collect_loop_facts().expect("loop facts collect");
        assert_eq!(
            runtime.transcript.lock().unwrap().entries().len(),
            entries + 1,
            "the notice is posted once"
        );

        runtime.start_mcp_discovery();
        assert_eq!(
            runtime.take_mcp_startup_health_notice().as_deref(),
            Some("MCP startup: 1 server needs attention, 1 failed. Use /mcp list for details.")
        );

        runtime.start_mcp_discovery();
        let unpublished = runtime.mcp.lock().unwrap().take();
        assert_eq!(runtime.take_mcp_startup_health_notice(), None);
        *runtime.mcp.lock().unwrap() = unpublished;
        assert_eq!(
            runtime.take_mcp_startup_health_notice(),
            None,
            "a notice with no runtime to read is dropped rather than held"
        );
    });
}

#[test]
fn every_interactive_turn_compares_availability_against_one_session_baseline() {
    with_native_writable_tool_result_runtime(|runtime| {
        let first = runtime.live_turn_state();
        let second = runtime.live_turn_state();
        assert!(Arc::ptr_eq(&first.mcp_availability, &runtime.mcp_availability));
        assert!(Arc::ptr_eq(&first.mcp_availability, &second.mcp_availability));
    });
}

#[test]
fn starting_discovery_keeps_the_tools_bootstrap_already_published() {
    with_native_writable_tool_result_runtime(|runtime| {
        runtime.mcp.lock().unwrap().as_mut().unwrap().discovery =
            trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Complete;
        runtime.start_mcp_discovery();
        assert_eq!(
            runtime.mcp.lock().unwrap().as_ref().unwrap().discovery,
            trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Complete,
            "the pass bootstrap finished stays finished, or every MCP tool reads as missing"
        );
    });
}

fn assert_current_resume_view_does_not_borrow_transcript(runtime: &NativeAppRuntimeComposition<'_>) {
    let transcript = Arc::clone(&runtime.transcript);
    let (held_tx, held_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let fallback = Arc::new(AtomicBool::new(false));
    let fallback_worker = Arc::clone(&fallback);
    let holder = std::thread::spawn(move || {
        let _held = transcript.lock().unwrap();
        held_tx.send(()).unwrap();
        if release_rx.recv_timeout(Duration::from_secs(5)).is_err() {
            fallback_worker.store(true, Ordering::SeqCst);
        }
    });
    held_rx.recv().unwrap();
    runtime.persist_resume_view_after_frame();
    let _ = release_tx.send(());
    holder.join().unwrap();
    assert!(
        !fallback.load(Ordering::SeqCst),
        "a current cached view must not wait for transcript reconstruction"
    );
}

#[test]
fn current_resume_views_do_not_reconstruct_transcript_for_live_or_loaded_owners() {
    for conversation in [false, true] {
        with_native_writable_tool_result_runtime(|runtime| {
            if conversation {
                let state = trogonai_harness_cli::ask::run::fresh_ask_state(
                    runtime.clock,
                    runtime.entropy.as_ref(),
                    &runtime.workspace_root,
                    &Default::default(),
                    &Default::default(),
                    trogonai_harness_session::DurableSessionPreferences::new(ModelId::new(DEFAULT_MODEL).unwrap()),
                );
                let host = SessionHost {
                    clock: &runtime.clock_handle,
                    timer: runtime.timer.as_ref(),
                    entropy: runtime.entropy.as_ref(),
                    cancel: &runtime.cancel,
                    tracer: &runtime.tracer,
                };
                let loaded = block_on(runtime.session_store.root().start_conversation_session(
                    state,
                    &SessionLogOptions::default(),
                    &host,
                ))
                .unwrap();
                *runtime.writable.lock().unwrap() = Some(
                    trogonai_harness_session::NativeWritableSession::from_conversation(loaded),
                );
            } else {
                runtime
                    .writable
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .mark_resume_view_current();
            }
            assert_current_resume_view_does_not_borrow_transcript(runtime);
        });
    }
}

#[test]
fn stale_resume_views_are_written_for_current_and_parked_owners() {
    for parked in [false, true] {
        with_native_writable_tool_result_runtime(|runtime| {
            // The resume view is kept beside the event log only; a session in
            // the conversation format has none to go stale.
            let state = trogonai_harness_cli::ask::run::fresh_ask_state(
                runtime.clock,
                runtime.entropy.as_ref(),
                &runtime.workspace_root,
                &Default::default(),
                &Default::default(),
                trogonai_harness_session::DurableSessionPreferences::new(ModelId::new(DEFAULT_MODEL).unwrap()),
            );
            let cancel = CancelToken::new();
            let tracer = Arc::new(Tracer::disabled());
            let host = SessionHost {
                clock: &runtime.clock_handle,
                timer: runtime.timer.as_ref(),
                entropy: runtime.entropy.as_ref(),
                cancel: &cancel,
                tracer: &tracer,
            };
            *runtime.writable.lock().unwrap() =
                Some(trogonai_harness_session::NativeWritableSession::from_conversation(
                    block_on(runtime.session_store.root().start_conversation_session(
                        state,
                        &SessionLogOptions::default(),
                        &host,
                    ))
                    .unwrap(),
                ));
            runtime
                .transcript
                .lock()
                .unwrap()
                .write_transcript(b"cached completed answer", true);
            runtime
                .writable
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .mark_resume_view_stale();
            if parked {
                runtime.park_turn_writable();
            }
            runtime.persist_resume_view_after_frame();
            let check = |writable: &trogonai_harness_session::NativeWritableSession| {
                assert!(!writable.resume_view_stale());
                let leaf =
                    trogonai_harness_host::LeafName::new(trogonai_harness_session::resume_view::SIDECAR_FILE).unwrap();
                let file = block_on(writable.store().handle().open_child_file(&leaf))
                    .unwrap()
                    .unwrap();
                let bytes = block_on(file.read_all(256 * 1024)).unwrap();
                let view = trogonai_harness_session::resume_view::View::decode(&bytes).unwrap();
                assert!(view.text.contains("cached completed answer"));
            };
            if parked {
                check(runtime.session_persistence.lock().unwrap().writable().unwrap());
            } else {
                check(runtime.writable.lock().unwrap().as_ref().unwrap());
            }
        });
    }
}

#[test]
fn native_clear_runtime_preserves_durable_history_and_live_transcript_state() {
    with_native_writable_tool_result_runtime(|runtime| {
        runtime.park_turn_writable();
        let finished = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(
            trogonai_harness_types::history::AssistantHistoryTurn::new(
                trogonai_harness_types::execution::UserTurn::new("durable prompt"),
                "durable answer",
            ),
        )));
        runtime
            .append_finished_prompt(finished)
            .expect("finished turn commits through native session persistence");
        runtime
            .write_transcript_classified(b"durable answer", true, RawEntryClass::UnknownRaw)
            .expect("the assistant text is present in the rendered transcript");
        runtime.persist_resume_view_after_frame();
        assert!(
            !runtime
                .session_persistence
                .lock()
                .unwrap()
                .writable()
                .expect("the completed session is parked")
                .resume_view_stale(),
            "the parked production writer accepts the current resume view"
        );

        runtime
            .transcript
            .lock()
            .unwrap()
            .write_transcript(b"visible history", true);
        let pinned = runtime
            .transcript
            .lock()
            .unwrap()
            .store
            .append_pinned_tool_status_atomic(b"live tool status");
        {
            let mut frame = runtime.frame.lock().unwrap();
            frame.shadow = Some(Grid::new(80, 24).expect("valid grid"));
            frame.composer = "held draft".to_owned();
            frame.pending_images.push(trogonai_harness_types::ImageAttachment {
                id: 1,
                path: "draft.png".to_owned(),
                media_type: "image/png".to_owned(),
                snapshot_path: Some("draft.snapshot".to_owned()),
                snapshot_sha256: Some("hash".to_owned()),
            });
        }

        assert!(AppRuntimeComposition::native_clear_probe_eligible(runtime, b'x'));
        assert_eq!(AppRuntimeComposition::native_clear_probe_expected_row(runtime), Some(1));
        assert_eq!(AppRuntimeComposition::native_clear_probe_expected_row(runtime), None);
        AppRuntimeComposition::reset_visual_epoch_for_native_clear(runtime).expect("native visual epoch resets");

        let frame = runtime.frame.lock().unwrap();
        assert!(frame.shadow.is_none());
        assert_eq!(frame.composer, "held draft");
        assert_eq!(frame.pending_images.len(), 1);
        drop(frame);
        let transcript = runtime.transcript.lock().unwrap();
        assert!(transcript.terminal_reset_pending);
        assert!(transcript.tool_status_entry_label(pinned).is_some());
        drop(transcript);

        let persistence = runtime.session_persistence.lock().unwrap();
        let persisted = persisted_turns(
            persistence
                .writable()
                .expect("the session remains open in production persistence"),
        );
        assert!(persisted.iter().any(|turn| matches!(
            turn,
            HistoryTurn::Assistant(turn) if turn.assistant == "durable answer"
        )));

        let checkpoint = trogonai_harness_session::RecoveryCheckpoint {
            disposition: trogonai_harness_session::RecoveryCheckpointDisposition::Continuable,
            turn_id: NonZeroU64::new(7).expect("nonzero turn id"),
            user: trogonai_harness_types::execution::UserTurn::new("resume actual queued recovery"),
            assistant_source: trogonai_harness_session::DurableBytes::default(),
            execution: trogonai_harness_types::ExecutionMemory::default(),
            cause: trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted,
            action: trogonai_harness_types::ModelRecoveryAction::Paused,
            tool_state: trogonai_harness_session::RecoveryToolState::None,
            authority: trogonai_harness_session::TurnAuthority::new(
                trogonai_harness_types::ProviderId::Gateway,
                ModelId::new("model").expect("model id"),
            ),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: trogonai_harness_session::ProviderAttempts::new(NonZeroUsize::new(3).expect("nonzero attempts")),
        };
        let mut queued = QueuedPrompt::new(
            "resume actual queued recovery",
            PromptRoute {
                model: ModelId::new(DEFAULT_MODEL).expect("model id"),
                authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
                credential_source: None,
            },
            trogonai_harness_agent::prompt_queue::PermissionSnapshot {
                mode: PermissionMode::Ask,
            },
        );
        queued.recovery = Some(QueuedRecovery {
            checkpoint: checkpoint.clone(),
            source_already_presented: false,
        });
        runtime
            .worker
            .lock()
            .unwrap()
            .enqueue_prompt(queued, &runtime.tracer)
            .expect("production worker queue accepts recovery");
        AppRuntimeComposition::reset_visual_epoch_for_native_clear(runtime)
            .expect("visual reset does not disturb queued recovery");
        let queued = runtime
            .worker
            .lock()
            .unwrap()
            .try_take_next_prompt(&runtime.tracer)
            .expect("recovery stays queued after native clear");
        assert_eq!(queued.recovery.expect("queued recovery remains").checkpoint, checkpoint);
    });
}

#[test]
fn a_finished_turn_save_failure_closes_the_native_worker_queue() {
    with_native_writable_tool_result_runtime_and_faults(|runtime, faults| {
        runtime.park_turn_writable();
        let route = PromptRoute {
            model: ModelId::new(DEFAULT_MODEL).expect("the test model is valid"),
            authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
            credential_source: None,
        };
        let permission = trogonai_harness_agent::prompt_queue::PermissionSnapshot {
            mode: PermissionMode::Ask,
        };
        let queued = QueuedPrompt::new("retain this correction", route.clone(), permission);
        let correction = "keep the complete correction é
"
        .repeat(150);
        let mut answered = trogonai_harness_types::AssistantHistoryTurn::new(
            trogonai_harness_types::UserTurn::new("original request"),
            "the answer remains visible when saving fails",
        );
        answered
            .execution
            .steering
            .push(trogonai_harness_types::execution::PersistedSteering::new(
                correction.clone(),
                0,
            ));
        let turn = HistoryTurn::Assistant(Box::new(answered));
        {
            let mut worker = runtime.worker.lock().unwrap();
            worker
                .enqueue_prompt(queued, &runtime.tracer)
                .expect("the first turn is admitted");
            worker.try_take_next_prompt(&runtime.tracer).expect("the turn starts");
            worker.push_event(WorkerEvent::FinishPrompt(Box::new(FinishedPrompt::new(turn))));
        }
        faults.fail_file_sync();
        assert!(
            native_worker::collect(runtime, &NoopNotifications).is_err(),
            "a failed durable save must not acknowledge a finalized turn"
        );
        let followup = QueuedPrompt::new("next turn", route, permission);
        assert!(matches!(
            runtime.worker.lock().unwrap().enqueue_prompt(followup, &runtime.tracer),
            Err(trogonai_harness_agent::worker_runtime::EnqueueRefusedError::FinalizationFailed)
        ));
        let session = runtime.session.lock().unwrap();
        assert_eq!(session.history().len(), 1);
        let HistoryTurn::Assistant(answered) = &session.history()[0] else {
            panic!("the visible completed turn is retained");
        };
        assert_eq!(answered.execution.steering[0].text, correction);
    });
}

#[test]
fn a_poisoned_turn_queue_lock_is_recorded_when_settling_finished_prompts() {
    with_native_writable_tool_result_runtime(|runtime| {
        runtime.park_turn_writable();
        let route = PromptRoute {
            model: ModelId::new(DEFAULT_MODEL).expect("the test model is valid"),
            authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
            credential_source: None,
        };
        let permission = trogonai_harness_agent::prompt_queue::PermissionSnapshot {
            mode: PermissionMode::Ask,
        };
        let queued = QueuedPrompt::new("settle with a poisoned queue lock", route, permission);
        let turn = HistoryTurn::Assistant(Box::new(trogonai_harness_types::AssistantHistoryTurn::new(
            trogonai_harness_types::UserTurn::new("original request"),
            "the answer is never settled",
        )));
        {
            let mut worker = runtime.worker.lock().unwrap();
            worker
                .enqueue_prompt(queued, &runtime.tracer)
                .expect("the turn is admitted");
            let taken = worker.try_take_next_prompt(&runtime.tracer).expect("the turn starts");
            let mut finished = FinishedPrompt::new(turn);
            finished.queued_turn_id = Some(taken.turn_id);
            worker.push_event(WorkerEvent::FinishPrompt(Box::new(finished)));
        }
        // Poison the turn queue lock, so settling cannot resolve the completion owner.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = runtime.durable_queue.lock().unwrap();
            panic!("poison the turn queue lock");
        }));

        runtime.owned_turn_runtime().settle_accepted_completions();

        let failure = AppRuntimeComposition::take_shutdown_failure(runtime)
            .expect("a settle failure the poisoned queue lock caused is recorded");
        assert!(failure.contains("turn queue lock poisoned"));
    });
}

#[test]
fn shutdown_revokes_callbacks_retained_by_an_unfinished_turn() {
    with_native_writable_tool_result_runtime(|runtime| {
        let live = runtime.live_turn_state();
        trogonai_harness_core::app::AppRuntimeComposition::shutdown(runtime, false);
        assert!(live.cancel.is_cancelled());
        let entries = runtime.transcript.lock().unwrap().entries().len();
        let late_output = (live.write_output)("obsolete turn output");
        (live.restore_composer_if_empty.as_ref().unwrap())("obsolete prompt");
        let late_finish = (live.publish_finished_prompt)(FinishedPrompt::new(HistoryTurn::Interrupted(Box::new(
            trogonai_harness_types::InterruptedHistoryTurn::cancelled(trogonai_harness_types::UserTurn::new(
                "obsolete prompt",
            )),
        ))));
        assert!(late_output.is_err(), "shutdown must revoke late transcript output");
        assert!(late_finish.is_err(), "shutdown must revoke late turn publication");
        assert_eq!(runtime.transcript.lock().unwrap().entries().len(), entries);
        assert!(runtime.frame.lock().unwrap().composer.is_empty());
        assert!(runtime.pending_finished_prompt.lock().unwrap().is_none());
    });
}

#[test]
fn shutdown_persists_a_finished_turn_the_ui_never_collected() {
    with_native_writable_tool_result_runtime(|runtime| {
        runtime.park_turn_writable();
        let route = PromptRoute {
            model: ModelId::new(DEFAULT_MODEL).expect("the test model is valid"),
            authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
            credential_source: None,
        };
        let permission = trogonai_harness_agent::prompt_queue::PermissionSnapshot {
            mode: PermissionMode::Ask,
        };
        let interrupted =
            HistoryTurn::Interrupted(Box::new(trogonai_harness_types::InterruptedHistoryTurn::cancelled(
                trogonai_harness_types::UserTurn::new("a turn cancelled right before exit"),
            )));
        {
            let mut worker = runtime.worker.lock().unwrap();
            worker
                .enqueue_prompt(QueuedPrompt::new("cancelled", route, permission), &runtime.tracer)
                .expect("the turn is admitted");
            worker.try_take_next_prompt(&runtime.tracer).expect("the turn starts");
            worker.push_event(WorkerEvent::FinishPrompt(Box::new(FinishedPrompt::new(interrupted))));
        }

        trogonai_harness_core::app::AppRuntimeComposition::shutdown(runtime, false);

        let session = runtime.session.lock().unwrap();
        assert_eq!(session.history().len(), 1);
        assert!(matches!(session.history()[0], HistoryTurn::Interrupted(_)));
        let persistence = runtime.session_persistence.lock().unwrap();
        let writable = persistence
            .writable()
            .expect("the session stays writable through shutdown");
        assert_eq!(persisted_turns(writable).len(), 1);
    });
}

#[test]
fn a_stored_tool_result_this_runs_own_session_wrote_reads_back_through_read_tool_result() {
    with_native_writable_tool_result_runtime(|_| {});
}

#[test]
fn native_replay_spools_keep_their_owner_and_refuse_unknown_handles_after_a_session_switch() {
    with_native_writable_tool_result_runtime(|runtime| {
        let artifacts = native_worker::SessionCommandArtifacts::capture(
            &runtime.writable,
            Arc::clone(&runtime.clock_handle),
            Arc::clone(&runtime.tracer),
        );
        let spool = trogonai_harness_tools::session_replay::SessionReplayStore::following(
            Arc::clone(&runtime.writable),
            Arc::clone(&runtime.entropy),
        );
        let (handle, mut file) = block_on(spool.create_spool()).expect("the admitted owner creates a spool");
        block_on(file.write_all(b"original session bytes")).unwrap();
        block_on(file.sync()).unwrap();
        drop(file);
        let mut original = runtime.writable.lock().unwrap().take().unwrap();
        let state = trogonai_harness_cli::ask::run::fresh_ask_state(
            runtime.clock,
            runtime.entropy.as_ref(),
            &runtime.workspace_root,
            &Default::default(),
            &Default::default(),
            trogonai_harness_session::DurableSessionPreferences::new(ModelId::new(DEFAULT_MODEL).unwrap()),
        );
        let cancel = CancelToken::new();
        let tracer = Arc::new(Tracer::disabled());
        let host = SessionHost {
            clock: &runtime.clock_handle,
            timer: runtime.timer.as_ref(),
            entropy: runtime.entropy.as_ref(),
            cancel: &cancel,
            tracer: &tracer,
        };
        let wait = HeldCommitWait {
            within: Duration::from_secs(5),
            clock: Arc::clone(&runtime.clock_handle),
            timer: Arc::clone(&runtime.timer),
            cancel: cancel.clone(),
        };
        let mut replacement = trogonai_harness_session::NativeWritableSession::from_conversation(
            block_on(trogonai_harness_session::start::start_writable_session(
                &runtime.session_store,
                state,
                &SessionLogOptions::default(),
                wait,
                &host,
            ))
            .unwrap(),
        );
        assert_ne!(replacement.active_id(), original.active_id());
        let name = ManagedName::new(handle.as_str()).unwrap();
        let mut collision = block_on(
            replacement
                .child_capability()
                .unwrap()
                .create_exclusive_file(ManagedChildKind::CommandArtifacts, &name),
        )
        .unwrap();
        block_on(collision.write_all(b"different session collision")).unwrap();
        drop(collision);
        *runtime.writable.lock().unwrap() = Some(replacement);
        let mut artifact = block_on(artifacts.create()).expect("the captured owner remains available");
        block_on(artifact.append(CommandOutputStream::Stdout, b"captured command output")).unwrap();
        let files = block_on(artifact.settle()).unwrap();
        let output_name = ManagedName::new(files.output_file.rsplit('/').next().unwrap()).unwrap();
        let output = block_on(
            original
                .child_capability()
                .unwrap()
                .open_file_read_only(ManagedChildKind::CommandArtifacts, &output_name),
        )
        .unwrap();
        assert_eq!(block_on(output.read_range(0, 64)).unwrap(), b"captured command output");
        {
            let mut slot = runtime.writable.lock().unwrap();
            let replacement = slot.as_mut().unwrap();
            assert!(
                block_on(
                    replacement
                        .child_capability()
                        .unwrap()
                        .open_file_read_only(ManagedChildKind::CommandArtifacts, &output_name)
                )
                .is_err(),
                "late spilling must never write into the replacement session"
            );
        }
        let mut original_file = block_on(spool.open_spool(&handle)).unwrap();
        assert_eq!(
            block_on(original_file.read_range(0, 64)).unwrap(),
            b"original session bytes"
        );
        let foreign_store = trogonai_harness_tools::session_replay::SessionReplayStore::following(
            Arc::clone(&runtime.writable),
            Arc::clone(&runtime.entropy),
        );
        assert!(
            block_on(foreign_store.open_spool(&handle)).is_err(),
            "an unknown descriptor must not bind to a different session's same-named artifact"
        );
        assert!(block_on(foreign_store.delete(&handle)).is_err());
        *runtime.writable.lock().unwrap() = Some(original);
    });
}

#[test]
fn a_native_upgrade_requires_confirmation_and_hands_the_same_session_to_relaunch() {
    with_native_writable_tool_result_runtime(|runtime| {
        runtime
            .append_history_turn(HistoryTurn::Assistant(Box::new(
                trogonai_harness_types::AssistantHistoryTurn::new(
                    trogonai_harness_types::UserTurn::new("keep this conversation across the upgrade"),
                    "the persisted answer survives the reload",
                ),
            )))
            .unwrap();
        let expected_history = runtime.session.lock().unwrap().history().to_vec();
        let expected_preferences = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .state()
            .preferences
            .clone();
        let session_id = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the existing conversation is writable")
            .active_id()
            .clone();
        let upgrade = Arc::new(AutoUpgrade::new());
        let (host, _, _) = native_upgrade::tests::release_host("0.2.11");
        runtime
            .upgrade
            .start(
                Arc::clone(&upgrade),
                CurrentBuild::new(Channel::Stable, "0.2.10", ""),
                Channel::Stable,
                host,
            )
            .expect("the native automatic upgrade worker starts");
        native_upgrade::tests::wait_for_state(&upgrade, trogonai_harness_upgrade::State::Ready);

        let first =
            block_on(runtime.apply_ready_upgrade_shortcut(trogonai_harness_upgrade::UpgradeReadiness::default()))
                .expect("the ready update asks for confirmation");
        assert_eq!(first, trogonai_harness_upgrade::ApplyOutcome::ConfirmationRequested);
        assert!(upgrade.take_relaunch_request().is_none());

        runtime
            .cancel_upgrade_confirmation()
            .expect("cancellation leaves the current conversation running");
        assert!(upgrade.take_relaunch_request().is_none());
        assert_eq!(
            block_on(runtime.apply_ready_upgrade_shortcut(trogonai_harness_upgrade::UpgradeReadiness::default()))
                .unwrap(),
            trogonai_harness_upgrade::ApplyOutcome::ConfirmationRequested
        );
        assert_eq!(
            block_on(
                runtime.apply_ready_upgrade_shortcut(trogonai_harness_upgrade::UpgradeReadiness {
                    prompt_present: true,
                    ..trogonai_harness_upgrade::UpgradeReadiness::default()
                })
            )
            .unwrap(),
            trogonai_harness_upgrade::ApplyOutcome::Unavailable
        );
        assert!(upgrade.take_relaunch_request().is_none());
        assert_eq!(
            block_on(runtime.apply_ready_upgrade_shortcut(trogonai_harness_upgrade::UpgradeReadiness::default()))
                .unwrap(),
            trogonai_harness_upgrade::ApplyOutcome::ConfirmationRequested
        );

        let confirmed =
            block_on(runtime.apply_ready_upgrade_shortcut(trogonai_harness_upgrade::UpgradeReadiness::default()))
                .expect("explicit confirmation prepares the durable handoff");
        assert_eq!(confirmed, trogonai_harness_upgrade::ApplyOutcome::RelaunchRequested);
        let relaunch = upgrade
            .take_relaunch_request()
            .expect("confirmation records the verified installed executable");
        assert_eq!(relaunch.executable_path(), Path::new("/installed/trogonai"));
        let handoff = runtime
            .shutdown(true)
            .expect("clean shutdown returns a validated upgrade handoff");
        assert_eq!(handoff.session_id(), &session_id);
        assert!(runtime.writable.lock().unwrap().is_none());
        assert!(runtime.session_persistence.lock().unwrap().writable().is_none());
        let host = SessionHost {
            clock: &runtime.clock_handle,
            timer: runtime.timer.as_ref(),
            entropy: runtime.entropy.as_ref(),
            cancel: &runtime.cancel,
            tracer: &runtime.tracer,
        };
        let wait = HeldCommitWait {
            within: Duration::from_secs(5),
            clock: Arc::clone(&runtime.clock_handle),
            timer: Arc::clone(&runtime.timer),
            cancel: runtime.cancel.clone(),
        };
        let resumed = block_on(runtime.session_store.resume_for_write(
            handoff.session_id(),
            &ResumeOptions::default(),
            runtime.image_repair.as_ref(),
            &wait,
            &host,
        ))
        .expect("the relaunch can acquire the same durable conversation for writing");
        assert_eq!(resumed.state().history.turns(), expected_history);
        assert_eq!(resumed.state().preferences, expected_preferences);
    });
}

#[test]
fn a_native_upgrade_without_a_durable_session_refuses_to_exit_or_relaunch() {
    with_native_writable_tool_result_runtime(|runtime| {
        runtime.writable.lock().unwrap().take();
        let upgrade = Arc::new(AutoUpgrade::new());
        let (host, _, _) = native_upgrade::tests::release_host("0.2.11");
        runtime
            .upgrade
            .start(
                Arc::clone(&upgrade),
                CurrentBuild::new(Channel::Stable, "0.2.10", ""),
                Channel::Stable,
                host,
            )
            .unwrap();
        native_upgrade::tests::wait_for_state(&upgrade, trogonai_harness_upgrade::State::Ready);
        assert_eq!(
            block_on(runtime.apply_ready_upgrade_shortcut(trogonai_harness_upgrade::UpgradeReadiness::default()))
                .unwrap(),
            trogonai_harness_upgrade::ApplyOutcome::ConfirmationRequested
        );
        assert_eq!(
            block_on(runtime.apply_ready_upgrade_shortcut(trogonai_harness_upgrade::UpgradeReadiness::default()))
                .unwrap(),
            trogonai_harness_upgrade::ApplyOutcome::Unavailable
        );
        assert!(upgrade.take_relaunch_request().is_none());
        assert!(runtime.handoff.lock().unwrap().is_none());
        assert!(!runtime.worker_shutdown.load(Ordering::SeqCst));
    });
}

#[test]
fn queue_prompt_text_returns_without_waiting_for_a_blocking_turn() {
    exercise_blocking_worker_fixture(false);
}

#[test]
fn worker_fixture_unwind_releases_held_turn_and_joins_before_runtime_drop() {
    exercise_blocking_worker_fixture(true);
}

include!("owned_worker_lifecycle_tests.rs");
include!("owned_drop_acceptance_tests.rs");
include!("owned_io_acceptance_tests.rs");
include!("owned_restoration_tests.rs");
include!("owned_admission_tests.rs");

fn exercise_blocking_worker_fixture(unwind: bool) {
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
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
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(Some(Arc::new(
            trogonai_harness_cli::ask::test_fixtures::test_present_key_startup(DEFAULT_MODEL, MaxAgentSteps::default()),
        )))),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };
    let release_worker = || {
        let (lock, cv) = &*release_turn;
        *lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        cv.notify_all();
    };
    let worker_cleanup = NativeWorkerFixtureGuard {
        runtime: &runtime,
        release: &release_worker,
        joined: None,
    };
    runtime.start_worker_loop().expect("worker starts");
    let started = Instant::now();
    assert!(runtime.queue_prompt_text("blocked turn").expect("enqueue succeeds"));
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "enqueue must not wait for the blocking turn runner"
    );
    draw_until(&runtime, "the worker thread entered the turn runner", || {
        turn_entered.load(Ordering::SeqCst)
    });
    assert!(
        runtime.processed_prompts.lock().unwrap().is_empty(),
        "the blocking turn has not finished yet"
    );
    let facts_started = Instant::now();
    runtime
        .collect_loop_facts()
        .expect("facts collection stays non-blocking");
    assert!(
        facts_started.elapsed() < Duration::from_millis(200),
        "collect_loop_facts must not wait on the blocking turn"
    );
    assert!(
        runtime.processed_prompts.lock().unwrap().is_empty(),
        "facts collection must not finish the turn"
    );
    let joined_during_unwind = if unwind {
        let joined = AtomicBool::new(false);
        let release = || {
            let (lock, cv) = &*release_turn;
            *lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            cv.notify_all();
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _cleanup = NativeWorkerFixtureGuard {
                runtime: &runtime,
                release: &release,
                joined: Some(&joined),
            };
            panic!("intentional worker fixture unwind");
        }));
        assert!(result.is_err(), "the fixture exercises unwinding");
        joined.load(Ordering::SeqCst)
            && turn_exited.load(Ordering::SeqCst)
            && runtime.worker_join.lock().unwrap().is_none()
    } else {
        true
    };
    {
        let (lock, cv) = &*release_turn;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(wait_for_processed_prompts(&runtime, 1, Duration::from_secs(2)));
    drop(worker_cleanup);
    let _ =
        <NativeAppRuntimeComposition as trogonai_harness_core::app::AppRuntimeComposition>::shutdown(&runtime, false);
    assert!(
        joined_during_unwind,
        "fixture unwinding must join the held worker before runtime drop"
    );
}

#[test]
fn configure_frame_geometry_records_a_resize_render_event_only_on_a_real_change() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(move |_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    // The default `TranscriptRuntime::layout` is already 24x80 (see
    // `TranscriptRuntime::default`), so this first call is a no-op
    // resize and must not record anything.
    runtime
        .configure_frame_geometry(24, 80)
        .expect("24x80 is a valid layout");
    assert!(
        runtime.diagnostics.lock().render_events().is_empty(),
        "a resize to the layout's current size must not record a render event"
    );

    runtime
        .configure_frame_geometry(30, 100)
        .expect("30x100 is a valid layout");
    let events_after_first_resize = runtime.diagnostics.lock().render_events().to_vec();
    assert_eq!(
        events_after_first_resize.len(),
        1,
        "a real geometry change must record exactly one render event"
    );
    assert_eq!(
        events_after_first_resize[0].kind(),
        trogonai_harness_agent::render_metrics::Kind::Resize
    );
    assert_eq!(events_after_first_resize[0].detail(), "old=80x24 new=100x30");

    // Repeating the same size must not add a second breadcrumb.
    runtime
        .configure_frame_geometry(30, 100)
        .expect("30x100 is still a valid layout");
    assert_eq!(
        runtime.diagnostics.lock().render_events().len(),
        1,
        "an unchanged size must not record another render event"
    );

    let _ =
        <NativeAppRuntimeComposition as trogonai_harness_core::app::AppRuntimeComposition>::shutdown(&runtime, false);
}

/// The test above proves the recorder: a real resize leaves a breadcrumb
/// in `runtime.diagnostics`. `trace_report`'s own
/// `render_events_summary_reports_retained_capacity_and_kind` proves the
/// renderer: a hand-built `RenderEvent` slice renders correctly. Neither
/// proves the two are connected -- a `/trace` report built from a real,
/// production-driven resize could still render `(none recorded)` if
/// `finish_trace`'s `build_trace_report` call were never handed the
/// journal `configure_frame_geometry` actually writes into. This test
/// drives a real resize through `NativeAppRuntimeComposition` and reads
/// it back off the rendered text, the same `build_trace_report` call
/// shape `finish_trace` (`entry/mod.rs`) makes for real, not the
/// recorder's `diagnostics.render_events()` and not a hand-built
/// fixture.
///
/// A single populated run is not enough: a report that happens to
/// contain `kind=resize` somewhere would pass a bare `.contains` check
/// even if some other section coincidentally carried the same text. So
/// this captures the report from the same session before any resize,
/// and asserts that only the `## Recent Renderer Events` section --
/// everything else in the report, byte for byte -- differs between the
/// two renders.
#[test]
fn a_real_resize_names_itself_in_the_rendered_trace_report_not_just_the_recorded_ring() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(move |_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let render_report = |runtime: &NativeAppRuntimeComposition<'_>| -> String {
        let diagnostics = runtime.diagnostics.lock();
        trace_report::build_trace_report(
            runtime.clock.now(),
            &TraceSummary {
                version: "test",
                revision: "",
                platform: "test",
                build: "test",
                model: "rust-model",
                fast_mode: false,
                permission_mode: "ask",
                sandbox: "none",
                workspace: "test-workspace",
            },
            &diagnostics,
            TraceSections::default(),
        )
    };

    // Rendered before any resize -- the renderer-events section must be
    // the placeholder, and nothing anywhere in the report may already
    // say `kind=resize`, or the after-comparison below proves nothing.
    let before = render_report(&runtime);
    assert!(
        !before.contains("kind=resize"),
        "a fresh session must not already show a resize anywhere in its /trace report: \
             {before}"
    );

    runtime
        .configure_frame_geometry(30, 100)
        .expect("30x100 is a valid layout");
    assert_eq!(
        runtime.diagnostics.lock().render_events().len(),
        1,
        "a real geometry change must record exactly one render event"
    );

    let after = render_report(&runtime);

    // Split each report at the `## Recent Renderer Events` section so
    // the prefix and suffix around it can be compared byte for byte.
    // Anything but that section changing between the two renders would
    // mean this resize leaked into some other section's evidence, or
    // that unrelated report state drifted between the two calls --
    // either way not what this test is chartered to show.
    fn split(report: &str) -> (&str, &str, &str) {
        const HEADER: &str = "## Recent Renderer Events";
        const NEXT_HEADER: &str = "## Transcript Timeline";
        let header_at = report
            .find(HEADER)
            .expect("build_trace_report always writes the Recent Renderer Events header");
        let next_at = report[header_at..]
            .find(NEXT_HEADER)
            .map(|offset| header_at + offset)
            .expect("Transcript Timeline always follows Recent Renderer Events");
        (&report[..header_at], &report[header_at..next_at], &report[next_at..])
    }
    let (before_prefix, before_section, before_suffix) = split(&before);
    let (after_prefix, after_section, after_suffix) = split(&after);

    assert_eq!(
        before_prefix, after_prefix,
        "driving a resize must not change anything before the Recent Renderer Events \
             section"
    );
    assert_eq!(
        before_suffix, after_suffix,
        "driving a resize must not change anything after the Recent Renderer Events \
             section"
    );
    assert!(
        before_section.contains("(none recorded)"),
        "the pre-resize report's own Recent Renderer Events section must be the empty \
             placeholder: {before_section}"
    );
    assert!(
        after_section.contains("kind=resize") && after_section.contains("old=80x24 new=100x30"),
        "the rendered /trace report must name the resize just driven through the real \
             production path (`configure_frame_geometry` -> its journal ->\
             `build_trace_report`), not just an empty Recent Renderer Events section: \
             {after_section}"
    );

    let _ =
        <NativeAppRuntimeComposition as trogonai_harness_core::app::AppRuntimeComposition>::shutdown(&runtime, false);
}

/// Records the preferences it was handed.
#[derive(Default)]
struct PreferenceRecorder(Mutex<Vec<Preferences>>);

impl NotificationProvider for PreferenceRecorder {
    fn configure(&self) -> Result<(), DuplicateHandlerNameError> {
        Ok(())
    }
    fn set_preferences(&self, preferences: Preferences) {
        self.0.lock().unwrap().push(preferences);
    }
    fn preferences(&self) -> Preferences {
        Preferences::default()
    }
    fn max_enabled(&self) -> bool {
        false
    }
    fn queue(&self, _notification: Notification) {}
    fn presentation_finished(&self) {}
    fn flush(&self) {}
    fn play_cue(&self, _cue: Cue) {}
    fn play_max_cue(&self, _cue: Cue) {}
    fn dispatch_attention_required(&self, _turn_id: TurnId, _kind: AttentionKind) {}
}

#[test]
fn saved_sound_preferences_reach_the_app_once() {
    let pending = Mutex::new(None);
    let recorder = PreferenceRecorder::default();
    apply_pending_notification_preferences(&pending, &recorder);
    assert!(recorder.0.lock().unwrap().is_empty(), "nothing was saved");
    let off = Preferences::default();
    *pending.lock().unwrap() = Some(off);
    apply_pending_notification_preferences(&pending, &recorder);
    apply_pending_notification_preferences(&pending, &recorder);
    assert_eq!(*recorder.0.lock().unwrap(), vec![off]);
}

#[test]
fn a_sound_patch_names_every_sound_it_turns_on() {
    let patch = UserSettingsPatch {
        notification_turn_end: Some(true),
        notification_attention_required: Some(true),
        notification_max: Some(false),
        ..UserSettingsPatch::default()
    };
    assert_eq!(
        sound_preferences(&patch),
        Preferences {
            turn_end: true,
            attention_required: true,
            max: false,
        }
    );
    assert_eq!(sound_preferences(&UserSettingsPatch::default()), Preferences::default());
}

/// Counts how often the queue was played.
#[derive(Default)]
struct FlushCounter(std::sync::atomic::AtomicUsize);

impl NotificationProvider for FlushCounter {
    fn configure(&self) -> Result<(), DuplicateHandlerNameError> {
        Ok(())
    }
    fn set_preferences(&self, _preferences: Preferences) {}
    fn preferences(&self) -> Preferences {
        Preferences::default()
    }
    fn max_enabled(&self) -> bool {
        false
    }
    fn queue(&self, _notification: Notification) {}
    fn presentation_finished(&self) {}
    fn flush(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn play_cue(&self, _cue: Cue) {}
    fn play_max_cue(&self, _cue: Cue) {}
    fn dispatch_attention_required(&self, _turn_id: TurnId, _kind: AttentionKind) {}
}

#[test]
fn a_queued_attention_cue_is_played_on_the_next_pass_and_only_once() {
    let queued = std::sync::atomic::AtomicBool::new(false);
    let counter = FlushCounter::default();
    play_queued_attention(&queued, &counter);
    assert_eq!(counter.0.load(Ordering::SeqCst), 0, "nothing asked for attention");
    queued.store(true, Ordering::SeqCst);
    play_queued_attention(&queued, &counter);
    play_queued_attention(&queued, &counter);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1, "one prompt rings once");
}

/// A notification provider that answers every call without recording
/// anything, for tests where notification delivery is not what is under
/// test.
#[derive(Default)]
struct NoopNotifications;

impl NotificationProvider for NoopNotifications {
    fn configure(&self) -> Result<(), DuplicateHandlerNameError> {
        Ok(())
    }

    fn set_preferences(&self, _preferences: Preferences) {}

    fn preferences(&self) -> Preferences {
        Preferences::default()
    }

    fn max_enabled(&self) -> bool {
        false
    }

    fn queue(&self, _notification: Notification) {}

    fn presentation_finished(&self) {}

    fn flush(&self) {}

    fn play_cue(&self, _cue: Cue) {}

    fn play_max_cue(&self, _cue: Cue) {}

    fn dispatch_attention_required(&self, _turn_id: TurnId, _kind: AttentionKind) {}
}

impl InteractiveNotificationProvider for NoopNotifications {
    fn configure_lifecycle(&self) -> Result<HookRuntimeView, DuplicateHandlerNameError> {
        Ok(HookRuntimeView::empty())
    }
}

/// A stream provider that never actually opens a turn, for tests where
/// no turn is run.
struct StubStream;

#[async_trait]
impl trogonai_harness_contracts::provider::StreamProvider for StubStream {
    async fn stream(
        &self,
        _request: trogonai_harness_contracts::provider::ProviderRequest,
    ) -> Result<trogonai_harness_contracts::provider::EventStream, trogonai_harness_contracts::provider::ProviderError>
    {
        Err(trogonai_harness_contracts::provider::ProviderError::BadRequest(
            "stub stream provider serves no turns".to_owned(),
        ))
    }

    async fn models(&self) -> Result<Vec<ModelId>, trogonai_harness_contracts::provider::ProviderError> {
        Ok(Vec::new())
    }
}

/// A project-context provider contributing nothing, for tests where
/// gathered context is not what is under test.
#[derive(Debug, Default)]
struct NoopContextProvider;

#[async_trait]
impl trogonai_harness_agent::context_contract::ContextProvider for NoopContextProvider {
    fn id(&self) -> &str {
        "noop"
    }

    async fn gather_project_context(
        &self,
        _input: &trogonai_harness_agent::context_contract::InitialContextInput<'_>,
    ) -> trogonai_harness_agent::context_contract::ProviderContext {
        trogonai_harness_agent::context_contract::ProviderContext::default()
    }

    fn append_static(
        &self,
        _input: &trogonai_harness_agent::context_contract::StaticContextInput<'_>,
        _messages: &mut Vec<Message>,
    ) {
    }

    async fn append_transient(
        &self,
        _input: &trogonai_harness_agent::context_contract::TransientContextInput<'_>,
        _messages: &mut Vec<Message>,
    ) {
    }
}

/// The text a transcript source draws, without its escape sequences.
pub(super) fn visible_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(next) = chars.next() {
                    if next == '\x07' || (next == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Writes one resumable session manifest directly under a private-dir
/// home, bypassing the writable-session-creation machinery so a footer
/// menu test has something real to list.
fn seed_resumable_session(home: &Arc<MemoryPrivateDir>, id: &str, workspace_root: &str) {
    seed_resumable_session_at(home, id, workspace_root, 500, "go");
}

/// [`seed_resumable_session`] with the time it was last used and the prompt it shows in the menu.
fn seed_resumable_session_at(
    home: &Arc<MemoryPrivateDir>,
    id: &str,
    workspace_root: &str,
    updated_at_ms: u64,
    prompt: &str,
) {
    let turn = format!(r#"{{"kind":"assistant","user":{{"text":"{prompt}","images":[]}},"assistant":"ok"}}"#);
    let manifest = format!(
        r#"{{"schema_version":2,"id":"{id}","workspace_root":"{workspace_root}","created_at_ms":100,"updated_at_ms":{updated_at_ms},"conversation_language":"en","history_len":1,"history":[{turn}],"total_input_tokens":0,"total_output_tokens":0}}"#
    );
    // `put_dir` replaces a directory that is there, which would drop the sessions seeded before.
    let profile = home
        .dir(trogonai_harness_types::Profile::DIR_NAME)
        .unwrap_or_else(|| home.put_dir(trogonai_harness_types::Profile::DIR_NAME, Mode::PRIVATE_DIR));
    let sessions = profile
        .dir(trogonai_harness_types::Profile::SESSIONS_DIR)
        .unwrap_or_else(|| profile.put_dir(trogonai_harness_types::Profile::SESSIONS_DIR, Mode::PRIVATE_DIR));
    sessions.put_dir(id, Mode::PRIVATE_DIR).put_file(
        trogonai_harness_session::log_markers::MANIFEST_FILE,
        manifest.into_bytes(),
        Mode::PRIVATE_FILE,
    );
}

/// The longest a gated sleep holds its thread, so a test whose gate is never released fails
/// rather than hangs.
const SLEEP_GATE_BOUND: Duration = Duration::from_secs(5);

/// Holds the first sleep after [`Self::arm`] until [`Self::release`], so a test can see what
/// the app does while some wait is still in progress.
#[derive(Default)]
struct SleepGate {
    state: Mutex<SleepGateState>,
    changed: Condvar,
}

#[derive(Default)]
struct SleepGateState {
    armed: bool,
    holding: bool,
    released: bool,
}

impl SleepGate {
    fn arm(&self) {
        self.state.lock().expect("sleep gate lock").armed = true;
    }

    /// Holds the calling thread if the gate is armed, until released or [`SLEEP_GATE_BOUND`].
    fn pass(&self) {
        let mut state = self.state.lock().expect("sleep gate lock");
        if !state.armed {
            return;
        }
        state.armed = false;
        state.holding = true;
        self.changed.notify_all();
        let (mut state, _) = self
            .changed
            .wait_timeout_while(state, SLEEP_GATE_BOUND, |state| !state.released)
            .expect("sleep gate lock");
        state.holding = false;
        self.changed.notify_all();
    }

    /// Whether a sleep is held now, waiting up to [`SLEEP_GATE_BOUND`] for one to arrive.
    fn wait_until_holding(&self) -> bool {
        let state = self.state.lock().expect("sleep gate lock");
        let (state, _) = self
            .changed
            .wait_timeout_while(state, SLEEP_GATE_BOUND, |state| !state.holding && !state.released)
            .expect("sleep gate lock");
        state.holding
    }

    fn holding(&self) -> bool {
        self.state.lock().expect("sleep gate lock").holding
    }

    fn release(&self) {
        self.state.lock().expect("sleep gate lock").released = true;
        self.changed.notify_all();
    }
}

/// A [`FixedTimer`] whose sleeps a [`SleepGate`] can hold.
struct GatedTimer {
    inner: FixedTimer,
    gate: Arc<SleepGate>,
}

#[async_trait]
impl Timer for GatedTimer {
    async fn sleep(&self, duration: Duration) {
        self.gate.pass();
        self.inner.sleep(duration).await;
    }
}

/// Spins until `done`, failing after [`SLEEP_GATE_BOUND`] instead of hanging.
fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + SLEEP_GATE_BOUND;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::yield_now();
    }
}

/// Builds a real [`InteractiveApp`] over an in-memory host with the footer session menu's
/// seams wired, binding the names it is given: the capturing `$output`, the `$window` of
/// `$rows` rows, the seeded private `$home_handle`, the native `$runtime` and the `$app`.
/// `$launch` is the applied launch the runtime starts with, and a `seed` expression runs against
/// `$home_handle` before the sessions root opens.
/// A `sleep_gate` name binds the [`SleepGate`] every sleep of the runtime's timer passes.
/// A `clock` name binds the [`FixedClock`] the runtime tells time by, so a test can
/// advance it past a timed window.
macro_rules! session_menu_app {
    ($output:ident, $window:ident, $home_handle:ident, $runtime:ident, $app:ident, rows: $rows:expr, launch: $launch:expr $(, seed: $seed:expr)? $(, sleep_gate: $gate:ident)? $(, clock: $clock:ident)?) => {
        let clock = Arc::new(FixedClock::new());
        let sleep_gate = Arc::new(SleepGate::default());
        $(let $gate = Arc::clone(&sleep_gate);)?
        $(let $clock = Arc::clone(&clock);)?
        let timer = Arc::new(GatedTimer {
            inner: FixedTimer::on((*clock).clone()),
            gate: sleep_gate,
        });
        let $output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
        let $window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
            trogonai_harness_types::WindowSize::new($rows, 80).expect("valid terminal size"),
        );
        let $home_handle = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        $($seed;)?
        let home = PrivateStore::new($home_handle.clone());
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
                $home_handle.as_ref(),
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
        let skills_commands = RecordingSkills::default();
        let credits = RecordingCredits::default();
        let notifications = NoopNotifications;
        let agent_stream = StubStream;
        let context = ContextRegistry::new(Arc::new(NoopContextProvider));
        let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
        let tool_registry = builtin_registry("/managed/skills");
        let tracer = Tracer::disabled();
        let $runtime = NativeAppRuntimeComposition {
            program_status: Arc::new(Mutex::default()),
            clock: clock.as_ref(),
            output: &$output,
            window: &$window,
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
            session_menu_choice: Mutex::new(None),
            interrupted_hint: Mutex::new(None),
            writable: Arc::new(Mutex::new(None)),
            image_repair: Arc::new(SessionImageRepair::new(home.clone(), ImageReader::new(Arc::new(MemoryFileSystem::new())))),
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
            snapshot_discarder: Arc::clone(&snapshot_discarder),
            auth_home: None,
            auth_secrets: Arc::new(NoSecretStore),
            auth_transport: Arc::new(trogonai_harness_auth::NoOAuthTransport),
            auth_loopback: Arc::new(trogonai_harness_host::memory::ScriptedLoopback::on_port(0)),
            mcp_seams: Rc::new(trogonai_harness_cli::ask::mcp_seams::AskMcpSeams::new(
                $home_handle.clone(),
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
            change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
            tool_registry,
            permission_rules: Mutex::new(PermissionRuleSet::default()),
            review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
            workspace_root: PathBuf::from("/workspace"),
            workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
            file_workspace: None,
            login_shell: Some(PathBuf::from("/bin/sh")),
            run_queued_prompt: Arc::new(|_, _, _| Ok(())),
            resizes: Mutex::new(None),
            lifecycle_view: Mutex::new(HookRuntimeView::empty()),
            lifecycle_scope: Scope::interactive("."),
            session_hooks: session_hooks::SessionHooks::default(),
            pending_notification_preferences: Mutex::new(None),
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
            launch: Mutex::new($launch),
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
            startup: Arc::new(Mutex::new(None)),
            pending_skills: Mutex::new(None),
            pending_credential: Mutex::new(None),
            resume_view_admission: std::sync::Mutex::new(None),
            resume_view_refusal: std::sync::Mutex::new(None),
        };

        let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
        let input = trogonai_harness_host::terminal_input::NoTerminalInput;
        let title = trogonai_harness_host::NoTerminalTitle;
        #[allow(unused_mut)]
        let mut $app = InteractiveApp::init(
            &mode,
            &input,
            &$output,
            &$window,
            &title,
            &tracer,
            InteractiveProviders {
                secrets: &NoSecretStore,
                clipboard: &clipboard,
                devbox: None,
                context: &context,
                workspace_host: None,
                workspace_executor: None,
                mcp_commands: &mcp_commands,
                skills_commands: &skills_commands,
                urls: url_opener.as_ref(),
                credits: &credits,
                agent_stream: &agent_stream,
                title_model: None,
                notifications: &notifications,
                snapshot_discarder: snapshot_discarder.as_ref(),
                environment: &ProcessEnvironment,
                runtime: &$runtime,
            },
            env!("CARGO_PKG_VERSION"),
        )
        .expect("a real App initializes over an in-memory host");
    };
}

/// The footer's exit hint is painted from the gesture state the app carries
/// across the provider boundary. Once the confirmation window passes with no
/// input, the loop's facts pass takes the gesture down and asks the real
/// native runtime for a footer frame, and that frame no longer shows the hint.
#[test]
fn a_lapsed_ctrl_c_exit_hint_repaints_the_native_footer_without_input() {
    session_menu_app!(
        output,
        window,
        home_handle,
        runtime,
        app,
        rows: 24,
        launch: AppliedInteractiveLaunch::default(),
        clock: clock
    );

    const EXIT_HINT: &[u8] = b"press ctrl+c again to exit";
    let shows_hint = |bytes: &[u8]| bytes.windows(EXIT_HINT.len()).any(|window| window == EXIT_HINT);

    runtime
        .configure_frame_geometry(24, 80)
        .expect("the capturing window has a layout");

    // Type a draft the way the real loop does: each byte through the input
    // path, then a facts pass, and one further pass past the cursor probe's
    // response timeout to replay the bytes the native clear probe retained
    // while it waited for a terminal that never answers.
    for byte in b"draft" {
        app.loop_handle_byte(*byte).expect("a draft byte routes");
        app.loop_collect_facts().expect("loop facts collect");
    }
    clock.advance(trogonai_harness_tui::cursor_probe::RESPONSE_IDLE_TIMEOUT + Duration::from_millis(1));
    app.loop_collect_facts()
        .expect("the absent terminal CPR response times out and replays retained input");
    assert_eq!(runtime.frame.lock().unwrap().composer, "draft");

    app.loop_handle_byte(0x03).expect("the first ctrl-c routes");
    app.flush_requested_frame().expect("the armed frame commits");
    assert!(
        shows_hint(&output.written()),
        "the first ctrl-c should paint the exit confirmation hint; painted: {:?}",
        String::from_utf8_lossy(&output.written())
    );

    // One millisecond short of the window, the hint is still live and no
    // footer repaint is asked for.
    clock.advance(Duration::from_millis(2_999));
    app.loop_collect_facts().expect("loop facts collect");
    assert!(
        !runtime
            .transcript
            .lock()
            .unwrap()
            .render_requests
            .has_reason(Reason::Footer),
        "a live hint does not ask for a footer repaint"
    );

    // On the edge of the window, a facts pass with no input takes the hint
    // down and asks the native runtime for the footer frame that drops it.
    clock.advance(Duration::from_millis(1));
    app.loop_collect_facts().expect("loop facts collect");
    assert!(
        runtime
            .transcript
            .lock()
            .unwrap()
            .render_requests
            .has_reason(Reason::Footer),
        "the lapsed hint asks the native runtime for a footer frame"
    );
    let before = output.written().len();
    app.flush_requested_frame().expect("the expired frame commits");
    let painted = output.written();
    let repaint = &painted[before..];
    assert!(
        !shows_hint(repaint),
        "the footer frame painted after the window passed still shows the exit hint: {:?}",
        String::from_utf8_lossy(repaint)
    );
}

/// The footer session-resume menu, reached through a real [`App`] rather
/// than the [`trogonai_harness_core::app::AppRuntimeComposition`] test double, opens
/// with a real listed session, moves its selection, and closes; choosing a
/// session another run holds names why, and choosing it once free resumes it.
#[test]
fn the_session_menu_opens_moves_chooses_and_closes_through_a_real_app() {
    session_menu_app!(
        output,
        window,
        home_handle,
        runtime,
        app,
        rows: 24,
        launch: AppliedInteractiveLaunch::default(),
        seed: seed_resumable_session(&home_handle, "seeded-session", "/workspace")
    );

    block_on(app.open_session_menu(SessionListScope::AllWorkspaces, "")).expect("opening the session menu succeeds");
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert!(picker.is_active(), "the menu must be open after open_session_menu");
        assert_eq!(picker.load_state(), trogonai_harness_session::catalog::LoadState::Ready);
        assert_eq!(picker.summaries().len(), 1, "the seeded session must be listed");
        assert_eq!(picker.selected(), 0);
    }

    for byte in *b"work" {
        app.handle_byte(byte).expect("typing reaches the composer");
    }
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert_eq!(picker.query(), "work");
        assert_eq!(picker.summaries().len(), 1);
    }
    app.handle_byte(b'z').expect("typing reaches the composer");
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert_eq!(picker.query(), "workz");
        assert_eq!(
            picker.summaries().len(),
            0,
            "the search re-lists the catalog, so no session matches"
        );
        assert!(!picker.has_more());
    }
    app.handle_byte(127).expect("backspace reaches the composer");
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert_eq!(picker.query(), "work");
        assert_eq!(picker.summaries().len(), 1);
        assert_eq!(picker.selected(), 0);
    }

    let moved = app.move_session_menu(trogonai_harness_types::MenuStep::Next);
    assert!(
        moved,
        "an active, ready picker reports the move as handled even with one row to clamp to"
    );
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert_eq!(
            picker.selected(),
            0,
            "a single-item menu has nowhere to move to, so selection stays put"
        );
    }

    app.close_session_menu();
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        assert!(
            !persistence.session_picker().picker().is_active(),
            "the menu must be closed after close_session_menu"
        );
    }

    // Choosing a session another run holds leaves the menu open and says why.
    let session_dir = home_handle
        .dir(trogonai_harness_types::Profile::DIR_NAME)
        .and_then(|profile| profile.dir(trogonai_harness_types::Profile::SESSIONS_DIR))
        .and_then(|sessions| sessions.dir("seeded-session"))
        .expect("the seeded session directory");
    session_dir.put_file(
        trogonai_harness_session::log_markers::SESSION_LOCK_FILE,
        Vec::new(),
        Mode::PRIVATE_FILE,
    );
    session_dir.hold_lock(trogonai_harness_session::log_markers::SESSION_LOCK_FILE);
    block_on(app.open_session_menu(SessionListScope::AllWorkspaces, "")).expect("opening the session menu succeeds");
    app.handle_byte(b'\r')
        .expect("choosing a held session reports, not fails");
    finish_session_menu_choice(&runtime, &mut app);
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert!(picker.is_active(), "a refused choice keeps the menu open");
        assert_eq!(
            picker.selection_failure(),
            Some(trogonai_harness_session::ResumeFailure::OpenElsewhere)
        );
    }
    assert!(
        runtime.writable.lock().unwrap().is_none(),
        "a refused choice installs no session"
    );
    app.flush_requested_frame().expect("the footer repaints");
    let painted = output.written_text().expect("the frame is text");
    assert!(
        painted.contains("This session is open in another trogonai."),
        "the footer must say why the choice was refused: {painted:?}"
    );

    // Once the other run lets go, the same choice resumes the session.
    session_dir.release_lock(trogonai_harness_session::log_markers::SESSION_LOCK_FILE);
    app.handle_byte(b'\r').expect("choosing a free session resumes it");
    finish_session_menu_choice(&runtime, &mut app);
    assert!(
        !runtime
            .session_persistence
            .lock()
            .unwrap()
            .session_picker()
            .picker()
            .is_active(),
        "a resumed choice closes the menu"
    );
    assert!(runtime.writable.lock().unwrap().is_some(), "the chosen session is live");
    assert!(
        runtime
            .lifecycle_events
            .lock()
            .unwrap()
            .contains(&"resume_selected_session"),
        "the choice goes through the typed resume path"
    );
}

/// Waits for the session the picker chose to finish opening, and lets the app take it.
fn finish_session_menu_choice(runtime: &NativeAppRuntimeComposition<'_>, app: &mut InteractiveApp<'_>) {
    wait_for("the chosen session to open", || {
        runtime
            .session_menu_choice
            .lock()
            .expect("session menu choice lock")
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
    });
    app.poll_session_menu_choice()
        .expect("taking the chosen session succeeds");
}

/// Waits for the picker's background page listing to land, and lets the runtime apply it.
fn finish_session_page_listing(runtime: &NativeAppRuntimeComposition<'_>) {
    wait_for("the next page to list", || {
        runtime
            .session_catalog_warmup
            .lock()
            .expect("session catalog lock")
            .as_ref()
            .is_some_and(|task| task.handle.is_finished())
    });
    runtime.poll_session_catalog_warmup();
}

/// Choosing a session another run holds opens it on another thread: while the store waits out
/// the holder, the picker says it is opening the session and keys still reach the app, and the
/// refusal lands once the wait gives up (#3162).
#[test]
fn choosing_a_held_session_keeps_input_live_while_it_waits() {
    session_menu_app!(
        output,
        window,
        home_handle,
        runtime,
        app,
        rows: 24,
        launch: AppliedInteractiveLaunch::default(),
        seed: seed_resumable_session(&home_handle, "seeded-session", "/workspace"),
        sleep_gate: sleep_gate
    );
    let session_dir = home_handle
        .dir(trogonai_harness_types::Profile::DIR_NAME)
        .and_then(|profile| profile.dir(trogonai_harness_types::Profile::SESSIONS_DIR))
        .and_then(|sessions| sessions.dir("seeded-session"))
        .expect("the seeded session directory");
    session_dir.put_file(
        trogonai_harness_session::log_markers::SESSION_LOCK_FILE,
        Vec::new(),
        Mode::PRIVATE_FILE,
    );
    session_dir.hold_lock(trogonai_harness_session::log_markers::SESSION_LOCK_FILE);
    block_on(app.open_session_menu(SessionListScope::AllWorkspaces, "")).expect("opening the session menu succeeds");

    sleep_gate.arm();
    app.handle_byte(b'\r').expect("choosing a held session is not an error");
    assert!(
        sleep_gate.wait_until_holding(),
        "Enter returned only after the wait for the held session was over"
    );
    assert!(
        runtime
            .session_persistence
            .lock()
            .expect("session persistence lock")
            .session_picker()
            .picker()
            .is_resuming(),
        "the picker shows the session opening"
    );
    app.flush_requested_frame()
        .expect("the footer repaints while the session opens");
    let painted = output.written_text().expect("the frame is text");
    assert!(
        painted.contains("Opening this session"),
        "the footer must say the session is opening: {painted:?}"
    );
    app.handle_byte(b'x')
        .expect("a key reaches the app while the session opens");
    assert!(
        sleep_gate.holding(),
        "the key was handled while the held session was still waited on"
    );

    sleep_gate.release();
    finish_session_menu_choice(&runtime, &mut app);
    {
        let persistence = runtime.session_persistence.lock().expect("session persistence lock");
        let picker = persistence.session_picker().picker();
        assert!(picker.is_active(), "a refused choice keeps the menu open");
        assert!(!picker.is_resuming());
        assert_eq!(
            picker.selection_failure(),
            Some(trogonai_harness_session::ResumeFailure::OpenElsewhere)
        );
    }
    assert!(
        runtime.writable.lock().expect("writable lock").is_none(),
        "a refused choice installs no session"
    );
}

/// Esc while a held session opens, then a reopened picker: Enter starts the new choice at
/// once instead of waiting for the cancelled open, and the cancelled open's late result never
/// reaches the app, even when it opens its session (#3250).
#[test]
fn a_reopened_picker_chooses_again_while_a_cancelled_open_still_waits() {
    session_menu_app!(
        output,
        window,
        home_handle,
        runtime,
        app,
        rows: 24,
        launch: AppliedInteractiveLaunch::default(),
        seed: {
            seed_resumable_session_at(&home_handle, "held-session", "/workspace", 2000, "held");
            seed_resumable_session_at(&home_handle, "free-session", "/workspace", 1000, "free");
        },
        sleep_gate: sleep_gate
    );
    let held_dir = home_handle
        .dir(trogonai_harness_types::Profile::DIR_NAME)
        .and_then(|profile| profile.dir(trogonai_harness_types::Profile::SESSIONS_DIR))
        .and_then(|sessions| sessions.dir("held-session"))
        .expect("the held session directory");
    held_dir.put_file(
        trogonai_harness_session::log_markers::SESSION_LOCK_FILE,
        Vec::new(),
        Mode::PRIVATE_FILE,
    );
    held_dir.hold_lock(trogonai_harness_session::log_markers::SESSION_LOCK_FILE);
    let id = |name: &str| Some(SessionId::new(name).expect("a valid session id"));
    let selected = |runtime: &NativeAppRuntimeComposition<'_>| {
        runtime
            .session_persistence
            .lock()
            .expect("session persistence lock")
            .session_picker()
            .picker()
            .selected_id()
            .cloned()
    };

    block_on(app.open_session_menu(SessionListScope::AllWorkspaces, "")).expect("opening the session menu succeeds");
    assert_eq!(selected(&runtime), id("held-session"));
    sleep_gate.arm();
    app.handle_byte(b'\r').expect("choosing a held session is not an error");
    assert!(
        sleep_gate.wait_until_holding(),
        "the first open waits for the held session"
    );
    app.close_session_menu();

    block_on(app.open_session_menu(SessionListScope::AllWorkspaces, "")).expect("reopening the session menu succeeds");
    assert!(app.move_session_menu(trogonai_harness_types::MenuStep::Next));
    assert_eq!(selected(&runtime), id("free-session"));
    app.handle_byte(b'\r')
        .expect("choosing another session is not an error");
    assert!(
        runtime
            .session_persistence
            .lock()
            .expect("session persistence lock")
            .session_picker()
            .picker()
            .is_resuming(),
        "Enter in the reopened picker starts its choice while the cancelled open still waits"
    );
    assert!(sleep_gate.holding(), "the cancelled open is still waiting");

    // The cancelled open now gets its session, while the new choice opens.
    held_dir.release_lock(trogonai_harness_session::log_markers::SESSION_LOCK_FILE);
    sleep_gate.release();
    finish_session_menu_choice(&runtime, &mut app);
    let installed = || {
        runtime
            .writable
            .lock()
            .expect("writable lock")
            .as_ref()
            .map(|writable| writable.active_id().clone())
    };
    assert_eq!(
        installed(),
        id("free-session"),
        "the reopened picker's choice is installed"
    );
    app.poll_session_menu_choice().expect("polling again succeeds");
    assert!(
        runtime
            .session_menu_choice
            .lock()
            .expect("session menu choice lock")
            .is_none(),
        "nothing is left that could deliver the cancelled open's result"
    );
    assert_eq!(
        installed(),
        id("free-session"),
        "the cancelled open's result never replaces the chosen session"
    );
}

/// Moving onto the last loaded session lists the next page in the background, so the picker
/// grows without an Enter on the load-more row (#3206).
#[test]
fn moving_onto_the_last_loaded_session_lists_the_next_page() {
    session_menu_app!(
        output,
        window,
        home_handle,
        runtime,
        app,
        rows: 12,
        launch: AppliedInteractiveLaunch::default(),
        seed: seed_numbered_sessions(&home_handle, 25)
    );

    block_on(app.open_session_menu(SessionListScope::CurrentWorkspace, "")).expect("opening the session menu succeeds");
    let first_page = picker_page_len(&runtime);
    assert_eq!(first_page, 10);
    for _ in 1..first_page {
        assert!(app.move_session_menu(trogonai_harness_types::MenuStep::Next));
    }
    {
        let persistence = runtime.session_persistence.lock().expect("session persistence lock");
        let picker = persistence.session_picker().picker();
        assert_eq!(
            picker.selected(),
            first_page - 1,
            "the selection is on the last loaded session"
        );
        assert!(picker.is_loading_more(), "the next page is on its way");
    }
    assert!(
        runtime
            .session_catalog_warmup
            .lock()
            .expect("session catalog lock")
            .is_some(),
        "moving onto the last session starts listing the next page"
    );

    finish_session_page_listing(&runtime);
    {
        let persistence = runtime.session_persistence.lock().expect("session persistence lock");
        let picker = persistence.session_picker().picker();
        assert!(!picker.is_loading_more());
        assert_eq!(picker.summaries().len(), 20, "the next page is loaded");
        assert_eq!(picker.selected(), first_page - 1, "the selection stays put");
    }
    assert!(
        runtime.writable.lock().expect("writable lock").is_none(),
        "no session was resumed"
    );
}

/// Seeds `count` resumable sessions of the current workspace, newest last-numbered, each with a
/// prompt of its own, plus one of another workspace the current-workspace picker must not list.
fn seed_numbered_sessions(home: &Arc<MemoryPrivateDir>, count: u64) {
    for number in 0..count {
        seed_resumable_session_at(
            home,
            &format!("session-{number:02}"),
            "/workspace",
            1000 + number,
            &format!("note-{number:02}"),
        );
    }
    seed_resumable_session_at(home, "elsewhere", "/other", 5000, "other-workspace");
}

/// A launch with `--pick` opens the footer session picker for the current workspace as soon as
/// the app starts, instead of leaving a blank session with no way to choose.
#[test]
fn a_pick_launch_opens_the_session_picker_at_startup() {
    session_menu_app!(
        output,
        window,
        home_handle,
        runtime,
        app,
        rows: 24,
        launch: AppliedInteractiveLaunch {
            requested_resume: Some(trogonai_harness_core::app::LaunchResumeTarget::Pick),
            ..AppliedInteractiveLaunch::default()
        },
        seed: seed_numbered_sessions(&home_handle, 3)
    );

    app.start_resumed_session_warmup();
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert!(picker.is_active(), "a --pick launch must open the picker");
        assert_eq!(
            picker.scope(),
            trogonai_harness_interaction::app_session_runtime::SessionPickerScope::CurrentWorkspace
        );
        assert_eq!(picker.load_state(), trogonai_harness_session::catalog::LoadState::Ready);
        assert_eq!(picker.summaries().len(), 3, "only this workspace's sessions are listed");
    }
    assert!(
        runtime.writable.lock().unwrap().is_none(),
        "nothing is resumed until a session is chosen"
    );
    app.flush_requested_frame().expect("the footer paints");
    let painted = output.written_text().expect("the frame is text");
    assert!(
        painted.contains("note-02"),
        "the painted footer lists the sessions: {painted:?}"
    );
    assert!(!painted.contains("other-workspace"), "{painted:?}");
}

/// Moving down a long list keeps the selection inside the rows the footer paints, which on a
/// short terminal are fewer than the terminal's own row count.
#[test]
fn the_session_picker_selection_stays_inside_the_painted_rows() {
    session_menu_app!(
        output,
        window,
        home_handle,
        runtime,
        app,
        rows: 12,
        launch: AppliedInteractiveLaunch::default(),
        seed: seed_numbered_sessions(&home_handle, 25)
    );

    block_on(app.open_session_menu(SessionListScope::CurrentWorkspace, "")).expect("opening the session menu succeeds");
    let painted_sessions = {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert!(picker.has_more(), "the first page does not hold every session");
        let painted = trogonai_harness_render::footer_resume_menu::visible_navigation_items_for_terminal_rows(
            session_menu_projection(picker, 0),
            12,
        );
        assert!(
            painted < 12,
            "a short terminal paints fewer rows than it has: {painted}"
        );
        usize::from(painted) - 1
    };

    for step in 1..=picker_page_len(&runtime) {
        assert!(app.move_session_menu(trogonai_harness_types::MenuStep::Next));
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        let selected = picker.selected();
        if selected >= picker.summaries().len() {
            break;
        }
        assert!(
            (picker.window_start()..picker.window_start() + painted_sessions).contains(&selected),
            "step {step}: selection {selected} left the painted window starting at {}",
            picker.window_start()
        );
    }
}

/// The number of sessions the picker's first page holds.
fn picker_page_len(runtime: &NativeAppRuntimeComposition<'_>) -> usize {
    runtime
        .session_persistence
        .lock()
        .unwrap()
        .session_picker()
        .picker()
        .summaries()
        .len()
}

/// Enter on the picker's "load more" row loads the next page and keeps the selection on the
/// first session it brought in.
#[test]
fn enter_on_the_load_more_row_loads_the_next_page() {
    session_menu_app!(
        output,
        window,
        home_handle,
        runtime,
        app,
        rows: 12,
        launch: AppliedInteractiveLaunch::default(),
        seed: seed_numbered_sessions(&home_handle, 25)
    );

    block_on(app.open_session_menu(SessionListScope::CurrentWorkspace, "")).expect("opening the session menu succeeds");
    let first_page = picker_page_len(&runtime);
    assert_eq!(first_page, 10);
    for _ in 0..first_page {
        assert!(app.move_session_menu(trogonai_harness_types::MenuStep::Next));
    }
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert_eq!(picker.selected(), first_page, "the selection is on the load-more row");
        assert!(picker.selected_id().is_none());
    }

    app.handle_byte(b'\r')
        .expect("Enter on the load-more row is not an error");
    finish_session_page_listing(&runtime);
    {
        let persistence = runtime.session_persistence.lock().unwrap();
        let picker = persistence.session_picker().picker();
        assert!(picker.is_active(), "loading more keeps the menu open");
        assert!(!picker.is_loading_more());
        assert_eq!(picker.summaries().len(), 20, "the next page is loaded");
        assert_eq!(picker.selected(), first_page, "the selection is the first new session");
        assert!(picker.selected_id().is_some());
    }
    assert!(runtime.writable.lock().unwrap().is_none(), "no session was resumed");
}

/// Resuming a saved session by id, with no cached view painted first,
/// shows each saved turn once.
#[test]
fn a_session_resumed_without_a_cached_view_shows_each_saved_turn_once() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
    let home_handle = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    seed_resumable_session(&home_handle, "seeded-session", "/workspace");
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
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        launch: Mutex::new(AppliedInteractiveLaunch {
            requested_resume: Some(trogonai_harness_core::app::LaunchResumeTarget::Id(
                "seeded-session".to_owned(),
            )),
            ..AppliedInteractiveLaunch::default()
        }),
        handoff: Mutex::new(None),
        upgrade: native_upgrade::Runtime::default(),
        lifecycle_events: Arc::new(Mutex::new(Vec::new())),
        processed_prompts: Arc::new(Mutex::new(Vec::new())),
        historical_session_labels: RefCell::new(
            trogonai_harness_core::app_session_runtime::HistoricalSessionLabels::new("/workspace"),
        ),
        frame: Mutex::new(NativeFrameState::default()),
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    assert!(
        block_on(trogonai_harness_core::app::AppRuntimeComposition::resume_selected_session(&runtime))
            .expect("the seeded session resumes"),
        "a requested id is resumed"
    );
    let mut transcript = runtime.transcript.lock().unwrap();
    let published = transcript
        .store
        .pending_resume_source
        .take()
        .expect("the resumed history waits for its first publication");
    let retained = visible_text(&transcript.prepare_transcript_source(None).bytes);
    assert_eq!(visible_text(&published.bytes), retained);
    assert_eq!(retained.matches("go").count(), 1, "{retained}");
    assert_eq!(retained.matches("ok").count(), 1, "{retained}");
}

/// A resumed call that never reported back may have run, so it is not shown
/// as one that was cancelled.
#[test]
fn a_resumed_call_with_no_result_is_shown_as_one_that_may_have_run() {
    with_native_writable_tool_result_runtime(|runtime| {
        let call = ToolCall::local(
            ToolCallId::new("held").expect("a call id"),
            ToolName::new("shell").expect("a tool name"),
            serde_json::json!({"action": "run", "command": "make deploy"}).to_string(),
        );
        let mut turn = trogonai_harness_types::history::AssistantHistoryTurn::new(
            trogonai_harness_types::execution::UserTurn::new("go"),
            "ok",
        );
        turn.execution
            .tool_steps
            .push(trogonai_harness_types::execution::ToolExecutionStep::new(
                vec![call],
                Vec::new(),
            ));
        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        state.history = trogonai_harness_session::DurableHistory::new(vec![HistoryTurn::Assistant(Box::new(turn))]);

        block_on(native_worker::replay_saved_session(runtime, &state)).expect("the saved session replays");

        let mut transcript = runtime.transcript.lock().unwrap();
        let rendered = visible_text(&transcript.prepare_transcript_source(None).bytes);
        let row = rendered
            .lines()
            .find(|line| line.contains("make deploy"))
            .unwrap_or_else(|| panic!("the call has a row: {rendered}"));
        assert!(row.contains('\u{25cc}'), "{row}");
        assert!(!row.contains('\u{25aa}'), "{row}");
    });
}

/// A resumed session names its commands under their finished labels,
/// relative to the live root, and reclips them like live rows.
#[test]
fn a_resumed_session_names_its_commands_by_the_live_root_and_reclips_them() {
    with_native_writable_tool_result_runtime(|runtime| {
        let command = format!(
            "printf '{}' && sleep 1 && printf '{}' > /workspace/out.txt",
            "x".repeat(60),
            "y".repeat(60)
        );
        let projected = command.replace("/workspace/", "./");
        let launch = "npm run dev";
        let call = |id: &str, arguments: serde_json::Value| {
            ToolCall::local(
                ToolCallId::new(id).expect("a call id"),
                ToolName::new("shell").expect("a tool name"),
                arguments.to_string(),
            )
        };
        let calls = vec![
            call("run", serde_json::json!({"action": "run", "command": command})),
            call("launch", serde_json::json!({"action": "run", "command": launch})),
            call(
                "interact",
                serde_json::json!({"action": "interact", "session_id": "shell-7"}),
            ),
            call("fail", serde_json::json!({"action": "run", "command": command})),
        ];
        let result = |id: &str, status, output: &str| {
            PersistedToolResult::new(
                ToolCallId::new(id).expect("a call id"),
                ToolName::new("shell").expect("a tool name"),
                status,
                output,
            )
        };
        let mut failed = result("fail", PersistedToolStatus::Failure, "boom");
        failed.memory = failed.memory.ending(CommandProcessOutcome::Exited { code: 1 });
        let results = vec![
            result("run", PersistedToolStatus::Success, "done"),
            result(
                "launch",
                PersistedToolStatus::Success,
                r#"{"session_id":"shell-7","status":"running"}"#,
            ),
            result("interact", PersistedToolStatus::Success, "listening"),
            failed,
        ];
        let mut turn = trogonai_harness_types::history::AssistantHistoryTurn::new(
            trogonai_harness_types::execution::UserTurn::new("go"),
            "ok",
        );
        turn.execution
            .tool_steps
            .push(trogonai_harness_types::execution::ToolExecutionStep::new(
                calls, results,
            ));
        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        state.origin_workspace_root =
            trogonai_harness_session::layout::WorkspaceRoot::new("/origin").expect("origin root");
        state.history = trogonai_harness_session::DurableHistory::new(vec![HistoryTurn::Assistant(Box::new(turn))]);

        block_on(native_worker::replay_saved_session(runtime, &state)).expect("the saved session replays");

        let mut transcript = runtime.transcript.lock().unwrap();
        transcript.store.pending_resume_source = None;
        transcript.store.presentation_mode = trogonai_harness_render::retired_settings::PresentationMode::Minimal;
        let mut rendered_at = |cols: u16| {
            transcript.layout = Layout::from_geometry(30, cols, 26, 27, 28, 29, 30);
            visible_text(&transcript.prepare_transcript_source(None).bytes)
        };

        let wide = rendered_at(200);
        assert_eq!(wide.matches(&format!("Ran {projected}")).count(), 1, "{wide}");
        assert_eq!(wide.matches(&format!("Ran {launch}")).count(), 1, "{wide}");
        assert_eq!(wide.matches(&format!("Observed {launch}")).count(), 1, "{wide}");
        assert_eq!(wide.matches(&format!("Exited 1 {projected}")).count(), 1, "{wide}");
        assert!(!wide.contains("Running"), "{wide}");
        assert!(!wide.contains("/workspace"), "{wide}");

        let full_tail = format!("{}' > ./out.txt", "y".repeat(60));
        let narrow = rendered_at(90);
        assert!(narrow.contains("Exited 1 printf"), "{narrow}");
        assert!(!narrow.contains(&full_tail), "{narrow}");
        let restored = rendered_at(200);
        assert_eq!(
            restored.matches(&format!("Exited 1 {projected}")).count(),
            1,
            "{restored}"
        );
    });
}

/// Builds a committed-file edit turn whose after-content is large enough
/// to spill once it is run through the real externalization path, the way
/// a live commit captures a presentation before it is persisted.
fn diff_spill_turn(call_id: &str, byte: u8) -> trogonai_harness_types::HistoryTurn {
    let after = String::from_utf8(vec![byte; 32 * 1024]).expect("ascii bytes are valid utf-8");
    let presentation = CommittedFilePresentation {
        review_lines: None,
        path: "src/large.rs".to_owned(),
        kind: CommittedFileKind::Edited,
        lines: vec![CommittedFileLine::addition(1, "changed")],
        stat: DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: Some(CommittedFileContent::inline("before")),
        after_content: Some(CommittedFileContent::inline(after)),
        lifecycle_id: Some(ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new(call_id).expect("a call id"),
        )),
    };
    let mut result = PersistedToolResult::new(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        PersistedToolStatus::Success,
        "edited".to_owned(),
    );
    result.memory = ToolResultMemory::inline(6, 6, false).committing(presentation);
    let call = ToolCall::local(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        r#"{"path":"src/large.rs"}"#.to_owned(),
    );
    let mut turn =
        trogonai_harness_types::AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("edit"), "done");
    turn.execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            vec![call],
            vec![result],
        ));
    trogonai_harness_types::HistoryTurn::Assistant(Box::new(turn))
}

/// Runs a turn through the same externalization call a live commit makes
/// before persisting, so its committed file actually spills to the
/// session's own artifact store rather than merely claiming to.
fn spill_turn_for_resume(runtime: &NativeAppRuntimeComposition<'_>, turn: &mut trogonai_harness_types::HistoryTurn) {
    let (handle, path) = {
        let mut writable = runtime.writable.lock().unwrap();
        let writable = writable.as_mut().expect("the runtime holds a writable session");
        let path = writable
            .child_capability()
            .expect("a child capability")
            .display_session_path()
            .to_owned();
        (Arc::clone(writable.store().handle()), path)
    };
    let mut capability = block_on(trogonai_harness_session::child_store::SessionChildCapability::init(
        handle,
        path,
        trogonai_harness_session::child_store::Mode::Writable,
    ))
    .expect("a writable capability over the same session");
    block_on(
        trogonai_harness_session::execution_externalization::externalize_conversation_turn_results(
            turn,
            Some(&mut capability),
            false,
        ),
    )
    .expect("spilling a large committed-file snapshot does not fail");
}

/// Confirms a turn built by [`diff_spill_turn`] truly spilled, so a test
/// asserting on the expanded diff is proving expansion and not an
/// accidental inline fast path.
fn assert_after_content_spilled(turn: &trogonai_harness_types::HistoryTurn) {
    let trogonai_harness_types::HistoryTurn::Assistant(assistant) = turn else {
        panic!("expected an assistant turn carrying the committed-file call");
    };
    let presentation = assistant.execution.tool_steps[0].tool_results[0]
        .memory
        .committed_file()
        .expect("the committed file presentation survives externalization");
    assert!(
        presentation
            .after_content
            .as_ref()
            .and_then(trogonai_harness_types::CommittedFileContent::as_inline)
            .is_none(),
        "the after content must actually be spilled for this fixture to prove expansion"
    );
}

/// Re-resolves the diff for the one committed-file call in a turn built
/// by [`diff_spill_turn`], against a fresh read-only capability over the
/// same session artifacts `replay_saved_session` itself would open,
/// proving the resolution outcome tied to this exact fixture shape.
fn resolve_diff_for_turn(
    runtime: &NativeAppRuntimeComposition<'_>,
    turn: &trogonai_harness_types::HistoryTurn,
) -> Option<trogonai_harness_text::diff::DiffEntryPayload> {
    let trogonai_harness_types::HistoryTurn::Assistant(assistant) = turn else {
        panic!("expected an assistant turn carrying the committed-file call");
    };
    let step = &assistant.execution.tool_steps[0];
    let call = &step.tool_calls[0];
    let result = &step.tool_results[0];
    let (handle, path) = {
        let mut writable = runtime.writable.lock().unwrap();
        let writable = writable.as_mut().expect("the runtime holds a writable session");
        let path = writable
            .child_capability()
            .expect("a child capability")
            .display_session_path()
            .to_owned();
        (Arc::clone(writable.store().handle()), path)
    };
    let mut artifacts = block_on(trogonai_harness_session::child_store::SessionChildCapability::init(
        handle,
        path,
        trogonai_harness_session::child_store::Mode::ReadOnly,
    ))
    .expect("a read-only capability over the same session");
    block_on(native_worker::resolve_committed_file_diff(&mut artifacts, call, result))
}

/// A freshly seeded turn with a spilled commit expands to its full diff
/// on resume, just as an inline one would.
#[test]
fn a_freshly_seeded_spilled_commit_resolves_its_full_diff_on_resume() {
    with_native_writable_tool_result_runtime(|runtime| {
        let mut turn = diff_spill_turn("seed-edit", b's');
        spill_turn_for_resume(runtime, &mut turn);
        assert_after_content_spilled(&turn);

        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        state.history = trogonai_harness_session::DurableHistory::new(vec![turn.clone()]);

        block_on(native_worker::replay_saved_session(runtime, &state))
            .expect("a seeded spilled commit never fails resume");

        let diff = resolve_diff_for_turn(runtime, &turn);
        let full = diff
            .and_then(|diff| diff.full)
            .expect("the seeded spill resolves to a full diff on resume");
        assert_eq!(
            full.content().iter().filter(|byte| **byte == b's').count(),
            32 * 1024,
            "the expanded diff carries every byte of the resolved after-content"
        );
    });
}

/// A session resumed into a different workspace than the one it was
/// written in, the shape an imported or migrated session takes, still
/// expands a spilled commit to its full diff.
#[test]
fn an_imported_session_with_a_spilled_commit_resolves_its_full_diff_on_resume() {
    with_native_writable_tool_result_runtime(|runtime| {
        let mut turn = diff_spill_turn("import-edit", b'i');
        spill_turn_for_resume(runtime, &mut turn);
        assert_after_content_spilled(&turn);

        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        state.origin_workspace_root =
            trogonai_harness_session::layout::WorkspaceRoot::new("/origin").expect("origin root");
        state.history = trogonai_harness_session::DurableHistory::new(vec![turn.clone()]);

        block_on(native_worker::replay_saved_session(runtime, &state))
            .expect("an imported session's spilled commit never fails resume");

        let diff = resolve_diff_for_turn(runtime, &turn);
        let full = diff
            .and_then(|diff| diff.full)
            .expect("the imported session's spill resolves to a full diff on resume");
        assert_eq!(
            full.content().iter().filter(|byte| **byte == b'i').count(),
            32 * 1024,
            "the expanded diff carries every byte of the resolved after-content"
        );
    });
}

/// A turn that follows a compaction summary still expands its spilled
/// commit to a full diff; the summary ahead of it is notice-only and
/// carries no tool calls of its own.
#[test]
fn a_turn_after_compaction_with_a_spilled_commit_resolves_its_full_diff_on_resume() {
    with_native_writable_tool_result_runtime(|runtime| {
        let mut turn = diff_spill_turn("compaction-edit", b'c');
        spill_turn_for_resume(runtime, &mut turn);
        assert_after_content_spilled(&turn);

        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        let summary =
            trogonai_harness_types::history::CompactedSummaryHistoryTurn::new("earlier turns, summarized", 3, 1);
        state.history = trogonai_harness_session::DurableHistory::new(vec![
            trogonai_harness_types::HistoryTurn::CompactedSummary(summary),
            turn.clone(),
        ]);

        block_on(native_worker::replay_saved_session(runtime, &state))
            .expect("a spilled commit after compaction never fails resume");

        let diff = resolve_diff_for_turn(runtime, &turn);
        let full = diff
            .and_then(|diff| diff.full)
            .expect("the post-compaction spill resolves to a full diff on resume");
        assert_eq!(
            full.content().iter().filter(|byte| **byte == b'c').count(),
            32 * 1024,
            "the expanded diff carries every byte of the resolved after-content"
        );
    });
}

/// A crash-recovery checkpoint's in-flight execution carries a spilled
/// commit the same way an ordinary turn does; resuming over it replays
/// the checkpoint as a synthetic interrupted turn and still expands the
/// diff.
#[test]
fn a_crash_recovery_checkpoint_with_a_spilled_commit_resolves_its_full_diff_on_resume() {
    with_native_writable_tool_result_runtime(|runtime| {
        let mut turn = diff_spill_turn("recovery-edit", b'k');
        spill_turn_for_resume(runtime, &mut turn);
        assert_after_content_spilled(&turn);
        let trogonai_harness_types::HistoryTurn::Assistant(assistant) = &turn else {
            unreachable!("diff_spill_turn always returns an assistant turn")
        };

        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        state.history = trogonai_harness_session::DurableHistory::new(Vec::new());
        state.recovery_checkpoint = Some(trogonai_harness_session::RecoveryCheckpoint {
            disposition: trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly,
            turn_id: std::num::NonZeroU64::new(1).expect("a turn is never zero"),
            user: assistant.user.clone(),
            assistant_source: trogonai_harness_session::DurableBytes::default(),
            execution: assistant.execution.clone(),
            cause: trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted,
            action: trogonai_harness_types::ModelRecoveryAction::Paused,
            tool_state: trogonai_harness_session::RecoveryToolState::default(),
            authority: trogonai_harness_session::TurnAuthority::new(
                trogonai_harness_types::ProviderId::Gateway,
                trogonai_harness_types::ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
            ),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: trogonai_harness_session::ProviderAttempts::new(
                NonZeroUsize::new(3).expect("a provider is allowed at least one attempt"),
            ),
        });

        block_on(native_worker::replay_saved_session(runtime, &state))
            .expect("a crash-recovery checkpoint's spilled commit never fails resume");

        let diff = resolve_diff_for_turn(runtime, &turn);
        let full = diff
            .and_then(|diff| diff.full)
            .expect("the checkpoint's spill resolves to a full diff on resume");
        assert_eq!(
            full.content().iter().filter(|byte| **byte == b'k').count(),
            32 * 1024,
            "the expanded diff carries every byte of the resolved after-content"
        );
    });
}

fn paused_checkpoint(
    cause: trogonai_harness_types::ModelRecoveryCause,
) -> trogonai_harness_session::RecoveryCheckpoint {
    trogonai_harness_session::RecoveryCheckpoint {
        disposition: trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly,
        turn_id: std::num::NonZeroU64::new(4).expect("a turn is never zero"),
        user: trogonai_harness_types::UserTurn::new("finish the migration"),
        assistant_source: trogonai_harness_session::DurableBytes::default(),
        execution: trogonai_harness_types::ExecutionMemory::default(),
        cause,
        action: trogonai_harness_types::ModelRecoveryAction::Paused,
        tool_state: trogonai_harness_session::RecoveryToolState::default(),
        authority: trogonai_harness_session::TurnAuthority::new(
            trogonai_harness_types::ProviderId::Gateway,
            trogonai_harness_types::ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
        ),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: trogonai_harness_session::ProviderAttempts::new(
            NonZeroUsize::new(3).expect("a provider is allowed at least one attempt"),
        ),
    }
}

fn state_pausing_at(
    runtime: &NativeAppRuntimeComposition<'_>,
    checkpoint: trogonai_harness_session::RecoveryCheckpoint,
) -> trogonai_harness_session::DurableSessionState {
    let mut state = runtime
        .writable
        .lock()
        .unwrap()
        .as_ref()
        .expect("the runtime holds a writable session")
        .state()
        .clone();
    state.recovery_checkpoint = Some(checkpoint);
    state
}

fn give_runtime_a_credential(runtime: &NativeAppRuntimeComposition<'_>) {
    *runtime.startup.lock().unwrap() = Some(Arc::new(
        trogonai_harness_cli::ask::test_fixtures::test_present_key_startup(DEFAULT_MODEL, MaxAgentSteps::default()),
    ));
}

#[test]
fn interrupted_native_queue_intent_blocks_automatic_checkpoint_replay() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_a_credential(runtime);
        runtime.queue_prompt_text("finish the migration").unwrap();
        let prompt = runtime
            .worker
            .lock()
            .unwrap()
            .try_take_next_prompt(&runtime.tracer)
            .unwrap();
        runtime.durable_prompt_started(prompt.turn_id).unwrap();
        runtime.worker.lock().unwrap().finish_processing(&runtime.tracer);
        runtime.restore_durable_queue().unwrap();
        let state = state_pausing_at(
            runtime,
            paused_checkpoint(trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted),
        );
        runtime.continue_paused_recovery(&state);
        assert_eq!(
            runtime.worker.lock().unwrap().queued_prompt_count(),
            0,
            "a checkpoint is not permission to repeat an interrupted queued input"
        );
    });
}

#[test]
fn a_resumed_pause_continues_on_its_own_without_drawing_its_turn_twice() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_a_credential(runtime);
        let checkpoint = paused_checkpoint(trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted);
        let state = state_pausing_at(runtime, checkpoint);

        runtime.continue_paused_recovery(&state);

        let worker = runtime.worker.lock().unwrap();
        let drafts = worker.queued_prompt_drafts();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].prompt, "finish the migration");
    });
}

#[test]
fn a_resumed_checkpoint_turn_keeps_its_number_and_no_other_turn_takes_it() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_a_credential(runtime);
        let checkpoint = paused_checkpoint(trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted);
        let checkpoint_turn = checkpoint.turn_id;
        let state = state_pausing_at(runtime, checkpoint);

        runtime.continue_paused_recovery(&state);

        // The checkpoint's rerun keeps its turn across a restart, so its calls must not have
        // this process's run in their MCP idempotency key.
        assert_eq!(
            runtime.tracer.turn_source(TurnId::new(checkpoint_turn.get())),
            trogonai_harness_types::TurnSource::Durable
        );
        assert_eq!(
            runtime.tracer.turn_source(TurnId::new(checkpoint_turn.get() + 1)),
            trogonai_harness_types::TurnSource::Process
        );

        // The counter restarts with the process, so it would reach the checkpoint's number: the
        // turn that gets it would share the checkpoint's keys.
        let numbered: Vec<_> = (0..8).map(|_| runtime.tracer.next_turn()).collect();
        assert!(
            !numbered.contains(&checkpoint_turn),
            "an ordinary turn was numbered {checkpoint_turn}, the resumed checkpoint's: {numbered:?}"
        );
    });
}

#[test]
fn a_queued_recovery_carries_its_checkpoint_and_knows_its_turn_is_already_on_screen() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_a_credential(runtime);
        let checkpoint = paused_checkpoint(trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted);
        let mut effects = NativeSubmissionEffects { runtime };

        let queued = effects
            .snapshot_prompt(
                &checkpoint.user.text,
                &[],
                Some(&checkpoint),
                &checkpoint.user.images,
                trogonai_harness_types::TurnId::new(checkpoint.turn_id.get()),
                true,
            )
            .expect("the checkpoint snapshots");

        let recovery = queued.recovery.expect("the checkpoint rides the prompt");
        assert!(recovery.source_already_presented);
        assert_eq!(recovery.checkpoint, checkpoint);
    });
}

#[test]
fn a_pause_that_only_records_a_finished_compaction_is_not_continued() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_a_credential(runtime);
        let checkpoint = paused_checkpoint(trogonai_harness_types::ModelRecoveryCause::CompactionPrepared);
        let state = state_pausing_at(runtime, checkpoint);

        runtime.continue_paused_recovery(&state);

        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
    });
}

#[test]
fn a_pause_without_a_credential_asks_for_sign_in_instead_of_continuing() {
    with_native_writable_tool_result_runtime(|runtime| {
        *runtime.startup.lock().unwrap() = None;
        let checkpoint = paused_checkpoint(trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted);
        let state = state_pausing_at(runtime, checkpoint);

        runtime.continue_paused_recovery(&state);

        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
        let mut transcript = runtime.transcript.lock().unwrap();
        let shown = visible_text(&transcript.prepare_transcript_source(None).bytes);
        assert!(
            shown.contains("sign in to let the interrupted response continue automatically"),
            "{shown}"
        );
    });
}

/// Selects the built-in `openrouter` provider with no key resolved, the
/// state #2929 starts from.
fn give_runtime_openrouter_without_its_key(runtime: &NativeAppRuntimeComposition<'_>) {
    let mut startup =
        trogonai_harness_cli::ask::test_fixtures::test_present_key_startup(DEFAULT_MODEL, MaxAgentSteps::default());
    startup.credential = None;
    startup.active_provider = ProviderId::parse("openrouter").expect("a configured provider id");
    startup.configured_providers = trogonai_harness_config::Registry::default();
    *runtime.startup.lock().unwrap() = Some(Arc::new(startup));
}

const OPENROUTER_MISSING_KEY: &str =
    "Provider openrouter has no key. Set OPENROUTER_API_KEY, or save a key with trogonai-agent setup openrouter.";

/// The transcript as the person reads it, without its line wrapping.
fn shown_transcript(runtime: &NativeAppRuntimeComposition<'_>) -> String {
    visible_text(&runtime.transcript.lock().unwrap().prepare_transcript_source(None).bytes)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_prompt_for_a_configured_provider_without_its_key_is_refused_before_it_starts_naming_the_key() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_openrouter_without_its_key(runtime);

        let admitted =
            block_on(AppRuntimeComposition::ensure_prompt_credential(runtime)).expect("the credential check runs");

        assert!(!admitted, "a prompt with no key for its provider must not be admitted");
        let shown = shown_transcript(runtime);
        assert!(shown.contains(OPENROUTER_MISSING_KEY), "{shown}");
    });
}

#[test]
fn a_prompt_for_a_configured_provider_with_its_key_is_admitted() {
    with_native_writable_tool_result_runtime(|runtime| {
        let mut startup =
            trogonai_harness_cli::ask::test_fixtures::test_present_key_startup(DEFAULT_MODEL, MaxAgentSteps::default());
        assert!(startup.credential.is_some(), "the fixture resolves a key");
        startup.active_provider = ProviderId::parse("openrouter").expect("a configured provider id");
        startup.configured_providers = trogonai_harness_config::Registry::default();
        *runtime.startup.lock().unwrap() = Some(Arc::new(startup));

        assert!(block_on(AppRuntimeComposition::ensure_prompt_credential(runtime)).expect("the credential check runs"));
    });
}

#[test]
fn a_key_gone_after_admission_names_the_key_rather_than_an_internal_error() {
    with_native_writable_tool_result_runtime(|runtime| {
        give_runtime_openrouter_without_its_key(runtime);

        let error = runtime
            .live_prompt_route()
            .expect_err("no route runs without the provider's key");

        assert_eq!(error, OPENROUTER_MISSING_KEY);
    });
}

/// Ticks the facts the render loop collects until `done`, the way the loop
/// does: the credential and MCP reads land on whichever tick they finish by.
fn collect_loop_facts_until(
    runtime: &NativeAppRuntimeComposition<'_>,
    waiting_for: &str,
    done: impl Fn(&NativeAppRuntimeComposition<'_>) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !done(runtime) {
        assert!(std::time::Instant::now() < deadline, "timed out: {waiting_for}");
        runtime.collect_loop_facts().expect("the loop facts collect");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Submits `prompt` while the stored key is still being read, then ticks
/// until everything but the key is ready for it.
fn submit_while_the_key_is_loading(runtime: &NativeAppRuntimeComposition<'_>, holds: &StartupHolds, prompt: &str) {
    holds.discovery.release();
    assert!(block_on(AppRuntimeComposition::ensure_prompt_credential(runtime)).expect("the credential check runs"));
    assert!(
        runtime
            .admit_submitted_text_prompt(prompt, &[])
            .expect("the prompt is taken")
    );
    runtime.note_submitted_prompt_frame_committed();
    collect_loop_facts_until(runtime, "the MCP read the prompt started", |runtime| {
        let mcp = runtime.mcp_on_use.lock().unwrap();
        mcp.prompt.is_some() && !mcp.pending()
    });
    runtime.collect_loop_facts().expect("the loop facts collect");
}

#[test]
fn a_prompt_sent_while_the_key_is_loading_waits_and_runs_with_the_loaded_key() {
    let resolved = SelectedCredential::new(
        trogonai_harness_types::Credential::new("late-key").expect("a non-empty credential"),
        CredentialSource::AiGatewayApiKey,
    );
    with_freshly_bootstrapped_native_runtime_resolving_to(
        CredentialRead::Held,
        StartupCredentialOutcome {
            credential: Some(resolved.clone()),
            stored_key_status: StoredKeyReadStatus::NotAttempted,
        },
        |runtime, holds| {
            submit_while_the_key_is_loading(runtime, holds, "hello");
            assert!(
                runtime.submission.lock().unwrap().pending.is_some(),
                "the prompt must wait for the key, not fail: {}",
                shown_transcript(runtime)
            );
            assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);

            holds.credential.release();
            collect_loop_facts_until(runtime, "the waiting prompt is queued", |runtime| {
                runtime.worker.lock().unwrap().queued_prompt_count() == 1
            });

            let queued = runtime
                .worker
                .lock()
                .unwrap()
                .try_take_next_prompt(&runtime.tracer)
                .expect("the waiting prompt reaches the worker");
            assert_eq!(queued.prompt, "hello");
            assert_eq!(queued.route.authorization, resolved.token.into());
        },
    );
}

#[test]
fn a_prompt_sent_while_the_key_is_loading_fails_naming_the_key_once_none_is_found() {
    with_freshly_bootstrapped_native_runtime(CredentialRead::Held, |runtime, holds| {
        give_runtime_openrouter_without_its_key(runtime);
        submit_while_the_key_is_loading(runtime, holds, "hello");
        assert!(
            runtime.submission.lock().unwrap().pending.is_some(),
            "the prompt must not fail before the read finishes: {}",
            shown_transcript(runtime)
        );

        holds.credential.release();
        collect_loop_facts_until(runtime, "the waiting prompt fails", |runtime| {
            runtime.submission.lock().unwrap().pending.is_none()
        });

        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
        let shown = shown_transcript(runtime);
        assert!(shown.contains(OPENROUTER_MISSING_KEY), "{shown}");
    });
}

/// An error here would leave the input loop, so the second prompt is
/// refused, which keeps it in the composer.
#[test]
fn a_second_prompt_sent_while_the_key_is_loading_stays_in_the_composer() {
    with_freshly_bootstrapped_native_runtime(CredentialRead::Held, |runtime, holds| {
        submit_while_the_key_is_loading(runtime, holds, "first");

        assert_eq!(runtime.admit_submitted_text_prompt("second", &[]), Ok(false));

        let submission = runtime.submission.lock().unwrap();
        let waiting = submission.pending.as_ref().expect("the first prompt still waits");
        assert_eq!(waiting.draft.prompt, "first");
        drop(submission);
        let shown = shown_transcript(runtime);
        assert!(shown.contains("The provider key is still loading."), "{shown}");
    });
}

const SIGN_IN_TO_CONTINUE: &str = "sign in to let the interrupted response continue automatically";
const COULD_NOT_CONTINUE: &str =
    "the interrupted response could not continue automatically; it will try again on the next resume";

/// How often the transcript shows a notice. Counts entries, not drawn
/// text: until a frame is committed, a resumed transcript draws its replay alone.
fn notices(runtime: &NativeAppRuntimeComposition<'_>, notice: &str) -> usize {
    runtime
        .transcript
        .lock()
        .unwrap()
        .entries()
        .iter()
        .filter(|entry| {
            matches!(
                entry,
                trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. }
                    if body == notice
            )
        })
        .count()
}

/// Resumes, as launch does, a session saved with an interrupted response,
/// while the stored key is still being read.
fn resume_a_paused_session_while_the_key_is_loading(runtime: &NativeAppRuntimeComposition<'_>) {
    block_on(runtime.start_fresh_writable()).expect("a writable session starts");
    let mut checkpoint = paused_checkpoint(trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted);
    // The number this process would give its next prompt, as a fresh launch can.
    checkpoint.turn_id = runtime.tracer.next_turn().saturating_add(1);
    let paused = state_pausing_at(runtime, checkpoint);
    block_on(
        runtime
            .writable
            .lock()
            .unwrap()
            .as_mut()
            .expect("the runtime holds a writable session")
            .commit_state_replacement(paused, &runtime.session_host()),
    )
    .expect("the paused session saves");
    block_on(AppRuntimeComposition::finish_live_session_resume(runtime)).expect("the session resumes");
    runtime.collect_loop_facts().expect("the loop facts collect");

    assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
    assert_eq!(
        notices(runtime, SIGN_IN_TO_CONTINUE),
        0,
        "nothing to sign in to while the key is still being read"
    );
}

fn late_key() -> StartupCredentialOutcome {
    StartupCredentialOutcome {
        credential: Some(SelectedCredential::new(
            trogonai_harness_types::Credential::new("late-key").expect("a non-empty credential"),
            CredentialSource::AiGatewayApiKey,
        )),
        stored_key_status: StoredKeyReadStatus::NotAttempted,
    }
}

#[test]
fn a_response_resumed_while_the_key_is_loading_continues_with_the_loaded_key() {
    let outcome = late_key();
    let token = outcome.credential.as_ref().expect("the read finds a key").token.clone();
    with_freshly_bootstrapped_native_runtime_resolving_to(CredentialRead::Held, outcome, |runtime, holds| {
        resume_a_paused_session_while_the_key_is_loading(runtime);

        holds.credential.release();
        collect_loop_facts_until(runtime, "the interrupted response continues", |runtime| {
            runtime.worker.lock().unwrap().queued_prompt_count() == 1
        });
        runtime.collect_loop_facts().expect("the loop facts collect");

        let mut worker = runtime.worker.lock().unwrap();
        assert_eq!(worker.queued_prompt_count(), 1, "the response continues once");
        let queued = worker
            .try_take_next_prompt(&runtime.tracer)
            .expect("the interrupted response reaches the worker");
        drop(worker);
        assert_eq!(queued.prompt, "finish the migration");
        assert!(queued.recovery.is_some());
        assert_eq!(queued.route.authorization, token.into());
        assert_eq!(notices(runtime, SIGN_IN_TO_CONTINUE), 0);
    });
}

#[test]
fn a_response_resumed_while_the_key_is_loading_asks_for_sign_in_once_none_is_found() {
    with_freshly_bootstrapped_native_runtime(CredentialRead::Held, |runtime, holds| {
        resume_a_paused_session_while_the_key_is_loading(runtime);

        holds.credential.release();
        collect_loop_facts_until(runtime, "the key read finishes", |runtime| {
            !runtime.credential_resolution_pending()
        });

        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
        assert_eq!(notices(runtime, SIGN_IN_TO_CONTINUE), 1);
    });
}

#[test]
fn a_prompt_sent_while_a_resumed_response_waits_for_the_key_runs_after_it() {
    with_freshly_bootstrapped_native_runtime_resolving_to(CredentialRead::Held, late_key(), |runtime, holds| {
        resume_a_paused_session_while_the_key_is_loading(runtime);
        submit_while_the_key_is_loading(runtime, holds, "then push it");

        holds.credential.release();
        collect_loop_facts_until(runtime, "both are queued", |runtime| {
            runtime.worker.lock().unwrap().queued_prompt_count() == 2
        });

        let drafts = runtime.worker.lock().unwrap().queued_prompt_drafts();
        let prompts: Vec<_> = drafts.iter().map(|draft| draft.prompt.as_str()).collect();
        assert_eq!(prompts, ["finish the migration", "then push it"]);
        assert_ne!(drafts[0].turn_id, drafts[1].turn_id);
    });
}

#[test]
fn a_response_waiting_for_the_key_does_not_continue_in_the_session_that_replaces_its_own() {
    with_freshly_bootstrapped_native_runtime_resolving_to(CredentialRead::Held, late_key(), |runtime, holds| {
        resume_a_paused_session_while_the_key_is_loading(runtime);
        block_on(runtime.start_fresh_writable()).expect("a fresh session starts");

        holds.credential.release();
        collect_loop_facts_until(runtime, "the key read finishes", |runtime| {
            !runtime.credential_resolution_pending()
        });

        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
    });
}

#[test]
fn a_response_continues_once_when_a_later_resume_brings_its_own_key() {
    with_freshly_bootstrapped_native_runtime(CredentialRead::Held, |runtime, _holds| {
        resume_a_paused_session_while_the_key_is_loading(runtime);

        // What restoring the saved route does when the session's provider has its own key.
        let mut startup = StartupState::clone(&runtime.startup().expect("the runtime started"));
        startup.credential = late_key().credential;
        *runtime.startup.lock().unwrap() = Some(Arc::new(startup));
        let state = runtime
            .with_live_session(|writable| writable.state().clone())
            .expect("the runtime holds a writable session");
        runtime.continue_paused_recovery(&state);
        runtime.collect_loop_facts().expect("the loop facts collect");

        assert!(runtime.credential_resolution_pending(), "the first read still runs");
        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 1);
        assert_eq!(notices(runtime, COULD_NOT_CONTINUE), 0);
    });
}

/// Builds a committed-file edit turn whose after-content is small enough
/// to stay inline on its own, with no externalization pass needed, the
/// shape a small edit keeps from the moment it is committed.
fn inline_diff_turn(call_id: &str, byte: u8) -> (trogonai_harness_types::HistoryTurn, usize) {
    let len = 64;
    let after = String::from_utf8(vec![byte; len]).expect("ascii bytes are valid utf-8");
    let presentation = CommittedFilePresentation {
        review_lines: None,
        path: "src/small.rs".to_owned(),
        kind: CommittedFileKind::Edited,
        lines: vec![CommittedFileLine::addition(1, "changed")],
        stat: DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: Some(CommittedFileContent::inline("before")),
        after_content: Some(CommittedFileContent::inline(after)),
        lifecycle_id: Some(ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new(call_id).expect("a call id"),
        )),
    };
    let mut result = PersistedToolResult::new(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        PersistedToolStatus::Success,
        "edited".to_owned(),
    );
    result.memory = ToolResultMemory::inline(6, 6, false).committing(presentation);
    let call = ToolCall::local(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        r#"{"path":"src/small.rs"}"#.to_owned(),
    );
    let mut turn =
        trogonai_harness_types::AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("edit"), "done");
    turn.execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            vec![call],
            vec![result],
        ));
    (trogonai_harness_types::HistoryTurn::Assistant(Box::new(turn)), len)
}

/// An inline committed file never crosses the spill threshold, so its
/// full diff renders on resume with no expansion step at all.
#[test]
fn an_inline_committed_file_renders_its_full_diff_on_resume() {
    with_native_writable_tool_result_runtime(|runtime| {
        let (turn, len) = inline_diff_turn("inline-edit", b'n');

        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        state.history = trogonai_harness_session::DurableHistory::new(vec![turn.clone()]);

        block_on(native_worker::replay_saved_session(runtime, &state))
            .expect("an inline committed file never fails resume");

        let diff = resolve_diff_for_turn(runtime, &turn);
        let full = diff
            .and_then(|diff| diff.full)
            .expect("an inline snapshot renders its full diff with no expansion step");
        assert_eq!(
            full.content().iter().filter(|byte| **byte == b'n').count(),
            len,
            "the full diff carries every byte of the inline after-content"
        );
    });
}

/// A spilled snapshot whose artifact is missing or corrupt (never
/// written, or written under a digest that no longer matches) degrades
/// to the bounded preview that was captured beside the change, rather
/// than failing resume: the preview rows came from the presentation
/// itself, not from the artifact that could not be read back.
#[test]
fn a_missing_spilled_snapshot_degrades_to_preview_without_failing_resume() {
    with_native_writable_tool_result_runtime(|runtime| {
        let call_id = "missing-spill-edit";
        let never_written = CommittedFileContent::spilled(
            "diff-after-deadbeefdeadbeef.txt",
            32 * 1024,
            trogonai_harness_types::ContentHash::of(b"never actually written"),
            "preview still here",
        );
        let presentation = CommittedFilePresentation {
            review_lines: None,
            path: "src/large.rs".to_owned(),
            kind: CommittedFileKind::Edited,
            lines: vec![CommittedFileLine::addition(1, "changed")],
            stat: DiffStat {
                additions: 1,
                deletions: 0,
            },
            truncated: false,
            previous_content: Some(CommittedFileContent::inline("before")),
            after_content: Some(never_written),
            lifecycle_id: Some(ToolLifecycleId::new(
                TurnId::new(1),
                ToolCallId::new(call_id).expect("a call id"),
            )),
        };
        let mut result = PersistedToolResult::new(
            ToolCallId::new(call_id).expect("a call id"),
            ToolName::new("edit_file").expect("a tool name"),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        result.memory = ToolResultMemory::inline(6, 6, false).committing(presentation);
        let call = ToolCall::local(
            ToolCallId::new(call_id).expect("a call id"),
            ToolName::new("edit_file").expect("a tool name"),
            r#"{"path":"src/large.rs"}"#.to_owned(),
        );
        let mut turn =
            trogonai_harness_types::AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("edit"), "done");
        turn.execution
            .tool_steps
            .push(trogonai_harness_types::execution::ToolExecutionStep::new(
                vec![call],
                vec![result],
            ));
        let turn = trogonai_harness_types::HistoryTurn::Assistant(Box::new(turn));

        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        state.history = trogonai_harness_session::DurableHistory::new(vec![turn.clone()]);

        block_on(native_worker::replay_saved_session(runtime, &state))
            .expect("a missing or corrupt spilled artifact degrades gracefully; it must never fail resume");

        let diff = resolve_diff_for_turn(runtime, &turn).expect("a committed edit_file call still carries a diff");
        assert!(
            diff.full.is_none(),
            "an artifact that was never written cannot expand to a full diff"
        );
        assert!(
            !diff.preview.is_empty(),
            "the bounded preview captured beside the change keeps rendering regardless"
        );
    });
}

/// Builds an interrupted turn whose committed-file call finished before
/// the stop and whose after-content is large enough to spill, the shape
/// a turn takes when the model edits a file and the user then cancels
/// before the assistant finishes speaking.
fn interrupted_diff_spill_turn(call_id: &str, byte: u8) -> trogonai_harness_types::HistoryTurn {
    let after = String::from_utf8(vec![byte; 32 * 1024]).expect("ascii bytes are valid utf-8");
    let presentation = CommittedFilePresentation {
        review_lines: None,
        path: "src/large.rs".to_owned(),
        kind: CommittedFileKind::Edited,
        lines: vec![CommittedFileLine::addition(1, "changed")],
        stat: DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: Some(CommittedFileContent::inline("before")),
        after_content: Some(CommittedFileContent::inline(after)),
        lifecycle_id: Some(ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new(call_id).expect("a call id"),
        )),
    };
    let mut result = PersistedToolResult::new(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        PersistedToolStatus::Success,
        "edited".to_owned(),
    );
    result.memory = ToolResultMemory::inline(6, 6, false).committing(presentation);
    let call = ToolCall::local(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        r#"{"path":"src/large.rs"}"#.to_owned(),
    );
    let mut turn =
        trogonai_harness_types::InterruptedHistoryTurn::cancelled(trogonai_harness_types::UserTurn::new("edit"));
    turn.execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            vec![call],
            vec![result],
        ));
    trogonai_harness_types::HistoryTurn::Interrupted(Box::new(turn))
}

/// Re-resolves the diff for the one committed-file call in an interrupted
/// turn built by [`interrupted_diff_spill_turn`].
fn resolve_diff_for_interrupted_turn(
    runtime: &NativeAppRuntimeComposition<'_>,
    turn: &trogonai_harness_types::HistoryTurn,
) -> Option<trogonai_harness_text::diff::DiffEntryPayload> {
    let trogonai_harness_types::HistoryTurn::Interrupted(interrupted) = turn else {
        panic!("expected an interrupted turn carrying the committed-file call");
    };
    let step = &interrupted.execution.tool_steps[0];
    let call = &step.tool_calls[0];
    let result = &step.tool_results[0];
    let (handle, path) = {
        let mut writable = runtime.writable.lock().unwrap();
        let writable = writable.as_mut().expect("the runtime holds a writable session");
        let path = writable
            .child_capability()
            .expect("a child capability")
            .display_session_path()
            .to_owned();
        (Arc::clone(writable.store().handle()), path)
    };
    let mut artifacts = block_on(trogonai_harness_session::child_store::SessionChildCapability::init(
        handle,
        path,
        trogonai_harness_session::child_store::Mode::ReadOnly,
    ))
    .expect("a read-only capability over the same session");
    block_on(native_worker::resolve_committed_file_diff(&mut artifacts, call, result))
}

/// An interrupted turn's already-finished committed-file call still
/// expands its spilled snapshot to a full diff on resume: stopping the
/// turn must not downgrade a commit that already happened.
#[test]
fn an_interrupted_turn_with_a_spilled_commit_resolves_its_full_diff_on_resume() {
    with_native_writable_tool_result_runtime(|runtime| {
        let mut turn = interrupted_diff_spill_turn("interrupted-edit", b'x');
        spill_turn_for_resume(runtime, &mut turn);
        let trogonai_harness_types::HistoryTurn::Interrupted(interrupted) = &turn else {
            unreachable!("interrupted_diff_spill_turn always returns an interrupted turn")
        };
        let presentation = interrupted.execution.tool_steps[0].tool_results[0]
            .memory
            .committed_file()
            .expect("the committed file presentation survives externalization");
        assert!(
            presentation
                .after_content
                .as_ref()
                .and_then(trogonai_harness_types::CommittedFileContent::as_inline)
                .is_none(),
            "the after content must actually be spilled for this fixture to prove expansion"
        );

        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        state.history = trogonai_harness_session::DurableHistory::new(vec![turn.clone()]);

        block_on(native_worker::replay_saved_session(runtime, &state))
            .expect("an interrupted turn's spilled commit never fails resume");

        let diff = resolve_diff_for_interrupted_turn(runtime, &turn);
        let full = diff
            .and_then(|diff| diff.full)
            .expect("the interrupted turn's spill resolves to a full diff on resume");
        assert_eq!(
            full.content().iter().filter(|byte| **byte == b'x').count(),
            32 * 1024,
            "the expanded diff carries every byte of the resolved after-content"
        );
    });
}

/// A commit whose before-content and after-content are both large
/// enough to spill expands both sides to their full text on resume, not
/// just the after side: the before side holds the same bounded preview
/// and spilled-artifact shape, so it must be resolved the same way.
#[test]
fn a_spilled_before_and_after_snapshot_both_resolve_their_full_diffs_on_resume() {
    with_native_writable_tool_result_runtime(|runtime| {
        let call_id = "before-and-after-edit";
        let before = String::from_utf8(vec![b'b'; 32 * 1024]).expect("ascii bytes are valid utf-8");
        let after = String::from_utf8(vec![b'f'; 32 * 1024]).expect("ascii bytes are valid utf-8");
        let presentation = CommittedFilePresentation {
            review_lines: None,
            path: "src/large.rs".to_owned(),
            kind: CommittedFileKind::Edited,
            lines: vec![CommittedFileLine::addition(1, "changed")],
            stat: DiffStat {
                additions: 1,
                deletions: 0,
            },
            truncated: false,
            previous_content: Some(CommittedFileContent::inline(before)),
            after_content: Some(CommittedFileContent::inline(after)),
            lifecycle_id: Some(ToolLifecycleId::new(
                TurnId::new(1),
                ToolCallId::new(call_id).expect("a call id"),
            )),
        };
        let mut result = PersistedToolResult::new(
            ToolCallId::new(call_id).expect("a call id"),
            ToolName::new("edit_file").expect("a tool name"),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        result.memory = ToolResultMemory::inline(6, 6, false).committing(presentation);
        let call = ToolCall::local(
            ToolCallId::new(call_id).expect("a call id"),
            ToolName::new("edit_file").expect("a tool name"),
            r#"{"path":"src/large.rs"}"#.to_owned(),
        );
        let mut turn =
            trogonai_harness_types::AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("edit"), "done");
        turn.execution
            .tool_steps
            .push(trogonai_harness_types::execution::ToolExecutionStep::new(
                vec![call],
                vec![result],
            ));
        let mut turn = trogonai_harness_types::HistoryTurn::Assistant(Box::new(turn));
        spill_turn_for_resume(runtime, &mut turn);
        let trogonai_harness_types::HistoryTurn::Assistant(assistant) = &turn else {
            unreachable!("just constructed as an assistant turn")
        };
        let presentation = assistant.execution.tool_steps[0].tool_results[0]
            .memory
            .committed_file()
            .expect("the committed file presentation survives externalization");
        assert!(
            presentation
                .previous_content
                .as_ref()
                .and_then(CommittedFileContent::as_inline)
                .is_none(),
            "the before content must actually be spilled for this test to prove expansion"
        );
        assert!(
            presentation
                .after_content
                .as_ref()
                .and_then(CommittedFileContent::as_inline)
                .is_none(),
            "the after content must actually be spilled for this test to prove expansion"
        );

        let mut state = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("the runtime holds a writable session")
            .state()
            .clone();
        state.history = trogonai_harness_session::DurableHistory::new(vec![turn.clone()]);

        block_on(native_worker::replay_saved_session(runtime, &state))
            .expect("a commit spilled on both sides never fails resume");

        let diff = resolve_diff_for_turn(runtime, &turn);
        let full = diff
            .and_then(|diff| diff.full)
            .expect("both sides resolve to a full diff on resume");
        let content = full.content();
        assert_eq!(
            content.iter().filter(|byte| **byte == b'b').count(),
            32 * 1024,
            "the full diff carries every byte of the resolved before-content"
        );
        assert_eq!(
            content.iter().filter(|byte| **byte == b'f').count(),
            32 * 1024,
            "the full diff carries every byte of the resolved after-content"
        );
    });
}

/// The footer settings menu, reached through a real [`App`] rather than
/// the [`trogonai_harness_core::app::AppRuntimeComposition`] test double, opens on the
/// full catalog, moves its selection, and closes.
#[test]
fn the_settings_menu_opens_moves_and_closes_through_a_real_app() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    app.open_settings_menu("").expect("opening the settings menu succeeds");
    {
        let menu = runtime.settings_menu.lock().unwrap();
        assert!(menu.is_open(), "the menu must be open after open_settings_menu");
        assert_eq!(menu.category(), trogonai_harness_config::catalog::Category::All);
        assert_eq!(menu.selected_index(), 0);
    }

    let moved = app.move_settings_menu(trogonai_harness_types::MenuStep::Next);
    assert!(moved, "the full catalog has more than one setting to move to");
    {
        let menu = runtime.settings_menu.lock().unwrap();
        assert_eq!(
            menu.selected_index(),
            1,
            "moving next from the first row selects the second"
        );
    }

    app.close_settings_menu();
    {
        let menu = runtime.settings_menu.lock().unwrap();
        assert!(!menu.is_open(), "the menu must be closed after close_settings_menu");
    }
}

/// The footer statusline menu, reached through a real [`App`] rather than
/// the [`trogonai_harness_core::app::AppRuntimeComposition`] test double, opens on its
/// full catalog of status-line parts, moves its selection, and closes.
#[test]
fn the_statusline_menu_opens_moves_and_closes_through_a_real_app() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    app.open_statusline_menu()
        .expect("opening the statusline menu succeeds");
    {
        let menu = runtime.statusline_menu.lock().unwrap();
        assert!(menu.is_open(), "the menu must be open after open_statusline_menu");
        assert_eq!(menu.selected_index(), Some(0));
    }

    let moved = app.move_statusline_menu(trogonai_harness_types::MenuStep::Next);
    assert!(moved, "the statusline catalog has more than one part to move to");
    {
        let menu = runtime.statusline_menu.lock().unwrap();
        assert_eq!(
            menu.selected_index(),
            Some(1),
            "moving next from the first row selects the second"
        );
    }

    app.close_statusline_menu();
    {
        let menu = runtime.statusline_menu.lock().unwrap();
        assert!(!menu.is_open(), "the menu must be closed after close_statusline_menu");
    }
}

/// The help menu is opened first so the setup makes the wrong answer (two footer menus
/// stacked at once) impossible to miss rather than asserting it after the fact.
#[test]
fn a_bare_statusline_command_opens_the_menu_through_a_real_app() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    app.open_help_menu().expect("opening the help menu succeeds");
    {
        let menu = runtime.help_menu.lock().unwrap();
        assert!(menu.is_active(), "setup must leave the help menu open");
    }

    block_on(app.handle_command("/statusline")).expect("a bare /statusline command succeeds");
    {
        let statusline = runtime.statusline_menu.lock().unwrap();
        assert!(
            statusline.is_open(),
            "a bare /statusline must open the menu rather than report a usage error"
        );
        let help = runtime.help_menu.lock().unwrap();
        assert!(
            !help.is_active(),
            "opening the statusline menu must close whatever other footer menu was open"
        );
    }
}

/// `/login` opens the Connections picker over the composer, and the
/// picker then owns the arrows and Enter instead of the draft.
#[test]
fn a_composer_typed_login_command_signs_in_through_the_footer_picker() {
    let token_gate = TokenGate::closed();
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let interactive_files = MemoryFileSystem::new().with_directory("/home/test/.trogonai-agent");
    let files_snapshot = interactive_files.clone();
    let trace_log_path = Path::new("/home/test/.trogonai-agent/trace.log");
    let trace_log_bytes = b"first traced line\nsecond traced line\n".to_vec();
    block_on(files_snapshot.write(trace_log_path, &trace_log_bytes))
        .expect("the fixture can seed a trace log file before routing /trace");
    let shutdown_reports = crate::shutdown_report::ShutdownReportStore::new(home.clone());
    block_on(shutdown_reports.record(&trace_report::encode_last_shutdown_report(
        1_700_000_000_000,
        42,
        &[ShutdownStage {
            name: "shutdown_complete",
            step_ms: 42,
            total_ms: 42,
        }],
    )))
    .expect("the fixture can seed the previous exit's shutdown report");
    let clipboard = RecordingClipboard::default();
    let url_opener = Arc::new(RecordingUrlOpener::new(trogonai_harness_host::LaunchOutcome::Opened));
    let mcp_commands = McpCommands::new(Arc::new(interactive_files.clone()));
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
        auth_home: Some(home.clone()),
        auth_secrets: Arc::new(NoSecretStore),
        auth_transport: Arc::new(DeviceFlowIssuer {
            issuer: "http://localhost:43123".to_owned(),
            token_gate: Some(Arc::clone(&token_gate)),
        }),
        auth_loopback: Arc::new(
            trogonai_harness_host::memory::ScriptedLoopback::on_port(1455)
                .refusing(trogonai_harness_host::LoopbackError::TimedOut),
        ),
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
        environment: Arc::new(
            trogonai_harness_host::MapEnvironment::new()
                .with("HOME", "/home/test")
                .with(trogonai_harness_auth::E2E_ISSUER_VARIABLE, "http://localhost:43123")
                .with("TROGONAI_AGENT_NO_OPEN_BROWSER", "1"),
        ),
        host: trogonai_harness_host::memory::memory_host(interactive_files.clone()),
        files: Arc::new(interactive_files),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        tracer: Arc::new(Tracer::new(clock.clone()).with_log_path(trace_log_path)),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let mut app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    for byte in b"/login\r" {
        app.loop_handle_byte(*byte)
            .expect("a composer-typed /login command routes");
        app.loop_collect_facts()
            .expect("the application services typed input through its ordinary fact pass");
    }
    clock.advance(trogonai_harness_tui::cursor_probe::RESPONSE_IDLE_TIMEOUT + Duration::from_millis(1));
    app.loop_collect_facts()
        .expect("the absent terminal CPR response times out and replays retained input");

    let selected = || {
        runtime
            .auth_picker
            .lock()
            .expect("auth picker lock")
            .view()
            .selected_choice
    };
    assert!(runtime.auth_picker_active(), "/login must open the credential picker");
    assert_eq!(
        selected(),
        Some(trogonai_harness_auth::Choice::Action(
            trogonai_harness_auth::AcquisitionAction::Login
        ))
    );

    for byte in b"\x1b[B" {
        app.loop_handle_byte(*byte).expect("the arrow routes");
    }
    app.loop_collect_facts().expect("the arrow is serviced");
    assert_eq!(
        selected(),
        Some(trogonai_harness_auth::Choice::Action(
            trogonai_harness_auth::AcquisitionAction::ChatgptLogin
        )),
        "Down must move the picker's selection instead of the composer"
    );

    for byte in b"\x1b[A" {
        app.loop_handle_byte(*byte).expect("the arrow routes");
    }
    app.loop_handle_byte(b'\r').expect("Enter applies the selected sign-in");
    let picker_stage = || runtime.auth_picker.lock().expect("auth picker lock").view().stage;
    let sign_in_state = || {
        runtime
            .auth_picker
            .lock()
            .expect("auth picker lock")
            .view()
            .sign_in
            .state()
    };
    let await_login_event = || {
        runtime
            .auth_picker
            .lock()
            .expect("auth picker lock")
            .login
            .as_ref()
            .expect("a sign-in is pending")
            .await_event();
    };
    let screen_text = || {
        runtime
            .transcript
            .lock()
            .expect("transcript lock")
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. } => {
                    Some(body.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(
        picker_stage(),
        trogonai_harness_auth::PickerStage::SignIn,
        "choosing Sign in with Vercel must show the sign-in screen"
    );
    assert_eq!(
        sign_in_state(),
        trogonai_harness_auth::SignInState::Idle,
        "the screen opens before the issuer has been asked for a code"
    );
    assert!(
        url_opener.asked().is_empty(),
        "TROGONAI_AGENT_NO_OPEN_BROWSER keeps the browser closed until it is asked for"
    );

    block_on(runtime.native_open_login_picker()).expect("/login while signing in succeeds");
    assert_eq!(
        picker_stage(),
        trogonai_harness_auth::PickerStage::SignIn,
        "/login during a sign-in reopens its screen instead of replacing it"
    );

    await_login_event();
    app.loop_collect_facts().expect("the prepared code is serviced");
    assert!(
        runtime
            .auth_picker
            .lock()
            .expect("auth picker lock")
            .picker
            .sign_in_browser_url()
            .is_some(),
        "the prepared code gives the screen an address to open"
    );

    {
        let picker = runtime.auth_picker.lock().expect("picker lock");
        let view = picker.view();
        let row = trogonai_harness_render::picker_presentation::compose_auth_picker_row(
            &RenderTheme::default(),
            &view,
            2,
            7,
            80,
        );
        assert!(row.contains("Authorize with Vercel"));
        assert!(row.contains("\x1b]8;;http://localhost:43123/activate\x1b\\"));
        assert_eq!(view.sign_in.user_code(), "ABCD-EFGH");
    }

    app.loop_handle_byte(b'\r').expect("Enter on the sign-in screen routes");
    assert_eq!(
        url_opener.asked(),
        vec!["http://localhost:43123/activate".to_owned()],
        "Enter on the sign-in screen opens the verification page"
    );

    runtime.back_auth_picker();
    assert!(
        !runtime.auth_picker_active(),
        "backing out of the sign-in screen closes the picker"
    );
    token_gate.open();
    await_login_event();
    loop {
        runtime.poll_native_login();
        if runtime.auth_picker.lock().expect("auth picker lock").login.is_none() {
            break;
        }
        await_login_event();
    }
    assert!(
        !screen_text().contains("sign-in failed"),
        "cancelling a sign-in is not reported as a failure"
    );

    block_on(runtime.native_open_login_picker()).expect("the picker reopens");
    app.loop_handle_byte(b'\r')
        .expect("choosing Sign in with Vercel routes");
    await_login_event();
    await_login_event();
    app.loop_collect_facts().expect("the finished sign-in is serviced");
    assert!(!runtime.auth_picker_active(), "a finished sign-in releases the picker");
    assert!(runtime.auth_picker.lock().expect("auth picker lock").login.is_none());
    assert!(screen_text().contains("Signed in to Vercel."));
    runtime
        .auth_picker
        .lock()
        .expect("auth picker lock")
        .inventory
        .as_ref()
        .expect("a successful sign-in refreshes the credential list")
        .await_outcome();
    runtime.poll_native_login();
    assert!(
        runtime
            .auth_picker
            .lock()
            .expect("auth picker lock")
            .view()
            .available_sources
            .contains(trogonai_harness_types::config::CredentialSource::TrogonaiLogin),
        "the Connections rows learn about the session that was just written"
    );

    block_on(runtime.native_open_login_picker()).expect("the picker reopens");
    for byte in b"\x1b[B\r" {
        app.loop_handle_byte(*byte).expect("choosing Sign in with Codex routes");
    }
    assert_eq!(picker_stage(), trogonai_harness_auth::PickerStage::SignIn);
    assert_eq!(
        runtime
            .auth_picker
            .lock()
            .expect("auth picker lock")
            .view()
            .sign_in
            .provider_label(),
        "Codex"
    );
    await_login_event();
    await_login_event();
    app.loop_collect_facts().expect("the Codex outcome is serviced");
    let screen = screen_text();
    assert!(screen.contains("Codex sign-in expired."));
    assert!(screen.contains("Authorize with Codex"));
    assert!(screen.contains("\x1b]8;;"));
    assert!(
        !runtime.auth_picker_active(),
        "a finished Codex sign-in releases the picker"
    );
    assert_eq!(
        url_opener.asked().len(),
        1,
        "TROGONAI_AGENT_NO_OPEN_BROWSER keeps the Codex authorization page closed"
    );
}

#[test]
fn the_setup_hub_points_codex_and_grok_users_at_login_instead_of_the_shell() {
    let notice = setup_hub_notice();
    assert!(notice.body.contains("Codex or Grok with /login"));
    assert!(!notice.body.contains("trogonai-agent login"));
}

#[test]
fn subscription_sign_in_failures_keep_the_current_credential_message() {
    let notice = |provider, outcome| {
        let notice = subscription_login_notice(provider, outcome);
        (notice.tone, notice.body)
    };
    assert_eq!(
        notice(ProviderId::Codex, Err(ProviderLoginFailure::AuthorizationDenied)),
        (
            trogonai_harness_types::NoticeTone::Error,
            "Codex sign-in was denied. The current credential is unchanged.".to_owned()
        )
    );
    assert_eq!(
        notice(ProviderId::Grok, Err(ProviderLoginFailure::AuthorizationExpired)),
        (
            trogonai_harness_types::NoticeTone::Warning,
            "Grok sign-in expired. The current credential is unchanged; run /login to try again.".to_owned()
        )
    );
    assert_eq!(
        notice(ProviderId::Grok, Err(ProviderLoginFailure::Failed)),
        (
            trogonai_harness_types::NoticeTone::Error,
            "Grok sign-in failed. The current credential is unchanged.".to_owned()
        )
    );
    assert_eq!(
        notice(ProviderId::Codex, Ok(())),
        (
            trogonai_harness_types::NoticeTone::Neutral,
            "Signed in with Codex.".to_owned()
        )
    );
}

/// A `/trace` command typed into the composer reaches
/// `finish_trace`'s real file write and clipboard copy through the
/// production classification layer, not through `App::handle_command`
/// called directly the way its sibling `_through_a_real_app` tests do.
/// Feeding raw bytes through `app.loop_handle_byte`
/// (`trogonai_harness_core::app::App::loop_handle_byte`) is the same technique
/// `enter_routes_text_and_slash_through_the_submission_transaction`
/// (`crates/harness/trogonai-harness-core/src/app.rs`) uses to prove routing happens;
/// this test reuses it over the real `NativeAppRuntimeComposition`
/// fixture instead of that test's fake `Providers` runtime, so it is
/// the real `finish_trace` that runs, not a logged event. `App::submit`,
/// the private method `loop_handle_byte` reaches, hardcodes the real
/// `trogonai_harness_commands::SLASH_REGISTRY`, so this cannot silently pass against
/// an empty or hand-built registry the way a direct
/// `classify_submission` unit test could.
///
/// This is not redundant with the `/trace` coverage at line 12339,
/// which drives `handle_command` from a bare test body under a single
/// `block_on`: the composer path reaches `handle_command` already
/// inside a `block_on` from `NativeSubmitHandler::submit_slash_command`
/// (`crates/harness/trogonai-harness-core/src/app.rs`), so this test exercises a nesting
/// depth that calling `handle_command` directly cannot produce.
///
/// This is the shipped composer-side entry point a slash-command test
/// has to use: headless `ask --json`
/// (`run_with_deps`) never calls `classify_submission` at all, so a
/// slash command has no reachable production entry there, only here.
///
/// Counterfactual: reverting `NativeCommandHandlers::create_trace`
/// (this file) from `self.defer(NativeDeferredCommand::Trace)` back to
/// a bare `Ok(())` leaves routing itself intact -- `loop_handle_byte`
/// still returns `Ok(())` and nothing panics -- but `finish_trace`
/// never runs, so neither the written `trace.md` nor the clipboard
/// copy this test asserts would exist, and both assertions below go
/// red.
#[test]
fn a_composer_typed_trace_command_writes_the_report_through_the_real_router() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let interactive_files = MemoryFileSystem::new().with_directory("/home/test/.trogonai-agent");
    let files_snapshot = interactive_files.clone();
    let trace_log_path = Path::new("/home/test/.trogonai-agent/trace.log");
    let trace_log_bytes = b"first traced line\nsecond traced line\n".to_vec();
    block_on(files_snapshot.write(trace_log_path, &trace_log_bytes))
        .expect("the fixture can seed a trace log file before routing /trace");
    let shutdown_reports = crate::shutdown_report::ShutdownReportStore::new(home.clone());
    block_on(shutdown_reports.record(&trace_report::encode_last_shutdown_report(
        1_700_000_000_000,
        42,
        &[ShutdownStage {
            name: "shutdown_complete",
            step_ms: 42,
            total_ms: 42,
        }],
    )))
    .expect("the fixture can seed the previous exit's shutdown report");
    let clipboard = RecordingClipboard::default();
    let url_opener = Arc::new(RecordingUrlOpener::new(trogonai_harness_host::LaunchOutcome::Opened));
    let mcp_commands = McpCommands::new(Arc::new(interactive_files.clone()));
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
        auth_home: Some(home.clone()),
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
        environment: Arc::new(trogonai_harness_host::MapEnvironment::new().with("HOME", "/home/test")),
        host: trogonai_harness_host::memory::memory_host(interactive_files.clone()),
        files: Arc::new(interactive_files),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        tracer: Arc::new(Tracer::new(clock.clone()).with_log_path(trace_log_path)),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    // Seeds one failed tool call and one failed network call into the
    // same diagnostics journal `finish_trace` reads, so the composer-driven
    // report below exercises the Problems section's real filtering
    // (`outcome != succeeded`, `failure().is_some()`) rather than only
    // its empty-state fallback.
    let failed_tool_call = trogonai_harness_tooling::trace::TracedToolCall::finished(
        trogonai_harness_types::ToolCallId::new("call-failed").expect("a call id"),
        &trogonai_harness_types::ToolName::new("grep_files").expect("a tool name"),
        clock.now(),
        std::time::Duration::from_millis(5),
        trogonai_harness_tooling::trace::ToolCallOutcome::ToolFailed,
        "{}",
        "boom",
    );
    let failed_network_call = trogonai_harness_gateway::trace::TracedNetworkCall::new(
        trogonai_harness_gateway::trace::NetworkCallKind::Gateway,
        clock.now(),
        std::time::Duration::from_millis(9),
    )
    .failing("connection reset");
    {
        let mut diagnostics = runtime.diagnostics.lock();
        diagnostics.record_tool_call(failed_tool_call.clone());
        diagnostics.record_network_call(failed_network_call.clone());
    }

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let mut app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    for byte in b"/trace\r" {
        app.loop_handle_byte(*byte)
            .expect("a composer-typed /trace command routes");
        app.loop_collect_facts()
            .expect("the application services typed input through its ordinary fact pass");
    }
    clock.advance(trogonai_harness_tui::cursor_probe::RESPONSE_IDLE_TIMEOUT + Duration::from_millis(1));
    app.loop_collect_facts()
        .expect("the absent terminal CPR response times out and replays retained input");

    let written = block_on(files_snapshot.read(Path::new("/home/test/.trogonai-agent/diagnostics/trace.md"))).expect(
        "finish_trace must write trace.md under the profile diagnostics directory when \
                 HOME is set, reached only by routing the real /trace command through the real \
                 router, not by calling build_trace_report directly",
    );
    assert!(
        !written.is_empty(),
        "the written trace report must carry the report body finish_trace built"
    );

    let copied = clipboard.0.lock().unwrap();
    assert_eq!(
        copied.as_slice(),
        [String::from_utf8(written.clone()).expect("the trace report is utf8")],
        "finish_trace must also copy the same report text to the clipboard"
    );
    drop(copied);

    // Parsed-field assertions below: each checks a field finish_trace
    // now populates for real, read out of the composer-produced report
    // by name rather than by `.contains()` substring, so a field that
    // silently reverted to a placeholder or went missing fails here
    // even if some other text on the page happens to match.
    let report = String::from_utf8(written).expect("the trace report is utf8");
    let field_line = |key: &str| -> String {
        let prefix = format!("{key}: ");
        report
            .lines()
            .find_map(|line| line.strip_prefix(prefix.as_str()))
            .unwrap_or_else(|| panic!("trace report must have a `{key}:` summary line, got:\n{report}"))
            .to_owned()
    };
    let named_section = |name: &str| -> String {
        let header = format!("\n## {name}\n");
        let start = report
            .find(&header)
            .unwrap_or_else(|| panic!("trace report must have a `## {name}` section, got:\n{report}"))
            + header.len();
        let rest = &report[start..];
        let end = rest.find("\n## ").unwrap_or(rest.len());
        rest[..end].to_owned()
    };

    // The header's revision was a hardcoded `""` until this row's fix, so this line read `version: 0.0.1 ()` whatever the binary was built from.
    //
    // The non-emptiness assertion below is the half that holds the fix
    // closed, and it only holds because `trogonai-harness-upgrade` stamps the checkout commit
    // into the build: equality against `BUILD_REVISION` alone would pass just as
    // readily against a production `""`, since both sides read the same
    // empty constant on a build nothing stamped. Checked by running it:
    // reverting `revision:` at this crate's `TraceSummary` back to `""`
    // turns this red with a left side of `0.0.1 ()` against a right
    // side naming the commit the build was stamped from.
    assert_eq!(
        field_line("version"),
        format!(
            "{} ({})",
            env!("CARGO_PKG_VERSION"),
            trogonai_harness_core::app::App::BUILD_REVISION
        ),
        "the report header must print the revision this build was stamped with"
    );
    assert!(
        !trogonai_harness_core::app::App::BUILD_REVISION.is_empty(),
        "a build with no revision stamp renders the assertion above vacuous, \
             because production and expectation would read the same empty constant"
    );

    assert_eq!(
        field_line("platform"),
        format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
        "the platform summary line must include both `{{os}}/{{arch}}`, not just the bare OS"
    );

    assert_eq!(
        named_section("Runtime Context"),
        "TERM: (unset)\nTERM_PROGRAM: (unset)\nLANG: (unset)\n\
             terminal_hosts: tmux=false cmux=false\nmcp_servers: runtime not loaded\n",
        "the runtime context section must report the real env lookups and MCP runtime \
             state this fixture set up, not stay empty"
    );

    assert_eq!(
        named_section("Transcript Timeline"),
        "(empty after filtering)\n",
        "the transcript timeline section must run the real transcript through the \
             timeline helpers (yielding the helpers' own empty-after-filtering text for this \
             fixture's empty transcript) rather than stay unpopulated"
    );

    assert_eq!(
        named_section("Permissions"),
        "permission grants: none\n",
        "the permissions section must read the real session permission state (empty for \
             this fixture's fresh session, which never confirmed a rule) rather than stay \
             unpopulated"
    );

    let current_state = named_section("Current State");
    assert!(
        current_state.starts_with("session_id: (none)\npid: "),
        "the current state section must report the fixture's unopened session and a real \
             process id, got:\n{current_state}"
    );
    let pid_line = current_state
        .lines()
        .find_map(|line| line.strip_prefix("pid: "))
        .expect("a pid: line");
    assert!(
        pid_line.parse::<u32>().is_ok(),
        "the pid line must carry a real `std::process::id()` value, got {pid_line:?}"
    );
    assert!(
        current_state.contains("worker: processing=false queued=0 cancel=false\n"),
        "the current state section must read the real worker snapshot for this fixture's \
             idle worker, got:\n{current_state}"
    );
    assert!(
        current_state.contains("debug_env: TROGONAI_AGENT_TRACE=on\n"),
        "the current state section must report the tracer this fixture configured with a \
             log path, got:\n{current_state}"
    );
    assert!(
        current_state.contains(&format!("trace_log: {}\n", trace_log_path.display())),
        "the current state section must report the tracer's real log path, got:\n{current_state}"
    );
    assert!(
        current_state.contains("terminal: 80 cols x 24 rows\n"),
        "the current state section must read the fixture's real terminal window size, \
             got:\n{current_state}"
    );
    assert!(
        current_state.contains("stream: active=false chunks=0 reads=0 lists=0 writes=0 edits=0 commands=0 subagents=0"),
        "the current state section must read the real stream state for this fixture's \
             untouched stream, got:\n{current_state}"
    );

    assert_eq!(
        named_section("Session Title"),
        "title: (none)\ngeneration: no title-generation-attempt diagnostics are kept by \
             the live runtime\n",
        "the session title section must read the real cached-title state (unset for this \
             fixture's fresh session) and state the generation-diagnostics gap rather than stay \
             unpopulated"
    );

    let problems = named_section("Problems");
    assert_eq!(
        problems,
        format!(
            "- network {}- tool {}",
            trace_report::write_network_call_compact(&failed_network_call),
            trace_report::write_tool_call_compact(&failed_tool_call),
        ),
        "the problems section must report the real failed tool call and failed network \
             call this fixture recorded, not stay empty or fall back to the healthy-report \
             line, got:\n{problems}"
    );
    assert!(
        problems.contains("outcome=tool_failed") && problems.contains("err=connection reset"),
        "the problems section's tool and network lines must carry this fixture's real \
             outcome and failure text, not placeholders, got:\n{problems}"
    );

    assert_eq!(
        named_section("Trace Tail"),
        format!(
            "path={} last_bytes={}\nonly obvious secrets masked\n\
                 first traced line\nsecond traced line\n",
            trace_log_path.display(),
            trace_log_bytes.len(),
        ),
        "the trace tail section must read back the real log bytes this fixture seeded at \
             the tracer's own log path, not stay absent"
    );

    let last_shutdown = named_section("Last Shutdown");
    assert!(
        last_shutdown.starts_with("total_ms=42 recorded=") && last_shutdown.contains("- shutdown_complete step_ms=42"),
        "the last shutdown section must render the previous exit's persisted report, \
             got:\n{last_shutdown}"
    );

    assert_eq!(
        named_section("Renderer State"),
        "layout: cols=80 rows=24 content_bottom=20 divider_top=21 input_row=22\ncursor: row=1 col=1 viewport_top=1 owned_top=1 last_visible_top=1 last_start_line=0 partial_skip=0\ntranscript: bytes=0 entries=0 last_rendered_cols=80 dirty=false has_painted=false commit_state=invalid committed_start_line=0 pending_compact=false\nprojection: visual_offset=0 layout_id=0 remaining_inline_rows=0 remaining_unplanned_scroll_rows=0 recovery=false catchup=false\nreplaceable: active=false row=1 start=0\nshadow_grid: cols=80 rows=24 cursor=1,1 visible=true sync_active=false\nshadow_grid_visible_rows:\n  (empty)\n",
        "the renderer state section must read the real transcript runtime and the real \
             shadow grid this fixture's 80x24 window produced, not stay unpopulated"
    );

    // Those numbers are the fixture's own 80x24 window resolved through
    // `Layout::from_size`, which is already more than a blank form could
    // produce. Rendering a second report after a real resize is what
    // makes that conclusive: every geometry number below has to move
    // with the runtime, and a section wired to a constant cannot.
    block_on(shutdown_reports.record(&" ".repeat(trace_report::LAST_SHUTDOWN_REPORT_MAX_BYTES + 1)))
        .expect("the fixture can replace the report with one past the read bound");
    runtime
        .configure_frame_geometry(30, 100)
        .expect("30x100 is a valid layout");
    for byte in b"/trace\r" {
        app.loop_handle_byte(*byte)
            .expect("a second composer-typed /trace command routes");
    }
    let resized = String::from_utf8(
        block_on(files_snapshot.read(Path::new("/home/test/.trogonai-agent/diagnostics/trace.md")))
            .expect("the second /trace rewrites trace.md"),
    )
    .expect("the trace report is utf8");
    let resized_section = {
        let header = "\n## Renderer State\n";
        let start = resized
            .find(header)
            .expect("the second report also has a Renderer State section")
            + header.len();
        let rest = &resized[start..];
        let end = rest.find("\n## ").unwrap_or(rest.len());
        rest[..end].to_owned()
    };
    assert_eq!(
        resized_section,
        "layout: cols=100 rows=30 content_bottom=26 divider_top=27 input_row=28\ncursor: row=1 col=1 viewport_top=1 owned_top=1 last_visible_top=1 last_start_line=0 partial_skip=0\ntranscript: bytes=102 entries=1 last_rendered_cols=80 dirty=true has_painted=false commit_state=invalid committed_start_line=0 pending_compact=false\nprojection: visual_offset=0 layout_id=0 remaining_inline_rows=0 remaining_unplanned_scroll_rows=0 recovery=false catchup=false\nreplaceable: active=false row=1 start=0\nshadow_grid: cols=100 rows=30 cursor=1,1 visible=true sync_active=false\nshadow_grid_visible_rows:\n  (empty)\n",
        "every geometry number in the renderer state section must follow the real resize, \
             and the transcript line must carry the entry the first /trace itself published"
    );
    assert!(
        resized.contains("\n## Last Shutdown\n(none recorded)\n"),
        "a shutdown report past the read bound must not be taken in, got:\n{resized}"
    );

    app.complete_shutdown();
    let recorded = block_on(shutdown_reports.previous())
        .expect("an interactive exit records its shutdown report for the next /trace");
    let section = trace_report::write_last_shutdown_section(Some(recorded.as_str()));
    assert!(
        section.contains("- cancel_active_turn step_ms="),
        "the next /trace must be able to render what this exit recorded, got:\n{section}"
    );
}

fn offline_usage_dashboard(
    clock: &Arc<FixedClock>,
    timer: &Arc<FixedTimer>,
) -> trogonai_harness_usage::dashboard::Dashboard {
    trogonai_harness_usage::dashboard::Dashboard::new(trogonai_harness_usage::dashboard::Host {
        transport: Arc::new(trogonai_harness_host::memory::OfflineTransport),
        clock: clock.clone(),
        timer: timer.clone(),
        home: None,
        origins: trogonai_harness_usage::fetch::Origins::production(),
        local: None,
    })
}

/// A bare `/usage` opens the dashboard menu in place of whatever footer
/// menu was open, and with no sign-in it shows why there is nothing to
/// fetch rather than failing the command. Esc closes it and leaves the
/// dashboard closed too.
#[test]
fn a_bare_usage_command_opens_the_menu_through_a_real_app() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        usage_dashboard: Some(offline_usage_dashboard(&clock, &timer)),
        skills: std::sync::Mutex::new(trogonai_harness_skills::runtime::SkillRuntime::new()),
        settings_store: None,
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    app.open_help_menu().expect("opening the help menu succeeds");
    {
        let menu = runtime.help_menu.lock().unwrap();
        assert!(menu.is_active(), "setup must leave the help menu open");
    }

    block_on(app.handle_command("/usage")).expect("a bare /usage command succeeds");
    {
        let usage = runtime.usage_menu.lock().unwrap();
        assert!(
            usage.active,
            "a bare /usage must open the menu rather than report a usage error"
        );
        assert_eq!(
            usage.snapshot.as_ref().map(|snapshot| snapshot.status),
            Some(trogonai_harness_usage::dashboard::Status::Unavailable(
                trogonai_harness_usage::credential::Unavailable::NoGatewaySignIn
            )),
            "with no sign-in the menu says why there is nothing to fetch"
        );
        let help = runtime.help_menu.lock().unwrap();
        assert!(
            !help.is_active(),
            "opening the usage menu must close whatever other footer menu was open"
        );
    }

    trogonai_harness_core::app::AppRuntimeComposition::back_usage_menu(&runtime);
    assert!(
        !runtime.usage_menu.lock().unwrap().active,
        "Esc on the overview closes /usage"
    );
}

/// While `/usage` is open the loop redraws it when the minute turns, so
/// "updated 2m ago" and today stay true. Counterfactual: drop the
/// `poll_usage_dashboard` call from `collect_loop_facts` and the shown
/// snapshot keeps the minute it opened on.
#[test]
fn an_open_usage_menu_redraws_when_the_minute_turns() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();

    let session = SessionRuntime::new(8);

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
        session: Arc::new(Mutex::new(session)),
        session_persistence: Arc::new({
            let mut persistence = SessionPersistence::default();
            persistence.install_store(session_store.clone());
            Mutex::new(persistence)
        }),
        session_store,
        session_catalog_warmup: Mutex::new(None),
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        usage_dashboard: Some(offline_usage_dashboard(&clock, &timer)),
        skills: std::sync::Mutex::new(trogonai_harness_skills::runtime::SkillRuntime::new()),
        settings_store: None,
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        environment: Arc::new(trogonai_harness_host::MapEnvironment::new().with("HOME", "/home/test")),
        host: trogonai_harness_host::memory::memory_host(interactive_files.clone()),
        files: Arc::new(interactive_files),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    block_on(app.handle_command("/usage")).expect("a bare /usage command succeeds");
    let shown_at = |runtime: &NativeAppRuntimeComposition<'_>| {
        runtime
            .usage_menu
            .lock()
            .unwrap()
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.now)
    };
    let opened_at = shown_at(&runtime).expect("/usage shows a snapshot at once");

    clock.advance(std::time::Duration::from_secs(60));
    runtime.collect_loop_facts().expect("collect_loop_facts must not fail");

    assert_eq!(
        shown_at(&runtime),
        Some(UnixMillis::new(opened_at.as_millis() + 60_000)),
        "the minute turning while /usage is open redraws it at the new time"
    );
}

/// The help menu is opened first so the setup makes the wrong answer (two footer menus
/// stacked at once) impossible to miss rather than asserting it after the fact.
#[test]
fn a_bare_workspace_command_opens_the_menu_through_a_real_app() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    app.open_help_menu().expect("opening the help menu succeeds");
    {
        let menu = runtime.help_menu.lock().unwrap();
        assert!(menu.is_active(), "setup must leave the help menu open");
    }

    block_on(app.handle_command("/workspace")).expect("a bare /workspace command succeeds");
    {
        let workspace = runtime.workspace_menu.lock().unwrap();
        assert!(
            workspace.is_open(),
            "a bare /workspace must open the menu rather than publish a snapshot notice"
        );
        let help = runtime.help_menu.lock().unwrap();
        assert!(
            !help.is_active(),
            "opening the workspace menu must close whatever other footer menu was open"
        );
    }
}

/// Opening the usage menu and then sending a bare `/statusline` closes
/// it, the same way the statusline and workspace bare-branch commands
/// already close each other -- `closeInlineCommandMenusIfPresent`
/// closes statusline, usage, and workspace together, so usage needed
/// adding to that close set on both bare branches once the menu could
/// actually be open.
#[test]
fn opening_usage_then_a_bare_statusline_command_closes_it() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        usage_dashboard: Some(offline_usage_dashboard(&clock, &timer)),
        skills: std::sync::Mutex::new(trogonai_harness_skills::runtime::SkillRuntime::new()),
        settings_store: None,
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    app.open_usage_menu();
    {
        let usage = runtime.usage_menu.lock().unwrap();
        assert!(usage.active, "setup must leave the usage menu open");
    }

    block_on(app.handle_command("/statusline")).expect("a bare /statusline command succeeds");
    {
        let statusline = runtime.statusline_menu.lock().unwrap();
        assert!(
            statusline.is_open(),
            "a bare /statusline must open the menu rather than report a usage error"
        );
        let usage = runtime.usage_menu.lock().unwrap();
        assert!(
            !usage.active,
            "opening the statusline menu must close the usage menu too"
        );
    }
}

/// The footer workspace menu, reached through a real [`App`] rather than
/// the [`trogonai_harness_core::app::AppRuntimeComposition`] test double, opens on its
/// directory catalog, moves its selection, and closes.
#[test]
fn the_workspace_menu_opens_moves_and_closes_through_a_real_app() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    app.open_workspace_menu().expect("opening the workspace menu succeeds");
    {
        let menu = runtime.workspace_menu.lock().unwrap();
        let access = runtime.workspace_access.lock().unwrap();
        assert!(menu.is_open(), "the menu must be open after open_workspace_menu");
        assert_eq!(menu.selected_row(access.directories()), Some(0));
    }

    let moved = app.move_workspace_menu(trogonai_harness_types::MenuStep::Next);
    assert!(moved, "an empty workspace access still has the Add row to wrap to");
    {
        let menu = runtime.workspace_menu.lock().unwrap();
        let access = runtime.workspace_access.lock().unwrap();
        assert_eq!(
            menu.selected_row(access.directories()),
            Some(0),
            "with no saved directories the only row is Add, so the wrap lands back on it"
        );
    }

    app.close_workspace_menu();
    {
        let menu = runtime.workspace_menu.lock().unwrap();
        assert!(!menu.is_open(), "the menu must be closed after close_workspace_menu");
    }
}

/// The footer `/help` menu, reached through a real [`App`] rather than
/// the [`trogonai_harness_core::app::AppRuntimeComposition`] test double, opens on the
/// full slash-command catalog, moves its selection, and closes.
#[test]
fn the_help_menu_opens_moves_and_closes_through_a_real_app() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    app.open_help_menu().expect("opening the help menu succeeds");
    {
        let menu = runtime.help_menu.lock().unwrap();
        assert!(menu.is_active(), "the menu must be open after open_help_menu");
        assert_eq!(menu.category(), None, "an opened menu starts on every heading");
        assert_eq!(menu.selected_index(), 0);
    }

    let moved = app.move_help_menu(trogonai_harness_types::MenuStep::Next);
    assert!(
        moved,
        "the full slash-command catalog has more than one entry to move to"
    );
    {
        let menu = runtime.help_menu.lock().unwrap();
        assert_eq!(
            menu.selected_index(),
            1,
            "moving next from the first row selects the second"
        );
    }

    app.close_help_menu();
    {
        let menu = runtime.help_menu.lock().unwrap();
        assert!(!menu.is_active(), "the menu must be closed after close_help_menu");
    }
}

#[test]
fn the_native_mcp_menu_reports_project_configuration_errors_beside_working_servers() {
    let mut mcp_runtime = McpRuntime::new(ElicitationCapabilities::default());
    mcp_runtime
        .servers
        .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
            trogonai_harness_mcp::server_runtime::McpServerConfig {
                name: "docs".to_owned(),
                ..trogonai_harness_mcp::server_runtime::McpServerConfig::default()
            },
        ));
    let mut health = native_mcp_health_snapshot(&mcp_runtime, 0);
    health
        .configuration_issues
        .push(trogonai_harness_mcp::health::ConfigurationIssue {
            message: ".mcp.json server 'broken' is invalid".to_owned(),
        });
    let mut state = trogonai_harness_mcp::menu_state::State::default();
    let _ = trogonai_harness_mcp::menu_state::apply(&mut state, trogonai_harness_mcp::menu_state::Event::Open(1));

    let rows = compose_native_mcp_menu_rows(
        trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(&state),
        &native_mcp_menu::NativeMcpMenuView::default(),
        &health,
        24,
        120,
    )
    .join("\n");

    for needle in [
        "1 project MCP configuration error",
        "trogonai-agent mcp list",
        ".mcp.json server 'broken'",
        "docs",
    ] {
        assert!(rows.contains(needle), "{needle:?} missing from {rows:?}");
    }
}

/// The footer MCP menu, reached through a real [`App`] rather than the
/// [`trogonai_harness_core::app::AppRuntimeComposition`] test double, opens on a real
/// configured server, moves its selection, and closes.
#[test]
fn the_mcp_menu_opens_moves_and_closes_through_a_real_app() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let tracer = Tracer::disabled();
    let mut mcp_runtime = McpRuntime::new(INTERACTIVE_ELICITATION);
    for name in ["docs", "search"] {
        mcp_runtime
            .servers
            .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                trogonai_harness_mcp::server_runtime::McpServerConfig {
                    name: name.to_owned(),
                    transport: if name == "docs" {
                        trogonai_harness_mcp::contract::McpTransport::Stdio
                    } else {
                        trogonai_harness_mcp::contract::McpTransport::Http
                    },
                    command: (name == "docs").then(|| "/bin/true".to_owned()),
                    url: (name == "search").then(|| "https://search.example.test/mcp".to_owned()),
                    env: if name == "docs" {
                        vec![trogonai_harness_mcp::contract::EnvVar {
                            key: "DOCS_TOKEN".to_owned(),
                            value: "env-secret-value".to_owned(),
                        }]
                    } else {
                        Vec::new()
                    },
                    headers: if name == "search" {
                        vec![trogonai_harness_mcp::contract::HttpHeader {
                            name: "X-Fixture-Token".to_owned(),
                            value: "header-secret-value".to_owned(),
                        }]
                    } else {
                        Vec::new()
                    },
                    ..trogonai_harness_mcp::server_runtime::McpServerConfig::default()
                },
            ));
    }
    let settings_store = futures_util::lock::Mutex::new(
        block_on(Store::from_home(
            home_handle.as_ref(),
            Path::new("/home/test"),
            OpenMode::Writable,
            StoreHost::new(
                clock.clone(),
                timer.clone(),
                Arc::new(trogonai_harness_host::memory::SequentialEntropy::new()),
            ),
        ))
        .expect("a writable profile store"),
    );
    let load_mcp_runtime = saved_mcp_fixture_loader(&interactive_files, &mut mcp_runtime);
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
        transcript: Arc::new(Mutex::new(TranscriptRuntime::default())),
        clipboard: &clipboard,
        url_opener: Arc::clone(&url_opener) as Arc<dyn UrlOpener>,
        #[allow(clippy::arc_with_non_send_sync)]
        mcp: Arc::new(Mutex::new(Some(mcp_runtime))),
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
        settings_store: Some(&settings_store),
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        load_mcp_runtime,
        mcp_on_use: Mutex::default(),
        mcp_reload_pending: Mutex::new(None),
        mcp_authentication_pending: Mutex::new(None),
        mcp_startup_notice: Mutex::new(McpStartupNotice::Settled),
        mcp_availability: Arc::default(),
        environment: Arc::new(trogonai_harness_host::MapEnvironment::new()),
        host: trogonai_harness_host::memory::memory_host(interactive_files.clone()),
        files: Arc::new(interactive_files),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };

    let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
    let input = trogonai_harness_host::terminal_input::NoTerminalInput;
    let title = trogonai_harness_host::NoTerminalTitle;
    let mut app = InteractiveApp::init(
        &mode,
        &input,
        &output,
        &window,
        &title,
        &tracer,
        InteractiveProviders {
            secrets: &NoSecretStore,
            clipboard: &clipboard,
            devbox: None,
            context: &context,
            workspace_host: None,
            workspace_executor: None,
            mcp_commands: &mcp_commands,
            skills_commands: &skills_commands,
            urls: url_opener.as_ref(),
            credits: &credits,
            agent_stream: &agent_stream,
            title_model: None,
            notifications: &notifications,
            snapshot_discarder: snapshot_discarder.as_ref(),
            environment: &ProcessEnvironment,
            runtime: &runtime,
        },
        env!("CARGO_PKG_VERSION"),
    )
    .expect("a real App initializes over an in-memory host");

    runtime
        .configure_frame_geometry(24, 80)
        .expect("the capturing window has a layout");
    let entries_before = runtime.transcript.lock().unwrap().entries().len();
    for command in ["/mcp list", "/mcp"] {
        futures_executor::block_on(AppRuntimeComposition::handle_command(&runtime, command))
            .unwrap_or_else(|error| panic!("{command} opens the menu: {error}"));
        collect_native_mcp_configuration(&runtime);
        assert!(runtime.mcp_menu_active(), "{command} opens the MCP menu");
        assert!(
            runtime
                .transcript
                .lock()
                .unwrap()
                .render_requests
                .has_reason(Reason::Footer),
            "{command} asks for the footer that shows the menu"
        );
        runtime
            .flush_requested_frame(false, false, false)
            .expect("the menu frame commits");
        let painted = String::from_utf8_lossy(&output.written()).into_owned();
        for needle in ["MCP 2", "[Servers]", "docs", "search", "esc close"] {
            assert!(painted.contains(needle), "{needle:?} missing from {painted:?}");
        }
        for secret in ["env-secret-value", "header-secret-value"] {
            assert!(!painted.contains(secret), "the menu leaked {secret:?}");
        }

        runtime.collect_loop_facts().expect("loop facts collect");
        assert!(
            !runtime
                .transcript
                .lock()
                .unwrap()
                .render_requests
                .has_reason(Reason::Footer),
            "unchanged server health does not repaint the menu"
        );
        runtime.mcp.lock().unwrap().as_mut().unwrap().servers[0].state =
            trogonai_harness_mcp::server_runtime::catalog::ServerState::Failed;
        runtime.collect_loop_facts().expect("loop facts collect");
        assert!(
            runtime
                .transcript
                .lock()
                .unwrap()
                .render_requests
                .has_reason(Reason::Footer),
            "a server health transition repaints the open menu"
        );
        runtime
            .flush_requested_frame(false, false, false)
            .expect("the transitioned menu frame commits");
        runtime.mcp.lock().unwrap().as_mut().unwrap().servers[0].state =
            trogonai_harness_mcp::server_runtime::catalog::ServerState::Disconnected;

        app.close_mcp_menu();
        assert!(!runtime.mcp_menu_active(), "escape closes the MCP menu");
        assert!(
            runtime
                .transcript
                .lock()
                .unwrap()
                .render_requests
                .has_reason(Reason::Footer),
            "closing the menu repaints the footer without it"
        );
        runtime
            .flush_requested_frame(false, false, false)
            .expect("the closed menu frame commits");
    }
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        entries_before,
        "opening the MCP menu writes no transcript notice"
    );

    app.open_mcp_menu().unwrap();
    app.loop_handle_byte(b'\r').unwrap();
    assert_eq!(
        runtime
            .mcp_menu_view
            .lock()
            .unwrap()
            .details_target
            .as_ref()
            .unwrap()
            .configured_name,
        "docs"
    );
    runtime.mcp.lock().unwrap().as_mut().unwrap().servers[0].state =
        trogonai_harness_mcp::server_runtime::catalog::ServerState::Failed;
    let health = runtime.mcp_health_snapshot();
    let selected = || {
        let state = trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(&*runtime.mcp_menu.lock().unwrap());
        runtime
            .mcp_menu_view
            .lock()
            .unwrap()
            .with_projection(state, &runtime.mcp_health_snapshot(), |projection| {
                projection
                    .selected_server()
                    .map(|server| server.configured_name.clone())
            })
    };
    assert_eq!(
        selected().as_deref(),
        Some("docs"),
        "regrouping preserves the displayed Details identity"
    );
    assert_ne!(native_mcp_menu::NativeMcpMenuView::snapshot_index(&health, 0), Some(0));
    runtime.request_mcp_menu_confirmation(trogonai_harness_mcp::menu_state::Action::Remove);
    assert_eq!(
        runtime
            .mcp_menu_view
            .lock()
            .unwrap()
            .confirmation_target
            .as_ref()
            .unwrap()
            .configured_name,
        "docs",
        "confirmation follows the visible Details server"
    );
    runtime.back_mcp_menu();
    {
        let mut menu = runtime.mcp_menu.lock().unwrap();
        menu.screen = trogonai_harness_mcp::menu_state::Screen::Details;
    }
    assert!(runtime.move_mcp_menu(trogonai_harness_types::MenuStep::Next));
    assert_eq!(
        selected().as_deref(),
        Some("search"),
        "ordinary Details navigation updates its pinned target"
    );
    runtime.request_mcp_menu_confirmation(trogonai_harness_mcp::menu_state::Action::Remove);
    assert_eq!(
        runtime
            .mcp_menu_view
            .lock()
            .unwrap()
            .confirmation_target
            .as_ref()
            .unwrap()
            .configured_name,
        "search"
    );
    runtime.back_mcp_menu();
    app.close_mcp_menu();
    runtime.mcp.lock().unwrap().as_mut().unwrap().servers[0].state =
        trogonai_harness_mcp::server_runtime::catalog::ServerState::Disconnected;

    app.open_mcp_menu().expect("opening the mcp menu succeeds");
    {
        let menu = runtime.mcp_menu.lock().unwrap();
        assert!(menu.active, "the menu must be open after open_mcp_menu");
        assert_eq!(menu.section, trogonai_harness_mcp::menu_state::Section::Servers);
        assert_eq!(menu.selected_index, 0);
    }

    let moved = app.move_mcp_menu(trogonai_harness_types::MenuStep::Next);
    assert!(moved, "two configured servers give the selection somewhere to move to");
    {
        let menu = runtime.mcp_menu.lock().unwrap();
        assert_eq!(
            menu.selected_index, 1,
            "moving next from the first of two servers selects the second"
        );
    }

    app.close_mcp_menu();
    {
        let menu = runtime.mcp_menu.lock().unwrap();
        assert!(!menu.active, "the menu must be closed after close_mcp_menu");
    }

    let schema = "{\n  \"type\": \"object\",\n  \"title\": \"\u{1b}[31mred\"\n}";
    {
        let mut guard = runtime.mcp.lock().unwrap();
        let server = &mut guard.as_mut().unwrap().servers[0];
        server.state = trogonai_harness_mcp::server_runtime::catalog::ServerState::Ready;
        server.connection.tool_catalog.available = true;
        server.connection.tool_catalog.tools = vec![trogonai_harness_mcp::server_runtime::catalog::McpTool {
            server_name: "docs".to_owned(),
            original_name: "search".to_owned(),
            prefixed_name: "mcp__docs__search".to_owned(),
            title: None,
            description: "Search the docs.".to_owned(),
            input_schema_json: schema.to_owned(),
            output_schema_json: None,
            icons_json: None,
            annotations_json: None,
            metadata_json: None,
            tags: Vec::new(),
            search_text: String::new(),
            server_instructions: None,
        }];
    }
    app.open_mcp_menu().expect("the mcp menu reopens");
    for byte in b"\t\r" {
        app.loop_handle_byte(*byte).expect("menu keys route");
    }
    assert_eq!(
        runtime.mcp_menu.lock().unwrap().screen,
        trogonai_harness_mcp::menu_state::Screen::Preview,
        "enter on a tool row opens its schema preview"
    );
    let (display, insert) = {
        let view = runtime.mcp_menu_view.lock().unwrap();
        (
            view.preview_display().expect("a preview").to_owned(),
            view.insert().expect("a preview").to_owned(),
        )
    };
    let (heading, body) = display.split_once("\n\n").expect("the preview leads with its heading");
    assert_eq!(heading, "MCP tool schema · untrusted metadata");
    assert!(
        !body.contains('\n') && !body.contains('\u{1b}'),
        "the shown schema is one terminal-safe line: {body:?}"
    );
    assert!(body.contains("\"type\": \"object\""), "{body:?}");
    assert!(
        insert.contains(schema),
        "the insert keeps the server's own bytes: {insert:?}"
    );

    app.loop_handle_byte(b'i').expect("insert routes");
    clock.advance(trogonai_harness_tui::cursor_probe::RESPONSE_IDLE_TIMEOUT + Duration::from_millis(1));
    app.loop_collect_facts()
        .expect("the absent terminal CPR response times out and replays retained input");
    assert!(!runtime.mcp_menu_active(), "inserting closes the menu");
    assert_eq!(
        runtime.frame.lock().unwrap().composer,
        insert,
        "the composer holds exactly what the server sent"
    );

    app.open_mcp_menu().expect("the mcp menu reopens");
    for byte in b"\t\r" {
        app.loop_handle_byte(*byte).expect("menu keys route");
    }
    runtime
        .flush_requested_frame(false, false, false)
        .expect("the preview frame commits");
    let painted = String::from_utf8_lossy(&output.written()).into_owned();
    assert!(
        painted.contains("MCP tool schema"),
        "the preview is painted: {painted:?}"
    );

    {
        let ask = |action| {
            let mut menu = runtime.mcp_menu.lock().unwrap();
            let asked = trogonai_harness_mcp::menu_state::apply(&mut menu, menu_state::Event::ShowConfirmation(action));
            assert_eq!(asked, None);
        };

        app.close_mcp_menu();
        app.open_mcp_menu().expect("the mcp menu reopens");
        ask(menu_state::Action::Remove);
        {
            let menu = runtime.mcp_menu.lock().unwrap();
            assert_eq!(menu.screen, menu_state::Screen::Confirm);
            assert_eq!(menu.confirmation_answer, menu_state::ConfirmationAnswer::Yes);
        }

        for byte in b"\x1b[C" {
            app.loop_handle_byte(*byte).expect("right arrow routes");
        }
        {
            let menu = runtime.mcp_menu.lock().unwrap();
            assert_eq!(
                menu.confirmation_answer,
                menu_state::ConfirmationAnswer::No,
                "right chooses no on a remove question"
            );
            assert_eq!(
                menu.section,
                menu_state::Section::Servers,
                "an arrow on a question does not cycle the section"
            );
        }

        for byte in b"\x1b[D" {
            app.loop_handle_byte(*byte).expect("left arrow routes");
        }
        assert_eq!(
            runtime.mcp_menu.lock().unwrap().confirmation_answer,
            menu_state::ConfirmationAnswer::Yes,
            "left chooses yes"
        );

        for byte in b"\x1b[C" {
            app.loop_handle_byte(*byte).expect("right arrow routes");
        }
        app.loop_handle_byte(b'\r').expect("enter routes");
        {
            let menu = runtime.mcp_menu.lock().unwrap();
            assert_eq!(
                menu.screen,
                menu_state::Screen::Details,
                "enter on no goes back to the server screen"
            );
            assert!(menu.active, "backing out keeps the menu open");
            assert_eq!(menu.confirmation_action, None);
            assert!(menu.pending_generation.is_none());
        }

        ask(menu_state::Action::Remove);
        assert_eq!(
            runtime.mcp_menu.lock().unwrap().confirmation_answer,
            menu_state::ConfirmationAnswer::Yes,
            "a new question starts on yes"
        );

        app.loop_handle_byte(b'\r').expect("enter routes");
        {
            let menu = runtime.mcp_menu.lock().unwrap();
            assert!(
                menu.pending_generation.is_none(),
                "an accepted question leaves nothing loading"
            );
            assert_ne!(menu.screen, menu_state::Screen::Confirm);
        }

        ask(menu_state::Action::TrustApproveAll);
        for byte in b"\x1b[D\x1b[C" {
            app.loop_handle_byte(*byte).expect("arrows route");
        }
        {
            let menu = runtime.mcp_menu.lock().unwrap();
            assert_eq!(menu.screen, menu_state::Screen::Confirm);
            assert_eq!(
                menu.confirmation_answer,
                menu_state::ConfirmationAnswer::Yes,
                "arrows never answer a question that takes only enter"
            );
            assert_eq!(menu.section, menu_state::Section::Servers);
        }
    }
    // This phase isolates workspace trust from the preceding profile mutations.
    block_on(trogonai_harness_mcp::config_store::save_configs_to_path(
        runtime.files.as_ref(),
        Path::new("/home/test/.trogonai-agent/mcp.json"),
        &[],
    ))
    .unwrap();
    runtime.mcp_on_use.lock().unwrap().invalidate();
    let workspace_server = trogonai_harness_mcp::server_runtime::server::McpServer::configured(
        trogonai_harness_mcp::server_runtime::McpServerConfig {
            name: "workspace-wire".to_owned(),
            source: trogonai_harness_mcp::contract::ConfigSource::Workspace,
            scope: trogonai_harness_mcp::contract::ConfigScope::Workspace,
            workspace_admission: Some(trogonai_harness_mcp::contract::WorkspaceAdmission::Approved),
            ..trogonai_harness_mcp::server_runtime::McpServerConfig::default()
        },
    );
    let mut workspace_runtime = McpRuntime::new(INTERACTIVE_ELICITATION);
    workspace_runtime.servers.push(workspace_server);
    *runtime.mcp.lock().unwrap() = Some(workspace_runtime);
    app.close_mcp_menu();
    app.open_mcp_menu().unwrap();
    app.loop_handle_byte(b'\r').unwrap();
    app.loop_handle_byte(b'x').unwrap();
    assert_eq!(
        runtime.mcp_menu.lock().unwrap().screen,
        trogonai_harness_mcp::menu_state::Screen::Confirm
    );
    for byte in b"\x1b[C\r" {
        app.loop_handle_byte(*byte).unwrap();
    }
    let choices = block_on(async {
        trogonai_harness_config::project_mcp::load_project_mcp_choices_from_store(
            &*settings_store.lock().await,
            Path::new("/workspace"),
        )
        .await
        .unwrap()
        .choices
    });
    assert!(choices.rejected.is_empty(), "No leaves trust unchanged");
    assert!(runtime.mcp.lock().unwrap().is_some(), "No preserves live authority");
    app.loop_handle_byte(b'x').unwrap();
    for byte in b"\x1b[27u" {
        app.loop_handle_byte(*byte).unwrap();
    }
    let choices = block_on(async {
        trogonai_harness_config::project_mcp::load_project_mcp_choices_from_store(
            &*settings_store.lock().await,
            Path::new("/workspace"),
        )
        .await
        .unwrap()
        .choices
    });
    assert!(choices.rejected.is_empty(), "Esc leaves trust unchanged");
    assert!(runtime.mcp.lock().unwrap().is_some(), "Esc preserves live authority");
    let entries_before_rejection = runtime.transcript.lock().unwrap().entries().len();
    app.loop_handle_byte(b'x').unwrap();
    runtime.mcp.lock().unwrap().as_mut().unwrap().servers.push(
        trogonai_harness_mcp::server_runtime::server::McpServer::configured(
            trogonai_harness_mcp::server_runtime::McpServerConfig {
                name: "aaa-other".to_owned(),
                source: trogonai_harness_mcp::contract::ConfigSource::Workspace,
                scope: trogonai_harness_mcp::contract::ConfigScope::Workspace,
                workspace_admission: Some(trogonai_harness_mcp::contract::WorkspaceAdmission::Approved),
                ..trogonai_harness_mcp::server_runtime::McpServerConfig::default()
            },
        ),
    );
    let health = runtime.mcp_health_snapshot();
    let menu = runtime.mcp_menu.lock().unwrap().clone();
    runtime.mcp_menu_view.lock().unwrap().with_projection(
        trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(&menu),
        &health,
        |projection| {
            assert_eq!(
                projection.selected_server().unwrap().configured_name,
                "workspace-wire",
                "a health regroup never changes the question's target"
            )
        },
    );
    app.loop_handle_byte(b'\r').unwrap();
    let choices = block_on(async {
        trogonai_harness_config::project_mcp::load_project_mcp_choices_from_store(
            &*settings_store.lock().await,
            Path::new("/workspace"),
        )
        .await
        .unwrap()
        .choices
    });
    assert_eq!(
        choices.rejected,
        ["workspace-wire"],
        "Yes persists the actual rejection"
    );
    assert!(runtime.mcp.lock().unwrap().is_none(), "rejected authority is retired");
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        entries_before_rejection,
        "successful menu mutations add no transcript output"
    );

    let pending_workspace_server = |name: &str| {
        trogonai_harness_mcp::server_runtime::server::McpServer::configured(
            trogonai_harness_mcp::server_runtime::McpServerConfig {
                name: name.to_owned(),
                source: trogonai_harness_mcp::contract::ConfigSource::Workspace,
                scope: trogonai_harness_mcp::contract::ConfigScope::Workspace,
                workspace_admission: Some(trogonai_harness_mcp::contract::WorkspaceAdmission::Pending),
                ..trogonai_harness_mcp::server_runtime::McpServerConfig::default()
            },
        )
    };
    let mut workspace_runtime = McpRuntime::new(INTERACTIVE_ELICITATION);
    workspace_runtime.servers = vec![pending_workspace_server("alpha"), pending_workspace_server("beta")];
    *runtime.mcp.lock().unwrap() = Some(workspace_runtime);
    app.close_mcp_menu();
    app.open_mcp_menu().unwrap();
    app.loop_handle_byte(b'\r').unwrap();
    app.loop_handle_byte(b'p').unwrap();
    assert_eq!(
        runtime.mcp_menu.lock().unwrap().screen,
        trogonai_harness_mcp::menu_state::Screen::Confirm,
        "bulk approval requests confirmation through the real App"
    );
    for byte in b"\x1b[27u" {
        app.loop_handle_byte(*byte).unwrap();
    }
    let choices = block_on(async {
        trogonai_harness_config::project_mcp::load_project_mcp_choices_from_store(
            &*settings_store.lock().await,
            Path::new("/workspace"),
        )
        .await
        .unwrap()
        .choices
    });
    assert!(choices.approved.is_empty(), "Esc approves nothing");
    app.loop_handle_byte(b'p').unwrap();
    runtime
        .mcp
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .servers
        .push(pending_workspace_server("gamma"));
    let entries_before_bulk = runtime.transcript.lock().unwrap().entries().len();
    app.loop_handle_byte(b'\r').unwrap();
    let choices = block_on(async {
        trogonai_harness_config::project_mcp::load_project_mcp_choices_from_store(
            &*settings_store.lock().await,
            Path::new("/workspace"),
        )
        .await
        .unwrap()
        .choices
    });
    assert_eq!(
        choices.approved,
        ["alpha", "beta"],
        "bulk approval is bound to the names present at confirmation"
    );
    assert_eq!(choices.rejected, ["workspace-wire"]);
    assert!(!choices.enable_all);
    assert_eq!(
        runtime.transcript.lock().unwrap().entries().len(),
        entries_before_bulk,
        "successful bulk approval stays quiet"
    );
}

#[test]
fn in_session_mcp_auth_reaches_the_live_runtime_instead_of_reporting_unavailable() {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let mut mcp_runtime = McpRuntime::new(INTERACTIVE_ELICITATION);
    mcp_runtime
        .servers
        .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
            trogonai_harness_mcp::server_runtime::McpServerConfig {
                name: "docs".to_owned(),
                command: Some("/bin/true".to_owned()),
                ..trogonai_harness_mcp::server_runtime::McpServerConfig::default()
            },
        ));
    mcp_runtime
        .servers
        .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
            trogonai_harness_mcp::server_runtime::McpServerConfig {
                name: "api".to_owned(),
                transport: trogonai_harness_mcp::contract::McpTransport::Http,
                url: Some("https://mcp.example.com/mcp".to_owned()),
                ..trogonai_harness_mcp::server_runtime::McpServerConfig::default()
            },
        ));
    let load_mcp_runtime = saved_mcp_fixture_loader(&interactive_files, &mut mcp_runtime);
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
        transcript: Arc::new(Mutex::new(TranscriptRuntime::default())),
        clipboard: &clipboard,
        url_opener: Arc::clone(&url_opener) as Arc<dyn UrlOpener>,
        #[allow(clippy::arc_with_non_send_sync)]
        mcp: Arc::new(Mutex::new(Some(mcp_runtime))),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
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
        load_mcp_runtime,
        mcp_on_use: Mutex::default(),
        mcp_reload_pending: Mutex::new(None),
        mcp_authentication_pending: Mutex::new(None),
        mcp_startup_notice: Mutex::new(McpStartupNotice::Settled),
        mcp_availability: Arc::default(),
        environment: Arc::new(trogonai_harness_host::MapEnvironment::new().with("HOME", "/home/test")),
        host: trogonai_harness_host::memory::memory_host(interactive_files.clone()),
        files: Arc::new(interactive_files),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };
    let _ = (&skills_commands, &credits, &notifications, &agent_stream, &context);

    let notice_text = |command: &str| -> String {
        block_on(AppRuntimeComposition::handle_command(&runtime, command))
            .unwrap_or_else(|error| panic!("{command} answers: {error}"));
        collect_native_mcp_configuration(&runtime);
        let transcript = runtime.transcript.lock().unwrap();
        let entry = transcript.entries().last().expect("a notice was written");
        match entry {
            trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. } => body.clone(),
            other => panic!("expected a semantic notice, got {other:?}"),
        }
    };

    assert_eq!(
        notice_text("/mcp auth api"),
        "Run /mcp auth api --open to confirm opening your browser.",
        "a configured remote server reaches real validation instead of the unwired stub"
    );
    assert_eq!(
        notice_text("/mcp auth docs"),
        "MCP authentication for 'docs' failed: only remote MCP servers can be authenticated.",
        "a stdio server is rejected by the real authentication_server check, not a blanket Unsupported"
    );
    assert_eq!(
        notice_text("/mcp auth missing"),
        "MCP authentication for 'missing' failed: no such MCP server is configured.",
        "an unknown name is rejected by the real lookup, not a blanket Unsupported"
    );
}

/// Lets the owning (main) thread, not the browser-opener call itself,
/// answer whether the runtime's `Mutex` was free the moment the worker
/// thread asked to send someone to their browser.
///
/// `McpRuntime` holds a `Box<dyn LegacyUrlCompletionSink>`, which is not
/// `Send`, for the same reason production code never moves a live
/// `McpRuntime` across threads either, so `UrlOpener: Send + Sync`
/// cannot hold the runtime's cell directly. Instead `launch` only
/// signals that it was reached and then waits; the main thread, which
/// already holds its own clone of the cell, does the `try_lock` itself
/// once signalled and then lets `launch` return.
struct LockCheckingUrlOpener {
    launch_reached: Arc<AtomicBool>,
    may_return: Arc<AtomicBool>,
    target: Mutex<String>,
    grant: bool,
    launches: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl trogonai_harness_host::UrlOpener for LockCheckingUrlOpener {
    async fn launch(&self, target: &str) -> trogonai_harness_host::LaunchOutcome {
        self.launches.fetch_add(1, Ordering::SeqCst);
        *self.target.lock().unwrap() = target.to_owned();
        self.launch_reached.store(true, std::sync::atomic::Ordering::Release);
        while !self.may_return.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if self.grant {
            trogonai_harness_host::LaunchOutcome::Opened
        } else {
            trogonai_harness_host::LaunchOutcome::Unsupported
        }
    }
}

struct GatedMcpAuthenticationTransport {
    inner: Arc<dyn trogonai_harness_host::HttpTransport>,
    registration_gate: Option<Arc<TokenGate>>,
    registration_reached: std::sync::mpsc::Sender<()>,
    registrations: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl trogonai_harness_host::HttpTransport for GatedMcpAuthenticationTransport {
    async fn send(
        &self,
        request: trogonai_harness_host::HttpRequest,
    ) -> Result<trogonai_harness_host::HttpResponse, trogonai_harness_host::HttpError> {
        if request.url.ends_with("/register") {
            self.registrations.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = &self.registration_gate {
                self.registration_reached.send(()).unwrap();
                gate.wait_until_open();
            }
        }
        self.inner.send(request).await
    }
}

struct AuthenticationFixtureRelease {
    registration_gate: Arc<TokenGate>,
    may_return: Arc<AtomicBool>,
}

impl Drop for AuthenticationFixtureRelease {
    fn drop(&mut self) {
        self.may_return.store(true, Ordering::Release);
        self.registration_gate.open();
    }
}

#[test]
fn authentication_fixture_unwind_releases_registration_and_browser_waits() {
    let registration_gate = TokenGate::closed();
    let may_return = Arc::new(AtomicBool::new(false));
    let opener = Arc::new(LockCheckingUrlOpener {
        launch_reached: Arc::new(AtomicBool::new(false)),
        may_return: Arc::clone(&may_return),
        target: Mutex::new(String::new()),
        grant: false,
        launches: std::sync::atomic::AtomicUsize::new(0),
    });
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let worker_gate = Arc::clone(&registration_gate);
    let worker = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        worker_gate.wait_until_open();
        let outcome = block_on(trogonai_harness_host::UrlOpener::launch(
            opener.as_ref(),
            "https://auth.example.com/authorize",
        ));
        finished_tx.send(outcome).unwrap();
    });
    let started = started_rx.recv_timeout(Duration::from_secs(5));
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _release = AuthenticationFixtureRelease {
            registration_gate: Arc::clone(&registration_gate),
            may_return: Arc::clone(&may_return),
        };
        panic!("controlled authentication fixture unwind");
    }));
    let finished = finished_rx.recv_timeout(Duration::from_secs(5));
    may_return.store(true, Ordering::Release);
    registration_gate.open();
    worker.join().expect("the owned fixture worker is joined");
    assert!(started.is_ok(), "the fixture worker started");
    assert!(unwound.is_err());
    assert!(matches!(
        finished,
        Ok(trogonai_harness_host::LaunchOutcome::Unsupported)
    ));
}

#[derive(Clone, Copy)]
enum NativeAuthScenario {
    OpenerFailure,
    CompletionAfterEmptyPoll,
    AnnouncementDuringLease,
    SnapshotDuringLease,
    CompletionDuringLease,
    ReplacementBeforeAnnouncement,
    RetirementDuringStoreLock,
}

#[derive(Default)]
struct CredentialLockTimer {
    entered: AtomicBool,
    released: Mutex<bool>,
    wake: Condvar,
}

#[async_trait]
impl trogonai_harness_host::Timer for CredentialLockTimer {
    async fn sleep(&self, _duration: Duration) {
        self.entered.store(true, Ordering::Release);
        let (released, _) = self
            .wake
            .wait_timeout_while(self.released.lock().unwrap(), Duration::from_secs(5), |released| {
                !*released
            })
            .unwrap();
        assert!(*released, "the test must release the credential lock wait");
    }
}

#[test]
fn in_session_mcp_auth_starts_without_waiting_then_busy_then_reconnects_with_notice() {
    exercise_native_authentication(NativeAuthScenario::OpenerFailure);
}

#[test]
fn native_reload_during_credential_lock_wait_cannot_persist_obsolete_credentials() {
    exercise_native_authentication(NativeAuthScenario::RetirementDuringStoreLock);
}

#[test]
fn native_mcp_sign_in_drops_a_queued_announcement_after_runtime_replacement() {
    exercise_native_authentication(NativeAuthScenario::ReplacementBeforeAnnouncement);
}

#[test]
fn completed_native_mcp_authentication_drains_a_url_sent_after_the_early_poll() {
    exercise_native_authentication(NativeAuthScenario::CompletionAfterEmptyPoll);
}

#[test]
fn pending_native_mcp_authentication_keeps_its_url_across_a_real_runtime_lease() {
    exercise_native_authentication(NativeAuthScenario::AnnouncementDuringLease);
}

#[test]
fn native_mcp_menu_keeps_its_snapshot_across_a_real_runtime_lease() {
    exercise_native_authentication(NativeAuthScenario::SnapshotDuringLease);
}

#[test]
fn completed_native_mcp_authentication_waits_for_a_real_runtime_lease_to_return() {
    exercise_native_authentication(NativeAuthScenario::CompletionDuringLease);
}

fn exercise_native_authentication(scenario: NativeAuthScenario) {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
    let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
        trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
    );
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
    let mcp_commands = McpCommands::new(Arc::new(interactive_files.clone()));
    let skills_commands = RecordingSkills::default();
    let credits = RecordingCredits::default();
    let notifications = NoopNotifications;
    let agent_stream = StubStream;
    let context = ContextRegistry::new(Arc::new(NoopContextProvider));
    let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
    let tool_registry = builtin_registry("/managed/skills");
    let mut mcp_runtime = McpRuntime::new(INTERACTIVE_ELICITATION);
    mcp_runtime
        .servers
        .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
            trogonai_harness_mcp::server_runtime::McpServerConfig {
                name: "api".to_owned(),
                transport: trogonai_harness_mcp::contract::McpTransport::Http,
                url: Some("https://mcp.example.com/mcp".to_owned()),
                ..trogonai_harness_mcp::server_runtime::McpServerConfig::default()
            },
        ));
    let load_mcp_runtime = saved_mcp_fixture_loader(&interactive_files, &mut mcp_runtime);
    #[allow(clippy::arc_with_non_send_sync)]
    let mcp_cell = Arc::new(Mutex::new(Some(mcp_runtime)));
    let launch_reached = Arc::new(AtomicBool::new(false));
    let may_return = Arc::new(AtomicBool::new(false));
    let url_opener = Arc::new(LockCheckingUrlOpener {
        launch_reached: Arc::clone(&launch_reached),
        may_return: Arc::clone(&may_return),
        target: Mutex::new(String::new()),
        grant: matches!(scenario, NativeAuthScenario::RetirementDuringStoreLock),
        launches: std::sync::atomic::AtomicUsize::new(0),
    });
    let credential_timer = Arc::new(CredentialLockTimer::default());
    let credential_dir = home_handle
        .dir(".trogonai-agent")
        .unwrap()
        .put_dir("mcp-credentials", Mode::PRIVATE_DIR);
    credential_dir.put_file("credentials.lock", Vec::new(), Mode::PRIVATE_FILE);
    if matches!(scenario, NativeAuthScenario::RetirementDuringStoreLock) {
        credential_dir.hold_lock("credentials.lock");
    }
    let registration_gate = TokenGate::closed();
    let (registration_reached, registration_receiver) = std::sync::mpsc::channel();
    let registrations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut runtime = NativeAppRuntimeComposition {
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
        session_menu_choice: Mutex::new(None),
        interrupted_hint: Mutex::new(None),
        writable: Arc::new(Mutex::new(None)),
        image_repair: Arc::new(SessionImageRepair::new(
            home.clone(),
            ImageReader::new(Arc::new(MemoryFileSystem::new())),
        )),
        transcript: Arc::new(Mutex::new(TranscriptRuntime::default())),
        clipboard: &clipboard,
        url_opener: Arc::clone(&url_opener) as Arc<dyn UrlOpener>,
        mcp: Arc::clone(&mcp_cell),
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
        snapshot_discarder: Arc::clone(&snapshot_discarder),
        auth_home: None,
        auth_secrets: Arc::new(NoSecretStore),
        auth_transport: Arc::new(trogonai_harness_auth::NoOAuthTransport),
        auth_loopback: Arc::new(trogonai_harness_host::memory::ScriptedLoopback::on_port(0)),
        mcp_seams: Rc::new(trogonai_harness_cli::ask::mcp_seams::AskMcpSeams::new(
            home_handle.clone(),
            // Discovery-document transport: `authenticate_server_controlled`
            // reads the resource metadata, the authorization server
            // metadata, and registers a client before it ever asks the
            // opener to launch a browser, so a transport with nothing to
            // answer (`OfflineTransport`) fails before that point and
            // never exercises the Mutex-free assertion below.
            Arc::new(GatedMcpAuthenticationTransport {
                inner: Arc::new(
                    trogonai_harness_host::memory::ScriptedTransport::new()
                        .answering(trogonai_harness_host::memory::ScriptedReply::json(
                            r#"{"resource":"https://mcp.example.com/mcp",
                                "authorization_servers":["https://auth.example.com"],
                                "scopes_supported":["read"]}"#,
                        ))
                        .answering(trogonai_harness_host::memory::ScriptedReply::json(
                            r#"{"issuer":"https://auth.example.com",
                                "authorization_endpoint":"https://auth.example.com/authorize",
                                "token_endpoint":"https://auth.example.com/token",
                                "registration_endpoint":"https://auth.example.com/register",
                                "revocation_endpoint":"https://auth.example.com/revoke",
                                "code_challenge_methods_supported":["S256"],
                                "token_endpoint_auth_methods_supported":["none"],
                                "grant_types_supported":["authorization_code","refresh_token"]}"#,
                        ))
                        .answering(
                            trogonai_harness_host::memory::ScriptedReply::new(201)
                                .header("content-type", "application/json")
                                .body(br#"{"client_id":"client-123"}"#),
                        )
                        .answering(trogonai_harness_host::memory::ScriptedReply::json(
                            r#"{"access_token":"synthetic-obsolete-access","token_type":"Bearer","expires_in":3600}"#,
                        )),
                ),
                registration_gate: Some(Arc::clone(&registration_gate)),
                registration_reached,
                registrations: Arc::clone(&registrations),
            }),
            Arc::new(NoSecretStore),
            clock.clone(),
            timer.clone(),
            Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed()),
            "test",
        )),
        load_mcp_runtime,
        mcp_on_use: Mutex::default(),
        mcp_reload_pending: Mutex::new(None),
        mcp_authentication_pending: Mutex::new(None),
        mcp_startup_notice: Mutex::new(McpStartupNotice::Settled),
        mcp_availability: Arc::default(),
        environment: Arc::new(trogonai_harness_host::MapEnvironment::new().with("HOME", "/home/test")),
        host: trogonai_harness_host::memory::memory_host(interactive_files.clone()),
        files: Arc::new(interactive_files.clone()),
        change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
        tool_registry,
        permission_rules: Mutex::new(PermissionRuleSet::default()),
        review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
        workspace_root: PathBuf::from("/workspace"),
        workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
        file_workspace: None,
        login_shell: Some(PathBuf::from("/bin/sh")),
        run_queued_prompt: Arc::new(|_, _, _| Ok(())),
        resizes: Mutex::new(None),
        lifecycle_view: Mutex::new(HookRuntimeView::empty()),
        lifecycle_scope: Scope::interactive("."),
        session_hooks: session_hooks::SessionHooks::default(),
        pending_notification_preferences: Mutex::new(None),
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
        managed_executions: trogonai_harness_cli::ask::run::new_managed_executions(None, clock.clone(), timer.clone()),
        gateway_pool: Arc::new(trogonai_harness_host_native::HttpPool::new()),
        provider_selection: std::sync::Mutex::new(trogonai_harness_core::app_provider_runtime::Runtime::new()),
        render_theme: Arc::new(std::sync::Mutex::new(RenderTheme::default())),
        startup: Arc::new(Mutex::new(None)),
        pending_skills: Mutex::new(None),
        pending_credential: Mutex::new(None),
        resume_view_admission: std::sync::Mutex::new(None),
        resume_view_refusal: std::sync::Mutex::new(None),
    };
    let _ = (&skills_commands, &credits, &notifications, &agent_stream, &context);

    if matches!(scenario, NativeAuthScenario::RetirementDuringStoreLock) {
        Rc::get_mut(&mut runtime.mcp_seams).unwrap().credentials =
            trogonai_harness_mcp::credential_store::CredentialStore::new(
                PrivateStore::new(home_handle.clone()),
                Arc::new(NoSecretStore),
                clock.clone(),
                credential_timer.clone(),
            );
    }

    let _release = AuthenticationFixtureRelease {
        registration_gate: Arc::clone(&registration_gate),
        may_return: Arc::clone(&may_return),
    };

    block_on(AppRuntimeComposition::handle_command(&runtime, "/mcp auth api --open"))
        .expect("the command answers immediately, without waiting for the browser flow");
    collect_native_mcp_configuration(&runtime);
    let body = {
        let transcript = runtime.transcript.lock().unwrap();
        let entry = transcript.entries().last().expect("a notice was written");
        match entry {
            trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. } => body.clone(),
            other => panic!("expected a semantic notice, got {other:?}"),
        }
    };
    assert_eq!(
        body,
        "Waiting for MCP authentication for 'api'. You can continue working while the \
             browser flow completes.",
        "the command answers while registration remains blocked"
    );
    assert!(
        runtime.mcp.lock().unwrap().is_some(),
        "the runtime is handed back as soon as the worker thread is started"
    );

    block_on(AppRuntimeComposition::handle_command(&runtime, "/mcp auth api --open"))
        .expect("a second call while one is already running still answers");
    let second_body = {
        let transcript = runtime.transcript.lock().unwrap();
        let entry = transcript.entries().last().expect("a notice was written");
        match entry {
            trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. } => body.clone(),
            other => panic!("expected a semantic notice, got {other:?}"),
        }
    };
    assert_eq!(
        second_body,
        "MCP authentication for 'api' is already in progress or MCP configuration is \
             reloading.",
        "a second call finds the first one still running, not a second worker thread"
    );

    let announcements = || {
        runtime
            .transcript
            .lock()
            .unwrap()
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. }
                    if body.contains("Open the sign-in page") =>
                {
                    Some(body.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let wait_done = || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !runtime
            .mcp_authentication_pending
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_done()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "authentication worker must finish"
            );
            std::thread::yield_now();
        }
    };
    registration_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("the first authentication reaches the held registration");
    assert_eq!(registrations.load(Ordering::SeqCst), 1);
    assert_eq!(url_opener.launches.load(Ordering::SeqCst), 0);
    assert!(announcements().is_empty());
    if matches!(scenario, NativeAuthScenario::CompletionAfterEmptyPoll) {
        runtime.collect_loop_facts().unwrap();
        assert!(announcements().is_empty());
        may_return.store(true, Ordering::Release);
        registration_gate.open();
        wait_done();
        let completion = runtime.take_mcp_authentication_completion().unwrap().unwrap();
        assert!(matches!(
            completion,
            trogonai_harness_core::app::McpAuthenticationCompletion::Failed { .. }
        ));
        let notices = announcements();
        assert_eq!(
            notices.len(),
            1,
            "the final drain must publish the manual action before returning failure"
        );
        assert!(notices[0].contains(&url_opener.target.lock().unwrap().clone()));
        runtime.collect_loop_facts().unwrap();
        assert_eq!(announcements(), notices);
        assert_eq!(registrations.load(Ordering::SeqCst), 1);
        assert_eq!(url_opener.launches.load(Ordering::SeqCst), 1);
        return;
    }
    registration_gate.open();
    let launch_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !launch_reached.load(std::sync::atomic::Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < launch_deadline,
            "the released registration reaches the browser opener"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if matches!(
        scenario,
        NativeAuthScenario::AnnouncementDuringLease
            | NativeAuthScenario::SnapshotDuringLease
            | NativeAuthScenario::CompletionDuringLease
    ) {
        let snapshot_url = || {
            let snapshot_health = runtime.mcp_health_snapshot();
            runtime.mcp_menu_view.lock().unwrap().with_projection(
                trogonai_harness_tui::mcp_menu_presentation::McpMenuState {
                    active: true,
                    screen: trogonai_harness_tui::mcp_menu_presentation::McpMenuScreen::Details,
                    ..Default::default()
                },
                &snapshot_health,
                |projection| projection.sign_in.and_then(|sign_in| sign_in.url.map(str::to_owned)),
            )
        };
        if matches!(scenario, NativeAuthScenario::SnapshotDuringLease) {
            runtime.open_mcp_menu().unwrap();
            block_on(runtime.submit_mcp_menu()).unwrap();
            runtime.collect_loop_facts().unwrap();
            assert_eq!(
                snapshot_url().as_deref(),
                Some(url_opener.target.lock().unwrap().as_str())
            );
        }
        let lease_cancel = CancelToken::new();
        let lease = trogonai_harness_cli::ask::mcp_bridge::AskMcpLease::take(
            &runtime.mcp,
            runtime.mcp_seams.as_ref(),
            &lease_cancel,
        )
        .unwrap();
        assert!(runtime.mcp.lock().unwrap().is_none());
        if matches!(scenario, NativeAuthScenario::CompletionDuringLease) {
            may_return.store(true, Ordering::Release);
            wait_done();
            assert!(
                runtime.take_mcp_authentication_completion().unwrap().is_none(),
                "a current lease must postpone completion without losing its owner"
            );
        } else {
            runtime.collect_loop_facts().unwrap();
        }
        if matches!(scenario, NativeAuthScenario::SnapshotDuringLease) {
            assert_eq!(
                snapshot_url().as_deref(),
                Some(url_opener.target.lock().unwrap().as_str())
            );
            let health = runtime.mcp_health_snapshot();
            assert!(health.servers.is_empty());
            let state =
                trogonai_harness_tui::mcp_menu_presentation::McpMenuState::from(&*runtime.mcp_menu.lock().unwrap());
            let view = runtime.mcp_menu_view.lock().unwrap();
            let rows = compose_native_mcp_menu_rows(state, &view, &health, 24, 80);
            let target = url_opener.target.lock().unwrap().clone();
            assert!(rows.join("\n").contains(&format!("\x1b]8;;{target}\x1b\\")));
        }
        drop(lease);
        if matches!(scenario, NativeAuthScenario::CompletionDuringLease) {
            assert!(runtime.take_mcp_authentication_completion().unwrap().is_some());
        } else {
            runtime.collect_loop_facts().unwrap();
            may_return.store(true, Ordering::Release);
            wait_done();
            assert!(runtime.take_mcp_authentication_completion().unwrap().is_some());
        }
        let notices = announcements();
        assert_eq!(
            notices.len(),
            1,
            "a runtime lease must preserve the only manual sign-in action"
        );
        assert!(notices[0].contains(&url_opener.target.lock().unwrap().clone()));
        runtime.collect_loop_facts().unwrap();
        assert_eq!(announcements(), notices);
        assert_eq!(registrations.load(Ordering::SeqCst), 1);
        assert_eq!(url_opener.launches.load(Ordering::SeqCst), 1);
        return;
    }
    let observed_free = mcp_cell.try_lock().is_ok();
    if matches!(scenario, NativeAuthScenario::ReplacementBeforeAnnouncement) {
        block_on(trogonai_harness_mcp::config_store::save_configs_to_path(
            &interactive_files,
            Path::new("/home/test/.trogonai-agent/mcp.json"),
            &[],
        ))
        .unwrap();
        runtime.mcp_on_use.lock().unwrap().invalidate();
        *mcp_cell.lock().unwrap() = Some(McpRuntime::new(INTERACTIVE_ELICITATION));
    }
    if !matches!(scenario, NativeAuthScenario::RetirementDuringStoreLock) {
        runtime.poll_native_mcp_sign_in().unwrap();
        runtime.poll_native_mcp_sign_in().unwrap();
        let transcript = runtime.transcript.lock().unwrap();
        let announcements = transcript
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. }
                    if body.contains("Open the sign-in page") =>
                {
                    Some(body)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        if matches!(scenario, NativeAuthScenario::ReplacementBeforeAnnouncement) {
            assert!(announcements.is_empty());
        } else {
            assert_eq!(announcements.len(), 1);
            assert!(announcements[0].contains(&url_opener.target.lock().unwrap().clone()));
        }
    }
    may_return.store(true, std::sync::atomic::Ordering::Release);

    if matches!(scenario, NativeAuthScenario::RetirementDuringStoreLock) {
        let target = url_opener.target.lock().unwrap().clone();
        let query = target.split_once('?').unwrap().1;
        let parameter = |name: &str| {
            let raw = query
                .split('&')
                .find_map(|part| {
                    let (key, value) = part.split_once('=')?;
                    (key == name).then_some(value)
                })
                .unwrap();
            String::from_utf8(trogonai_harness_mcp::uri::percent_decode(raw)).unwrap()
        };
        let redirect = parameter("redirect_uri");
        let state = parameter("state");
        let (address, path) = redirect.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let mut callback = std::net::TcpStream::connect(address).unwrap();
        callback.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            callback,
            "GET /{path}?code=synthetic-code&state={state} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        callback.read_to_string(&mut response).unwrap();
        assert!(response.contains("200"));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !credential_timer.entered.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "save must reach the held advisory lock"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(credential_dir.read("credentials.json").is_none());
        assert!(
            !runtime
                .mcp_authentication_pending
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .is_done()
        );
        block_on(trogonai_harness_mcp::config_store::save_configs_to_path(
            &interactive_files,
            Path::new("/home/test/.trogonai-agent/mcp.json"),
            &[],
        ))
        .unwrap();
        block_on(AppRuntimeComposition::begin_mcp_reload(&runtime)).unwrap();
        assert!(
            runtime
                .mcp
                .lock()
                .unwrap()
                .as_ref()
                .is_none_or(|runtime| runtime.servers.iter().all(|server| server.config.name != "api")),
            "the removed server is absent while its obsolete save awaits the advisory lock"
        );
        runtime.poll_native_mcp_sign_in().unwrap();
        assert!(runtime.transcript.lock().unwrap().entries().iter().all(|entry| {
                !matches!(entry, trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. } if body.contains("Open the sign-in page"))
            }), "retirement must discard an undelivered announcement");
        credential_dir.release_lock("credentials.lock");
        *credential_timer.released.lock().unwrap() = true;
        credential_timer.wake.notify_all();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let completion = loop {
            if let Some(completion) = runtime.take_mcp_authentication_completion().unwrap() {
                break completion;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the old worker must settle after its lock wait"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(matches!(
            completion,
            trogonai_harness_core::app::McpAuthenticationCompletion::Failed { .. }
        ));
        let reload = loop {
            if let Some(completion) = runtime.take_mcp_reload_completion().unwrap() {
                break completion;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "retirement cleanup must settle after the cancelled authentication returns its server"
            );
            std::thread::yield_now();
        };
        assert_eq!(reload, trogonai_harness_core::app::McpReloadCompletion::Published(None));
        assert!(runtime.mcp.lock().unwrap().is_none());
        assert!(
            credential_dir.read("credentials.json").is_none(),
            "retirement during the advisory lock wait must not persist obsolete credentials"
        );
        return;
    }

    let completion_body = loop {
        runtime
            .collect_loop_facts()
            .expect("the tick loop drains the authentication completion");
        let transcript = runtime.transcript.lock().unwrap();
        if let Some(trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. }) =
            transcript.entries().last()
            && body.starts_with("MCP authentication for 'api' failed:")
        {
            break body.clone();
        }
        drop(transcript);
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    assert!(
        completion_body.starts_with("MCP authentication for 'api' failed:"),
        "a browser that cannot be opened is reported, through the same tick-loop notice \
             upstream surfaces completions with, not silently dropped: {completion_body:?}"
    );

    assert!(
        observed_free,
        "the runtime's Mutex must already be free by the time the browser flow asks to \
             open a URL, proving the wait is not run while the lock is held"
    );
    if matches!(scenario, NativeAuthScenario::ReplacementBeforeAnnouncement) {
        assert!(runtime.mcp.lock().unwrap().as_ref().unwrap().servers.is_empty());
        return;
    }
    let guard = runtime.mcp.lock().unwrap();
    let server = guard
        .as_ref()
        .expect("the runtime is handed back once the authentication attempt settles")
        .servers
        .iter()
        .find(|candidate| candidate.config.name == "api")
        .expect("the server is still configured");
    assert!(
        !server.connecting,
        "the connecting placeholder is replaced by the real server once the worker settles"
    );
}

#[test]
fn the_skills_menu_opens_moves_and_closes_through_a_real_app() {
    for hidden_query in ["$alpha.", "$absent"] {
        let clock = Arc::new(FixedClock::new());
        let timer = Arc::new(FixedTimer::on((*clock).clone()));
        let output = trogonai_harness_host::terminal_output::CapturingTerminalOutput::new();
        let window = trogonai_harness_host::terminal_window::FixedTerminalWindow::new(
            trogonai_harness_types::WindowSize::new(24, 80).expect("valid terminal size"),
        );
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
        let skills_commands = RecordingSkills::default();
        let credits = RecordingCredits::default();
        let notifications = NoopNotifications;
        let agent_stream = StubStream;
        let context = ContextRegistry::new(Arc::new(NoopContextProvider));
        let snapshot_discarder = Arc::new(NativeSnapshotDiscarder::default());
        let tool_registry = builtin_registry("/managed/skills");
        let tracer = Tracer::disabled();
        let mut skill_runtime = trogonai_harness_skills::runtime::SkillRuntime::new();
        skill_runtime.replace_loaded(
            None,
            vec![
                trogonai_harness_skills::skill::Skill::new(
                    trogonai_harness_skills::skill::SkillName::new("alpha").expect("valid skill name"),
                    "the first skill".to_owned(),
                    PathBuf::from("/managed/skills/alpha"),
                    trogonai_harness_skills::contract::SkillSource::WorkspaceTrogonai,
                ),
                trogonai_harness_skills::skill::Skill::new(
                    trogonai_harness_skills::skill::SkillName::new("my.skill").expect("valid skill name"),
                    "the second skill".to_owned(),
                    PathBuf::from("/managed/skills/my.skill"),
                    trogonai_harness_skills::contract::SkillSource::WorkspaceTrogonai,
                ),
            ],
            Vec::new(),
        );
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
            session_menu_choice: Mutex::new(None),
            interrupted_hint: Mutex::new(None),
            writable: Arc::new(Mutex::new(None)),
            image_repair: Arc::new(SessionImageRepair::new(
                home.clone(),
                ImageReader::new(Arc::new(MemoryFileSystem::new())),
            )),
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
            skills: std::sync::Mutex::new(skill_runtime),
            settings_store: None,
            snapshot_discarder: Arc::clone(&snapshot_discarder),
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
            change_tracker: Arc::new(futures_util::lock::Mutex::new(ChangeTracker::new())),
            tool_registry,
            permission_rules: Mutex::new(PermissionRuleSet::default()),
            review_endpoint: trogonai_harness_gateway::GatewayEndpoint::default(),
            workspace_root: PathBuf::from("/workspace"),
            workspace_access: std::sync::Mutex::new(WorkspaceAccess::empty(false)),
            file_workspace: None,
            login_shell: Some(PathBuf::from("/bin/sh")),
            run_queued_prompt: Arc::new(|_, _, _| Ok(())),
            resizes: Mutex::new(None),
            lifecycle_view: Mutex::new(HookRuntimeView::empty()),
            lifecycle_scope: Scope::interactive("."),
            session_hooks: session_hooks::SessionHooks::default(),
            pending_notification_preferences: Mutex::new(None),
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
            startup: Arc::new(Mutex::new(None)),
            pending_skills: Mutex::new(None),
            pending_credential: Mutex::new(None),
            resume_view_admission: std::sync::Mutex::new(None),
            resume_view_refusal: std::sync::Mutex::new(None),
        };

        let mode = trogonai_harness_host::terminal_mode::AlwaysRawTerminalMode;
        let input = trogonai_harness_host::terminal_input::NoTerminalInput;
        let title = trogonai_harness_host::NoTerminalTitle;
        let mut app = InteractiveApp::init(
            &mode,
            &input,
            &output,
            &window,
            &title,
            &tracer,
            InteractiveProviders {
                secrets: &NoSecretStore,
                clipboard: &clipboard,
                devbox: None,
                context: &context,
                workspace_host: None,
                workspace_executor: None,
                mcp_commands: &mcp_commands,
                skills_commands: &skills_commands,
                urls: url_opener.as_ref(),
                credits: &credits,
                agent_stream: &agent_stream,
                title_model: None,
                notifications: &notifications,
                snapshot_discarder: snapshot_discarder.as_ref(),
                environment: &ProcessEnvironment,
                runtime: &runtime,
            },
            env!("CARGO_PKG_VERSION"),
        )
        .expect("a real App initializes over an in-memory host");

        app.open_skills_menu().expect("opening the skills menu succeeds");
        {
            let skills = runtime.skills.lock().unwrap();
            assert!(
                skills.menu().is_active(),
                "the menu must be open after open_skills_menu"
            );
            assert_eq!(skills.menu().selected_index(), 0);
        }

        let moved = app.move_skills_menu(trogonai_harness_types::MenuStep::Next);
        assert!(moved, "two loaded skills give the selection somewhere to move to");
        {
            let skills = runtime.skills.lock().unwrap();
            assert_eq!(
                skills.menu().selected_index(),
                1,
                "moving next from the first of two skills selects the second"
            );
        }

        app.close_skills_menu();
        {
            let skills = runtime.skills.lock().unwrap();
            assert!(
                !skills.menu().is_active(),
                "the menu must be closed after close_skills_menu"
            );
        }
        let mut type_bytes = |bytes: &[u8]| {
            for &byte in bytes {
                app.loop_handle_byte(byte).map_err(|error| error.to_string())?;
            }
            clock.advance(Duration::from_secs(1));
            app.loop_collect_facts().map_err(|error| error.to_string())?;
            while let Some(byte) = app.loop_next_collected_byte() {
                app.loop_handle_byte(byte).map_err(|error| error.to_string())?;
            }
            app.loop_settle_input_delivery_epoch()
                .map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        };
        type_bytes(b"$").expect("a mention opens over advertised skills");
        type_bytes(b"\x1b[B").expect("the visible menu owns Down");
        assert_eq!(runtime.skills.lock().unwrap().menu().selected_index(), 1);
        type_bytes(b"alp").expect("typed mention reaches the composer");
        assert_eq!(runtime.frame.lock().unwrap().composer, "$alp");
        {
            let skills = runtime.skills.lock().unwrap();
            let projection = skills_menu_projection(&skills);
            assert_eq!(projection.item_count(), 1);
            assert_eq!(
                projection.item_at(projection.selected_index).unwrap().name().as_str(),
                "alpha"
            );
            assert_eq!(skills.menu().query(), "alp");
        }
        type_bytes(b"\t").expect("a visible mention completes");
        assert_eq!(runtime.frame.lock().unwrap().composer, "$alpha ");
        assert!(!runtime.skills.lock().unwrap().menu().is_active());
        let draft_bytes = runtime.frame.lock().unwrap().composer.len();
        type_bytes(&vec![127; draft_bytes]).expect("the prior draft is deleted through public input");
        type_bytes(b"$my.sk").expect("a dotted mention reaches the composer");
        assert!(runtime.skills.lock().unwrap().menu_visible());
        type_bytes(b"\r").expect("Enter completes an owned literal dotted name");
        assert_eq!(runtime.frame.lock().unwrap().composer, "$my.skill ");
        assert_eq!(runtime.worker.lock().unwrap().queued_prompt_count(), 0);
        let draft_bytes = runtime.frame.lock().unwrap().composer.len();
        type_bytes(&vec![127; draft_bytes]).expect("the prior draft is deleted through public input");
        type_bytes(hidden_query.as_bytes()).expect("a finished or unmatched mention reaches the composer");
        {
            let skills = runtime.skills.lock().unwrap();
            assert!(!skills_menu_projection(&skills).active);
            assert!(skills.mention_completion().is_none());
        }
        type_bytes(b"\t").expect("a hidden mention does not take Tab");
        assert_eq!(runtime.frame.lock().unwrap().composer, hidden_query);
        type_bytes(b"\r").expect("a hidden mention submits the edited prompt normally");
        let submission = runtime.submission.lock().unwrap();
        assert_eq!(
            submission
                .pending
                .as_ref()
                .expect("ordinary submission retains a pending draft")
                .draft
                .prompt,
            hidden_query
        );
    }
}
#[test]
fn a_later_native_mcp_use_is_not_lost_while_configuration_is_loading() {
    with_native_writable_tool_result_runtime(|runtime| {
        let (started, began) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let gate = Arc::new(Mutex::new(gate));
        let load: LoadMcpRuntimeFn = Arc::new(move |capabilities| {
            started.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(Duration::from_secs(2)).unwrap();
            let mut candidate = McpRuntime::new(capabilities);
            candidate
                .servers
                .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                    trogonai_harness_mcp::contract::ServerConfig {
                        name: "obsolete-check".to_owned(),
                        transport: trogonai_harness_mcp::contract::McpTransport::Http,
                        url: Some("https://example.test/mcp".to_owned()),
                        ..trogonai_harness_mcp::contract::ServerConfig::default()
                    },
                ));
            Ok(Some(candidate))
        });
        runtime.mcp_on_use.lock().unwrap().request(load);
        began.recv_timeout(Duration::from_secs(2)).unwrap();
        runtime.open_mcp_menu().unwrap();
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            runtime.collect_loop_facts().unwrap();
            if !runtime.mcp_on_use.lock().unwrap().pending() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "configuration checks did not finish"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            runtime.mcp.lock().unwrap().as_ref().is_none_or(|current| current
                .servers
                .iter()
                .all(|server| server.config.name != "obsolete-check")),
            "the later menu use must read its own current configuration"
        );
    });
}

#[test]
fn native_frame_keeps_the_announced_session_while_its_writer_is_checked_out() {
    struct SessionEdges {
        name: HandlerName,
        seen: Mutex<Vec<&'static str>>,
    }

    impl Hook for SessionEdges {
        fn name(&self) -> &HandlerName {
            &self.name
        }
    }

    #[async_trait::async_trait]
    impl SessionStartHandler for SessionEdges {
        async fn run(&self, _input: SessionStartInput) -> Result<(), HandlerError> {
            self.seen.lock().unwrap().push("start");
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl SessionEndHandler for SessionEdges {
        async fn run(&self, _input: SessionEndInput) -> Result<(), HandlerError> {
            self.seen.lock().unwrap().push("end");
            Ok(())
        }
    }

    with_native_writable_tool_result_runtime_and_faults(|runtime, faults| {
        let config_deps = trogonai_harness_cli::ask::test_fixtures::TestAskConfigDeps::new();
        let resolver = config_deps.credential_resolver();
        let process: trogonai_harness_cli::ask::run::ProcessQueuedPromptFn<
            trogonai_harness_host::memory::OfflineTransport,
        > = Rc::new(|_, _, _, _, _| Box::pin(async { Ok(()) }));
        let deps = trogonai_harness_cli::ask::test_fixtures::test_prompt_run_deps_with_process(process);
        let mut ctx = trogonai_harness_cli::ask::run::AskContext::new(
            config_deps.config(&resolver),
            deps,
            runtime.workspace_root.clone(),
        );
        ctx.writable = Arc::clone(&runtime.writable);
        assert!(Arc::ptr_eq(&ctx.writable, &runtime.writable));
        let host = SessionHost {
            clock: &runtime.clock_handle,
            timer: runtime.timer.as_ref(),
            entropy: runtime.entropy.as_ref(),
            cancel: &runtime.cancel,
            tracer: &runtime.tracer,
        };
        let append = || {
            let host = &host;
            ctx.with_writable_session(move |mut writable| async move {
                let result = writable
                    .append_event(
                        trogonai_harness_session::Event::RecoveryCheckpointCleared,
                        UnixMillis::new(0),
                        host,
                    )
                    .await;
                (writable, result)
            })
        };
        block_on(append()).expect("the setup event reaches durable storage");
        let before_io = runtime
            .live_session_record()
            .expect("the live session is observable before checkout");
        let edges = Arc::new(SessionEdges {
            name: HandlerName::new("writer-checkout-edges").unwrap(),
            seen: Mutex::new(Vec::new()),
        });
        let mut hooks = HookRuntime::new(Arc::clone(&runtime.tracer));
        hooks
            .register_session_start(Arc::clone(&edges) as Arc<dyn SessionStartHandler>)
            .unwrap();
        hooks
            .register_session_end(Arc::clone(&edges) as Arc<dyn SessionEndHandler>)
            .unwrap();
        AppRuntimeComposition::install_lifecycle_view(runtime, hooks.freeze());
        assert_eq!(*edges.seen.lock().unwrap(), ["start"]);

        let gate = faults.hold_file_sync();
        let mut pending = Box::pin(append());
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(pending.as_mut().poll(&mut context), Poll::Pending));
        assert!(gate.entered(), "actual writer I/O reached file durability");
        assert!(runtime.writable.lock().unwrap().is_none());
        assert!(runtime.session_persistence.lock().unwrap().writable().is_none());
        assert!(runtime.live_session_record().is_none());
        let held_frame = AppRuntimeComposition::flush_requested_frame(runtime, false, false, false);
        let during_io = edges.seen.lock().unwrap().clone();
        gate.release();
        block_on(pending).expect("the original writer completes after gate release");
        held_frame.expect("the native frame flush completes during writer checkout");
        assert_eq!(
            runtime.live_session_record(),
            Some(before_io),
            "the original writer returns with the same identity and resume status"
        );
        AppRuntimeComposition::flush_requested_frame(runtime, false, false, false)
            .expect("the native frame flush completes after writer return");
        let after_return = edges.seen.lock().unwrap().clone();
        runtime.end_session_hooks();
        let ended = edges.seen.lock().unwrap().clone();

        assert_eq!(during_io, ["start"], "WRITER_CHECKOUT_MUST_NOT_END_THE_LIVE_SESSION");
        assert_eq!(
            after_return,
            ["start"],
            "WRITER_RETURN_MUST_NOT_RESTART_THE_SAME_SESSION"
        );
        assert_eq!(ended, ["start", "end"], "explicit end still releases the session");
    });
}

fn last_notice(runtime: &NativeAppRuntimeComposition<'_>) -> String {
    let transcript = runtime.transcript.lock().unwrap();
    let entry = transcript.entries().last().expect("a notice was written");
    match entry {
        trogonai_harness_render::transcript_blocks::TranscriptEntry::SemanticNotice { body, .. } => body.clone(),
        other => panic!("expected a semantic notice, got {other:?}"),
    }
}

#[test]
fn native_undo_restores_a_recorded_change_and_names_the_file() {
    with_native_writable_tool_result_runtime(|runtime| {
        block_on(runtime.files.create_dir_all(Path::new("/workspace"))).expect("workspace directory");
        block_on(runtime.files.write(Path::new("/workspace/note.txt"), b"after\n")).expect("agent edit");
        let change = FileChange::Edited {
            path: PathBuf::from("/workspace/note.txt"),
            previous: trogonai_harness_workspace::Preimage::Contents(b"before\n".to_vec()),
        };
        block_on(async {
            let mut tracker = runtime.change_tracker.lock().await;
            tracker
                .record_observed(std::time::SystemTime::UNIX_EPOCH, change, runtime.files.as_ref())
                .await;
        });

        block_on(AppRuntimeComposition::handle_command(runtime, "/undo")).expect("/undo answers");
        assert_eq!(
            block_on(runtime.files.read(Path::new("/workspace/note.txt"))).expect("the restored file"),
            b"before\n"
        );
        let body = last_notice(runtime);
        assert!(
            body.contains("note.txt") && body.contains("restored"),
            "the undo notice names the file it restored: {body}"
        );
    });
}

#[test]
fn native_undo_leaves_a_later_user_edit_alone_and_gets_past_the_blocked_change() {
    with_native_writable_tool_result_runtime(|runtime| {
        block_on(runtime.files.create_dir_all(Path::new("/workspace"))).expect("workspace directory");
        block_on(runtime.files.write(Path::new("/workspace/older.txt"), b"older agent\n")).expect("older agent edit");
        block_on(runtime.files.write(Path::new("/workspace/note.txt"), b"agent edit\n")).expect("agent edit");
        block_on(async {
            let mut tracker = runtime.change_tracker.lock().await;
            tracker
                .record_observed(
                    std::time::SystemTime::UNIX_EPOCH,
                    FileChange::Edited {
                        path: PathBuf::from("/workspace/older.txt"),
                        previous: trogonai_harness_workspace::Preimage::Contents(b"older original\n".to_vec()),
                    },
                    runtime.files.as_ref(),
                )
                .await;
            tracker
                .record_observed(
                    std::time::SystemTime::UNIX_EPOCH,
                    FileChange::Edited {
                        path: PathBuf::from("/workspace/note.txt"),
                        previous: trogonai_harness_workspace::Preimage::Contents(b"original\n".to_vec()),
                    },
                    runtime.files.as_ref(),
                )
                .await;
        });
        block_on(runtime.files.write(Path::new("/workspace/note.txt"), b"user edit\n")).expect("user edit");

        block_on(AppRuntimeComposition::handle_command(runtime, "/undo")).expect("/undo answers");
        assert_eq!(
            block_on(runtime.files.read(Path::new("/workspace/note.txt"))).expect("the user's file"),
            b"user edit\n",
            "a later user edit is never overwritten"
        );
        assert_eq!(
            block_on(runtime.files.read(Path::new("/workspace/older.txt"))).expect("the older file"),
            b"older agent\n",
            "the blocked record is skipped before an older change is touched"
        );
        let body = last_notice(runtime);
        assert!(
            body.contains("note.txt") && body.contains("changed since"),
            "the notice explains why the change was skipped: {body}"
        );

        block_on(AppRuntimeComposition::handle_command(runtime, "/undo")).expect("/undo answers");
        assert_eq!(
            block_on(runtime.files.read(Path::new("/workspace/older.txt"))).expect("the restored older file"),
            b"older original\n"
        );
        assert_eq!(
            block_on(runtime.files.read(Path::new("/workspace/note.txt"))).expect("the user's file"),
            b"user edit\n"
        );
        let body = last_notice(runtime);
        assert!(
            body.contains("older.txt") && body.contains("restored"),
            "the second undo restores the older change: {body}"
        );
    });
}

#[test]
fn native_undo_of_a_change_never_captured_keeps_the_older_change_undoable() {
    with_native_writable_tool_result_runtime(|runtime| {
        block_on(runtime.files.create_dir_all(Path::new("/workspace"))).expect("workspace directory");
        block_on(runtime.files.write(Path::new("/workspace/older.txt"), b"older agent\n")).expect("older agent edit");
        block_on(async {
            let mut tracker = runtime.change_tracker.lock().await;
            tracker
                .record_observed(
                    std::time::SystemTime::UNIX_EPOCH,
                    FileChange::Edited {
                        path: PathBuf::from("/workspace/older.txt"),
                        previous: trogonai_harness_workspace::Preimage::Contents(b"older original\n".to_vec()),
                    },
                    runtime.files.as_ref(),
                )
                .await;
            tracker.record(
                std::time::SystemTime::UNIX_EPOCH,
                FileChange::Deleted {
                    path: PathBuf::from("/workspace/unread.txt"),
                    previous: trogonai_harness_workspace::Preimage::Uncaptured,
                },
            );
        });

        block_on(AppRuntimeComposition::handle_command(runtime, "/undo")).expect("/undo answers");
        let body = last_notice(runtime);
        assert!(
            body.contains("unread.txt") && body.contains("never captured"),
            "the notice names the change that cannot be undone: {body}"
        );
        assert_eq!(
            block_on(runtime.change_tracker.lock()).len(),
            1,
            "only the change that could not be undone is dropped"
        );

        block_on(AppRuntimeComposition::handle_command(runtime, "/undo")).expect("/undo answers");
        assert_eq!(
            block_on(runtime.files.read(Path::new("/workspace/older.txt"))).expect("the restored older file"),
            b"older original\n"
        );
    });
}

#[test]
fn a_failed_fork_keeps_the_sessions_undo_history() {
    with_native_writable_tool_result_runtime(|runtime| {
        block_on(async {
            runtime.change_tracker.lock().await.record(
                std::time::SystemTime::UNIX_EPOCH,
                FileChange::Written {
                    path: PathBuf::from("/workspace/note.txt"),
                    previous: trogonai_harness_workspace::Preimage::Absent,
                },
            );
        });
        let source = runtime.live_session_id().expect("a live session");

        let forked = block_on(runtime.fork_live_session(
            &source,
            trogonai_harness_session::fork::ForkTurn::new(99).expect("a prompt position"),
        ));

        assert!(forked.is_err(), "a session with no 99th prompt cannot be forked there");
        assert_eq!(
            runtime.live_session_id(),
            Some(source),
            "the current session stays active"
        );
        assert_eq!(
            block_on(runtime.change_tracker.lock()).len(),
            1,
            "a failed fork leaves the current session's undo history alone"
        );
    });
}
