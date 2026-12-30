//! Unit tests for the `ask::run` module.

/// A registry of the real file-tool components serving `names`, admitted to
/// `root` and reaching it through `files`: the file tools are components,
/// never native code.
fn file_component_registry(
    names: &[&str],
    root: &str,
    files: &trogonai_harness_host::memory::MemoryFileSystem,
) -> trogonai_harness_tooling::Registry {
    let mut registry = trogonai_harness_tooling::Registry::new();
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut registry,
            names,
            std::path::Path::new(root),
            Arc::new(files.clone()),
            Arc::new(files.clone()),
        ),
        "the file tools are components; run mise run harness:components"
    );
    registry
}

#[test]
fn a_live_turn_is_scoped_to_the_interactive_session_it_belongs_to() {
    let session = SessionId::new("session-9").expect("a session id");
    let scope = super::live_scope(std::path::Path::new("/workspace"), Some(session.clone()));
    assert_eq!(scope.kind(), ScopeKind::Interactive);
    assert_eq!(scope.session(), Some(&session));
    assert_eq!(scope.workspace_root(), std::path::Path::new("/workspace"));
    let unsaved = super::live_scope(std::path::Path::new("/workspace"), None);
    assert_eq!(unsaved.kind(), ScopeKind::Interactive);
    assert_eq!(unsaved.session(), None);
}

use std::cell::{Cell, RefCell};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use trogonai_harness_agent::parallel_execution::InnerToolUsageSink as _;
use trogonai_harness_mcp::server_runtime::{catalog::McpServerConfig, server::McpServer};
use trogonai_harness_session::{RecoveryCheckpoint, RecoveryCheckpointDisposition, TurnAuthority};
use trogonai_harness_types::ProviderId;
use trogonai_harness_types::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;

use super::*;
use crate::ask::test_fixtures::ScriptedAskConfigDeps;
use crate::ask::test_fixtures::SharedScriptedTransport;
use crate::ask::test_fixtures::StartupCancellationStage;
use trogonai_harness_agent::finalization::PromptOutcome;
use trogonai_harness_agent::finalization::TurnClosing;
use trogonai_harness_config::settings_store::{CommitFailure, LegacyCleanup, StoreError};
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_contracts::RuleDecision;
use trogonai_harness_contracts::hook::ScopeKind;
use trogonai_harness_host::{Command, ExitStatus, ProcessError, ProcessOutput, ProcessSpawn};
use trogonai_harness_permissions::PermissionRule;
use trogonai_harness_tooling::CAPABILITY_SEARCH;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;

/// A torn conversation-v4 session, as an earlier `trogonai` would have left it
/// mid-write: one closed turn, then a second one cut off inside its
/// `turn_completed` frame, with no trailing newline.
const TORN_SESSION: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const TORN_SESSION_MANIFEST: &str = concat!(
    r#"{"schema_version":4,"id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","#,
    r#""origin_workspace_root":"/tmp/trogonai-test","workspace_root":"/tmp/trogonai-test","#,
    r#""created_at_ms":1700000000000,"updated_at_ms":1700000060000,"#,
    r#""conversation_language":"en","provider":"gateway","model":"r-model","#,
    r#""effort":"auto","fast_mode":false,"title":"left running when trogonai stopped"}"#,
);
const TORN_SESSION_EVENTS: &str = concat!(
    r#"{"schema_version":2,"seq":1,"timestamp_ms":1700000060000,"event":{"user":{"text":"what does the log say","images":[],"work_id":null}}}"#,
    "\n",
    r#"{"schema_version":2,"seq":2,"timestamp_ms":1700000060000,"event":{"assistant":{"text":"it says the session resumed","provider_replay":null}}}"#,
    "\n",
    r#"{"schema_version":2,"seq":3,"timestamp_ms":1700000060000,"event":{"turn_completed":{"files":[],"turn_summary":null}}}"#,
    "\n",
    r#"{"schema_version":2,"seq":4,"timestamp_ms":1700000060000,"event":{"user":{"text":"and the second turn","images":[],"work_id":null}}}"#,
    "\n",
    r#"{"schema_version":2,"seq":5,"timestamp_ms":1700000060000,"event":{"assistant":{"text":"the second turn is here too","provider_replay":null}}}"#,
    "\n",
    r#"{"schema_version":2,"seq":6,"timestamp_ms":1700000060000,"event":{"turn_completed":{"files":[],"turn_summa"#,
);

/// A [`ProcessQueuedPromptFn`] that saves its turn the way a live turn
/// does: through [`AskContext::propagate_history_turn`], not by calling
/// `trogonai-harness-session` directly. A store failure there surfaces as this
/// double's own error, the same way a real turn's would.
fn saving_process_queued_prompt(
    assistant_text: &'static str,
) -> ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> {
    Rc::new(move |ctx, _sink, _lifecycle, _cfg, job| {
        Box::pin(async move {
            let prompt = job.prompt.clone();
            ctx.propagate_history_turn(AssistantHistoryTurn::new(UserTurn::new(prompt), assistant_text).into())
                .await
                .map_err(|error| ProcessQueuedPromptError {
                    message: error.to_string(),
                })
        })
    })
}

/// Runs `trogonai-agent ask --json --resume-id <TORN_SESSION> <prompt>` through
/// [`run_with_deps`], the same entry point the `trogonai-agent` binary calls, and
/// hands back the JSON document it wrote to standard output.
fn run_resuming_torn_session(
    home: &Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    clock: &trogonai_harness_host::memory::FixedClock,
    process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport>,
    prompt: &str,
) -> serde_json::Value {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    // A seeded resume needs `configured_model` set, or `initialize_session_stores`
    // refuses the empty model before it ever gets to resuming anything.
    deps.load_startup_state =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    deps.home_dir = Some(Arc::clone(home));
    // `test_prompt_run_deps` hands back its own clock pinned at the Unix
    // epoch. `TORN_SESSION_MANIFEST` is seeded with a `created_at_ms` far
    // later than that (an already-on-disk session, the way a real one
    // would look), so a live commit stamped with the epoch-pinned clock
    // would claim to have happened before the session it is writing to
    // was even created. Use the caller's clock, already advanced past the
    // manifest's timestamps, so this run's own writes land after them the
    // way a real resume's would.
    deps.clock = Arc::new(clock.clone());
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    run_with_deps(
        &[
            "--json".to_owned(),
            "--resume-id".to_owned(),
            TORN_SESSION.to_owned(),
            prompt.to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the run reports a failed save rather than raising one");

    serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object")
}

/// Reads back what `TORN_SESSION` holds under `home`, the way a later
/// `trogonai` reading the store directly would, independent of what any run
/// above believed it saved.
fn read_back_torn_session_turns(
    home: &Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    read_back: &ReadBackHost,
) -> Vec<trogonai_harness_types::history::HistoryTurn> {
    let store = read_back_store(home);
    futures_executor::block_on(store.load_read_only(
        &trogonai_harness_types::SessionId::new(TORN_SESSION).expect("a session id"),
        &trogonai_harness_session::ResumeOptions::default(),
        &read_back.host(),
    ))
    .expect("the session reads back")
    .history
    .turns()
    .to_vec()
}

/// Session recovery and failed persistence through the application,
/// including a later successful save, end to end and through the same
/// entry point the `trogonai-agent` binary uses: [`run_with_deps`].
///
/// A session left with a torn tail is recovered on `--resume-id`, with
/// its one closed turn intact and a fresh save landing beside it. Then a
/// save is made to fail through the host store itself (a
/// [`trogonai_harness_host::private_state::memory::Faults`] fault, not a real failure
/// condition), and the run reports the failure rather than claiming
/// success; what was already saved survives the refusal untouched. Then
/// the store heals and a later save succeeds, proving the failed
/// attempt did not poison the session into a save that is wrong or a
/// no-op: the recovered turn and both successful saves all land.
#[test]
fn a_run_recovers_a_torn_session_survives_a_failed_save_and_a_later_save_lands_both() {
    let home = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let durable = home.put_dir(
        trogonai_harness_types::Profile::DIR_NAME,
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let sessions = durable.put_dir(
        trogonai_harness_types::Profile::SESSIONS_DIR,
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    // An isolated directory, so a fault armed on the session's own store
    // fails only this session's writes, not the sessions directory a
    // fresh resume also has to open.
    let session_dir = sessions.put_isolated_dir(TORN_SESSION, trogonai_harness_host::Mode::PRIVATE_DIR);
    session_dir.put_file(
        trogonai_harness_session::log_markers::MANIFEST_FILE,
        TORN_SESSION_MANIFEST.as_bytes().to_vec(),
        trogonai_harness_host::Mode::PRIVATE_FILE,
    );
    session_dir.put_file(
        trogonai_harness_session::log_markers::EVENTS_FILE,
        TORN_SESSION_EVENTS.as_bytes().to_vec(),
        trogonai_harness_host::Mode::PRIVATE_FILE,
    );
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> = home;
    let read_back = ReadBackHost::new();
    // `TORN_SESSION_MANIFEST` claims to already be on disk as of
    // `created_at_ms`/`updated_at_ms` 1700000000000/1700000060000; a
    // fresh clock pinned at the Unix epoch would make every save below
    // look like it happened decades before the session it is writing to
    // was created. Start this shared clock past the manifest's own
    // timestamps, the way a real resume's wall clock would be.
    let clock = trogonai_harness_host::memory::FixedClock::new();
    clock.advance(std::time::Duration::from_millis(1_700_000_100_000));

    // 1. Recovery through the app: resuming past the torn tail keeps the
    // one closed turn, and this run's own save lands right beside it.
    let first = run_resuming_torn_session(
        &home,
        &clock,
        saving_process_queued_prompt("first new turn after recovery"),
        "continuing",
    );
    assert_eq!(first["exit_code"], 0);
    assert!(first.get("error").is_none());

    let turns = read_back_torn_session_turns(&home, &read_back);
    assert_eq!(turns.len(), 2, "the recovered turn plus the first save");
    assert_eq!(turns[0].assistant_text(), Some("it says the session resumed"));
    assert_eq!(turns[1].assistant_text(), Some("first new turn after recovery"));

    // 2. A save that fails: the host store this session lives in
    // refuses, and the run says so rather than pretending it saved.
    // A plain turn commit fsyncs the events file it just wrote to, not
    // the directory: `confirm_namespace_if_required`'s directory sync
    // (and the log-generation-replace's) only run on a namespace rebind
    // or compaction, neither of which a same-workspace, same-language
    // turn commit triggers. `fail_dir_sync` would arm a fault this
    // write never reaches; `fail_file_sync` is the one it actually
    // exercises.
    session_dir.faults().fail_file_sync();
    clock.advance(std::time::Duration::from_secs(1));
    let second = run_resuming_torn_session(
        &home,
        &clock,
        saving_process_queued_prompt("a turn the store will not keep"),
        "a prompt the store cannot save",
    );
    assert_eq!(second["exit_code"], 1);
    assert!(
        second.get("error").is_some(),
        "a failed save is reported on the result, not swallowed as success"
    );

    let turns = read_back_torn_session_turns(&home, &read_back);
    assert_eq!(
        turns.len(),
        2,
        "a failed save neither loses what was already saved nor lands its own turn"
    );
    assert_eq!(turns[0].assistant_text(), Some("it says the session resumed"));
    assert_eq!(turns[1].assistant_text(), Some("first new turn after recovery"));

    // 3. A later save succeeds: the failed attempt did not poison the
    // session, so this save lands rather than coming out wrong or a
    // no-op.
    session_dir.faults().heal();
    clock.advance(std::time::Duration::from_secs(1));
    let third = run_resuming_torn_session(
        &home,
        &clock,
        saving_process_queued_prompt("a turn after the store healed"),
        "a prompt the store can finally save",
    );
    assert_eq!(third["exit_code"], 0);
    assert!(third.get("error").is_none());

    let turns = read_back_torn_session_turns(&home, &read_back);
    assert_eq!(
        turns.len(),
        3,
        "the recovered turn and both successful saves, and nothing from the failed one"
    );
    assert_eq!(turns[0].assistant_text(), Some("it says the session resumed"));
    assert_eq!(turns[1].assistant_text(), Some("first new turn after recovery"));
    assert_eq!(turns[2].assistant_text(), Some("a turn after the store healed"));
}

/// The recording double every `run_prompt_internal` test below drives its
/// turn through: it keeps the [`QueuedPrompt`] it was handed and reports
/// success, so the assertions can read what the run decided to queue.
fn recording_process_queued_prompt() -> (
    ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport>,
    Rc<RefCell<Option<QueuedPrompt>>>,
) {
    let seen = Rc::new(RefCell::new(None));
    let recorder = Rc::clone(&seen);
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(move |_ctx, _sink, _lifecycle, _runtime_config, prompt: QueuedPrompt| {
            *recorder.borrow_mut() = Some(prompt);
            Box::pin(std::future::ready(Ok(())))
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    (process, seen)
}

fn recovery_checkpoint_with(text: &str, images: Vec<ImageAttachment>) -> RecoveryCheckpoint {
    let mut user = trogonai_harness_types::UserTurn::new(text);
    user.images = images;
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: std::num::NonZeroU64::new(7).expect("a nonzero turn id"),
        user,
        assistant_source: trogonai_harness_session::DurableBytes::new(Vec::new()),
        execution: trogonai_harness_types::ExecutionMemory::default(),
        cause: trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted,
        action: trogonai_harness_types::ModelRecoveryAction::Paused,
        tool_state: trogonai_harness_session::RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("r-model").expect("a model name")),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: trogonai_harness_session::ProviderAttempts::new(
            std::num::NonZeroUsize::new(3).expect("a nonzero attempt budget"),
        ),
    }
}

/// An `initialize_session_stores` double that opens a real in-memory
/// writable session carrying `checkpoint`, so the `--continue-recovery`
/// branch reads a checkpoint the way a resumed run would.
fn test_session_stores_holding(
    checkpoint: Option<RecoveryCheckpoint>,
) -> InitializeSessionStoresFn<trogonai_harness_host::memory::OfflineTransport> {
    test_session_stores_over(
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        ),
        checkpoint,
    )
}

/// The same double, over a directory the caller keeps a handle to, so a
/// test can read back what the run wrote there once it has closed.
fn test_session_stores_over(
    sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    checkpoint: Option<RecoveryCheckpoint>,
) -> InitializeSessionStoresFn<trogonai_harness_host::memory::OfflineTransport> {
    test_session_stores_preparing(sessions, move |state| {
        state.recovery_checkpoint = checkpoint.clone();
    })
}

/// The same double, opening a session `prepare` has already written to.
fn test_session_stores_preparing(
    sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    prepare: impl Fn(&mut trogonai_harness_session::DurableSessionState) + 'static,
) -> InitializeSessionStoresFn<trogonai_harness_host::memory::OfflineTransport> {
    Rc::new(move |ctx| {
        let mut state = trogonai_harness_session::DurableSessionState::new(
            test_session_id(),
            trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
            trogonai_harness_types::UnixMillis::new(0),
            trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").expect("a model name")),
        );
        prepare(&mut state);
        let root = trogonai_harness_session::root::SessionsRoot::over(
            trogonai_harness_host::private_state::PrivateStore::new(Arc::clone(&sessions)),
            "/home/ada",
            trogonai_harness_session::log_markers::OpenMode::Writable,
        );
        Box::pin(async move {
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    })
}

/// Starts `state` under `root` the way the shipped store does, with the store its tool results go to.
async fn start_in_memory(
    root: &trogonai_harness_session::root::SessionsRoot,
    state: trogonai_harness_session::DurableSessionState,
    options: &trogonai_harness_session::log::Options,
    host: &trogonai_harness_session::writable::SessionHost<'_>,
) -> NativeWritableSession {
    let mut writable = root
        .start_conversation_session(state, options, host)
        .await
        .expect("a fresh in-memory session starts writable");
    trogonai_harness_session::start::attach_loaded_writable_child_capability(root.display_root(), &mut writable)
        .await
        .expect("a fresh in-memory session takes a tool result store");
    NativeWritableSession::from_conversation(writable)
}

/// The one session every store double above opens.
fn test_session_id() -> trogonai_harness_types::SessionId {
    trogonai_harness_types::SessionId::new("s1").expect("a static session id")
}

/// The session written under `sessions`, read back the way a later `trogonai`
/// would read it.
fn read_back_state(
    sessions: &Arc<dyn trogonai_harness_host::PrivateDirHandle>,
) -> trogonai_harness_session::DurableSessionState {
    #[derive(Debug)]
    struct NoMigration;

    #[async_trait::async_trait]
    impl trogonai_harness_session::migration::MigrationSettings for NoMigration {
        async fn for_workspace(
            &self,
            _workspace_root: &trogonai_harness_session::layout::WorkspaceRoot,
        ) -> trogonai_harness_session::DurableSessionPreferences {
            trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").expect("a model name"))
        }
    }

    struct NoEntropy;

    impl Entropy for NoEntropy {
        fn fill(&self, bytes: &mut [u8]) {
            bytes.fill(3);
        }
    }

    let store = trogonai_harness_session::store::SessionStore::new(
        trogonai_harness_session::root::SessionsRoot::over(
            trogonai_harness_host::private_state::PrivateStore::new(Arc::clone(sessions)),
            "/home/ada",
            trogonai_harness_session::log_markers::OpenMode::ReadOnly,
        ),
        trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
        Arc::new(NoMigration),
    );
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let timer = trogonai_harness_host::memory::FixedTimer::on(clock.clone());
    let clock: Arc<dyn Clock> = Arc::new(clock);
    let entropy = NoEntropy;
    let cancel = trogonai_harness_host::CancelToken::new();
    let tracer = Arc::new(trogonai_harness_host::Tracer::disabled());
    let host = trogonai_harness_session::writable::SessionHost {
        clock: &clock,
        timer: &timer,
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };

    futures_executor::block_on(store.load_read_only(
        &test_session_id(),
        &trogonai_harness_session::store_types::ResumeOptions {
            allow_large_legacy: false,
            seed_preferences: None,
            log: trogonai_harness_session::log::Options::default(),
            keep_recorded_workspace: false,
        },
        &host,
    ))
    .expect("the session the run opened reads back")
}

fn run_options_for(
    deps: RunDeps<trogonai_harness_host::memory::OfflineTransport>,
    continue_recovery: bool,
    save_session: bool,
) -> RunOptions<trogonai_harness_host::memory::OfflineTransport> {
    RunOptions {
        offered_tools: offered_tools::OfferedTools::Every,
        provider_override: None,
        run_settings: trogonai_harness_config::settings_registry::RunSettings::default(),
        service_tier_override: None,
        output_mode: OutputMode::Quiet,
        images: Vec::new(),
        command_timeout_ms: None,
        save_session,
        no_skills: false,
        resume_target: None,
        color_enabled: false,
        continue_recovery,
        recovery_source_already_presented: false,
        model_override: None,
        effort_override: None,
        fast_override: None,
        provider_routing: trogonai_harness_types::ProviderRoutingOverride::default(),
        prompt_permissions: false,
        permission_rules: Vec::new(),
        contract: None,
        time_limit: None,
        deps,
    }
}

/// A [`WriteFn`] that keeps everything written through it, so a test can
/// read what a run put on standard output or standard error.
fn capturing_write() -> (WriteFn, Arc<Mutex<String>>) {
    let captured = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&captured);
    let write: WriteFn = Arc::new(move |text| {
        sink.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_str(text);
        Ok(())
    });
    (write, captured)
}

/// A [`RunDeps`] whose session initialization refuses the way a one-off
/// child does, with standard output and standard error captured.
fn one_off_refusing_deps() -> (
    RunDeps<trogonai_harness_host::memory::OfflineTransport>,
    Arc<Mutex<String>>,
    Arc<Mutex<String>>,
) {
    let (process, _seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    deps.initialize_session_stores = crate::ask::test_fixtures::test_deny_one_off_session_stores();
    (deps, stdout, stderr)
}

#[test]
fn a_one_off_child_refusal_is_explained_on_standard_error() {
    let (deps, _stdout, stderr) = one_off_refusing_deps();
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(&["what next".to_owned()], config_deps.config(&resolver), deps)
        .expect("the refusal is explained rather than raised");

    assert_eq!(code, 1);
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "trogonai-agent ask: one-off child sessions cannot accept additional prompts; create a persistent \
             child to continue the conversation\n"
    );
}

fn read_back_store(
    home: &Arc<dyn trogonai_harness_host::PrivateDirHandle>,
) -> trogonai_harness_session::store::SessionStore {
    #[derive(Debug)]
    struct NoMigration;

    #[async_trait::async_trait]
    impl trogonai_harness_session::migration::MigrationSettings for NoMigration {
        async fn for_workspace(
            &self,
            _workspace_root: &trogonai_harness_session::layout::WorkspaceRoot,
        ) -> trogonai_harness_session::DurableSessionPreferences {
            trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("model").expect("a model name"))
        }
    }

    let root = futures_executor::block_on(trogonai_harness_session::root::SessionsRoot::from_home(
        home.as_ref(),
        "/tmp/trogonai-test",
        trogonai_harness_session::log_markers::OpenMode::Writable,
    ))
    .expect("the home a saving run wrote under opens again");
    trogonai_harness_session::store::SessionStore::new(
        root,
        trogonai_harness_session::layout::WorkspaceRoot::new("/tmp/trogonai-test").expect("an absolute workspace root"),
        Arc::new(NoMigration),
    )
}

/// A [`LegacyImageRepair`] that repairs nothing, for a read-back that has
/// no legacy images to carry over.
struct NoImageRepair;

#[async_trait::async_trait(?Send)]
impl trogonai_harness_session::resume::LegacyImageRepair for NoImageRepair {
    async fn capture(
        &self,
        _images_dir: &std::path::Path,
        _attachment: &trogonai_harness_types::ImageAttachment,
    ) -> Result<trogonai_harness_types::ImageAttachment, trogonai_harness_images::snapshot::SnapshotUnavailableError>
    {
        Err(trogonai_harness_images::snapshot::SnapshotUnavailableError)
    }

    async fn discard(&self, _snapshot_id: &str) {}
}

/// A [`SessionHost`](trogonai_harness_session::writable::SessionHost)'s owned parts, so
/// a read-back can borrow them for the length of one call.
struct ReadBackHost {
    clock: Arc<dyn Clock>,
    timer: trogonai_harness_host::memory::FixedTimer,
    entropy: trogonai_harness_host::memory::FixedEntropy,
    cancel: trogonai_harness_host::CancelToken,
    tracer: Arc<trogonai_harness_host::Tracer>,
}

impl ReadBackHost {
    pub fn new() -> Self {
        let clock = trogonai_harness_host::memory::FixedClock::new();
        let timer = trogonai_harness_host::memory::FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer,
            entropy: trogonai_harness_host::memory::FixedEntropy::zeroed(),
            cancel: trogonai_harness_host::CancelToken::new(),
            tracer: Arc::new(trogonai_harness_host::Tracer::disabled()),
        }
    }

    fn host_wait(&self) -> trogonai_harness_session::HeldCommitWait {
        trogonai_harness_session::HeldCommitWait {
            within: std::time::Duration::ZERO,
            clock: Arc::clone(&self.clock),
            timer: Arc::new(self.timer.clone()),
            cancel: self.cancel.clone(),
        }
    }

    fn host(&self) -> trogonai_harness_session::writable::SessionHost<'_> {
        trogonai_harness_session::writable::SessionHost {
            clock: &self.clock,
            timer: &self.timer,
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

/// Writes one session under `home` the way an earlier run would have, so a
/// `--resume-id` run has something to resume.
fn seed_session(home: &Arc<dyn trogonai_harness_host::PrivateDirHandle>, id: &str) {
    let root = futures_executor::block_on(trogonai_harness_session::root::SessionsRoot::from_home(
        home.as_ref(),
        "/tmp/trogonai-test",
        trogonai_harness_session::log_markers::OpenMode::Writable,
    ))
    .expect("an in-memory home opens for writing");
    let read_back = ReadBackHost::new();
    let state = crate::ask::test_fixtures::test_ask_durable_state("/tmp/trogonai-test", id);
    let session = futures_executor::block_on(root.start_conversation_session(
        state,
        &trogonai_harness_session::log::Options::default(),
        &read_back.host(),
    ))
    .expect("a fresh in-memory session starts writable");
    drop(session);
}

#[test]
fn a_rejected_credential_leaves_the_session_it_opened_behind() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_unauthorized(),
    );
    deps.load_startup_state =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    let home = crate::ask::test_fixtures::test_save_under_memory_home(&mut deps);
    deps.discard_pristine_session = Rc::new(|ctx, session| discard_pristine_session_default(ctx, session));
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a rejected credential is reported rather than raised");

    assert_eq!(code, 3);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["session_id"], "");
    assert_eq!(document["steps"], 0);
    assert_eq!(document["tool_calls"].as_array().map(Vec::len), Some(0));
    assert!(document.get("auth_failure").is_some());

    let store = read_back_store(&home);
    let read_back = ReadBackHost::new();
    let sessions = futures_executor::block_on(trogonai_harness_session::listing::list(&store, &read_back.host()));
    assert!(
        sessions.is_empty(),
        "a session that said nothing but a refused credential is not worth keeping"
    );
    let refused = futures_executor::block_on(store.resume_target_for_write(
        &trogonai_harness_session::ResumeTarget::Last,
        &trogonai_harness_session::ResumeOptions::default(),
        &NoImageRepair,
        &read_back.host_wait(),
        &read_back.host(),
    ))
    .expect_err("there is no last session to resume");
    assert_eq!(refused.name(), "NoSavedSessions");
}

#[test]
fn a_failed_turn_worth_keeping_keeps_the_session_it_opened() {
    #[derive(Debug)]
    enum Kind {
        Resumed,
        CommittedHistory,
        ToolStarted,
        GenericFailure,
    }

    struct Case {
        kind: Kind,
        process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport>,
        expected_history_len: usize,
        expected_steps: u64,
        expected_code: u8,
    }

    let cases = [
        Case {
            kind: Kind::Resumed,
            process: crate::ask::test_fixtures::test_process_queued_prompt_unauthorized(),
            expected_history_len: 0,
            expected_steps: 0,
            expected_code: 3,
        },
        Case {
            kind: Kind::CommittedHistory,
            process: crate::ask::test_fixtures::test_process_queued_prompt_unauthorized_then_history(),
            expected_history_len: 1,
            expected_steps: 0,
            expected_code: 3,
        },
        Case {
            kind: Kind::ToolStarted,
            process: crate::ask::test_fixtures::test_process_queued_prompt_tool_then_unauthorized(),
            expected_history_len: 0,
            expected_steps: 1,
            expected_code: 3,
        },
        Case {
            kind: Kind::GenericFailure,
            process: crate::ask::test_fixtures::test_process_queued_prompt_http_413(),
            expected_history_len: 0,
            expected_steps: 0,
            expected_code: 4,
        },
    ];

    for case in cases {
        let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(case.process);
        deps.load_startup_state =
            Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
        let home = crate::ask::test_fixtures::test_save_under_memory_home(&mut deps);
        let probe = crate::ask::test_fixtures::DiscardProbe::new(
            trogonai_harness_session::pristine::PristineDiscardDisposition::Indeterminate,
        );
        deps.discard_pristine_session = probe.discard_pristine_session_fn();
        let (write_stdout, stdout) = capturing_write();
        let (write_stderr, _stderr) = capturing_write();
        deps.write_stdout = write_stdout;
        deps.write_stderr = write_stderr;
        if matches!(case.kind, Kind::Resumed) {
            seed_session(&home, "cli-protected-resume");
        }
        let args: Vec<String> = match case.kind {
            Kind::Resumed => vec![
                "--json".to_owned(),
                "--resume-id".to_owned(),
                "cli-protected-resume".to_owned(),
                "hello".to_owned(),
            ],
            Kind::CommittedHistory | Kind::ToolStarted | Kind::GenericFailure => {
                vec!["--json".to_owned(), "hello".to_owned()]
            }
        };
        let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
        let resolver = config_deps.credential_resolver();

        let code = run_with_deps(&args, config_deps.config(&resolver), deps).expect("the run reports");

        assert_eq!(code, case.expected_code, "{:?}", case.kind);
        assert_eq!(
            probe.calls(),
            0,
            "a session with something in it is never offered for discard"
        );
        let document: serde_json::Value = serde_json::from_str(
            stdout
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str(),
        )
        .expect("the run wrote one JSON object");
        let session_id = document["session_id"].as_str().expect("session_id is a string");
        assert!(!session_id.is_empty());
        assert_eq!(document["steps"], case.expected_steps);

        let store = read_back_store(&home);
        let read_back = ReadBackHost::new();
        let loaded = futures_executor::block_on(store.load_read_only(
            &trogonai_harness_types::SessionId::new(session_id).expect("a session id"),
            &trogonai_harness_session::ResumeOptions::default(),
            &read_back.host(),
        ))
        .expect("the session the run kept is still readable");
        assert_eq!(loaded.history.len(), case.expected_history_len);
    }
}

#[test]
fn a_raised_prompt_failure_keeps_the_session_the_auth_fact_was_written_to() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_unauthorized_then_error(),
    );
    deps.load_startup_state =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    let home = crate::ask::test_fixtures::test_save_under_memory_home(&mut deps);
    let probe = crate::ask::test_fixtures::DiscardProbe::new(
        trogonai_harness_session::pristine::PristineDiscardDisposition::Discarded,
    );
    deps.discard_pristine_session = probe.discard_pristine_session_fn();
    let (write_stdout, _stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let error = run_with_deps(&["hello".to_owned()], config_deps.config(&resolver), deps)
        .expect_err("a raw run raises the failure the turn ended on");

    assert_eq!(error.to_string(), "InjectedPromptFailure");
    assert_eq!(
        probe.calls(),
        0,
        "a session holding an auth fact is not offered for discard"
    );
    let store = read_back_store(&home);
    let read_back = ReadBackHost::new();
    let sessions = futures_executor::block_on(trogonai_harness_session::listing::list(&store, &read_back.host()));
    assert_eq!(sessions.len(), 1);
}

#[test]
fn an_unfinished_discard_still_reports_the_session_it_could_not_remove() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_unauthorized(),
    );
    deps.load_startup_state =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    let home = crate::ask::test_fixtures::test_save_under_memory_home(&mut deps);
    let probe = crate::ask::test_fixtures::DiscardProbe::new(
        trogonai_harness_session::pristine::PristineDiscardDisposition::Indeterminate,
    );
    deps.discard_pristine_session = probe.discard_pristine_session_fn();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a rejected credential is reported rather than raised");

    assert_eq!(code, 3);
    assert_eq!(probe.calls(), 1);
    assert!(
        probe.borrowers_detached(),
        "nothing still borrows the session a discard is offered"
    );
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "trogonai-agent ask: AI_GATEWAY_API_KEY authentication failed \u{b7} HTTP 401\n"
    );
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert!(document.get("error").is_none(), "an auth failure is not a prompt error");
    assert_eq!(document["exit_code"], 3);
    assert_eq!(
        document["output"],
        "AI_GATEWAY_API_KEY authentication failed \u{b7} HTTP 401\n"
    );
    let session_id = document["session_id"].as_str().expect("session_id is a string");
    assert!(
        !session_id.is_empty(),
        "a discard nobody can confirm leaves the id it was aiming at reportable"
    );

    let store = read_back_store(&home);
    let read_back = ReadBackHost::new();
    let loaded = futures_executor::block_on(store.load_read_only(
        &trogonai_harness_types::SessionId::new(session_id).expect("a session id"),
        &trogonai_harness_session::ResumeOptions::default(),
        &read_back.host(),
    ))
    .expect("an indeterminate discard leaves the session where it was");
    assert_eq!(loaded.history.len(), 0);
}

#[test]
/// The tests above (`a_raised_prompt_failure_keeps_the_session_the_auth_fact_was_written_to`,
/// `an_unfinished_discard_still_reports_the_session_it_could_not_remove`)
/// exercise what happens *after* a credential existed and a later HTTP
/// call rejected it; both inject that failure through a scripted
/// `process` closure standing in for `process_queued_prompt_default`,
/// so neither one runs the actual credential-resolution code real users
/// go through. This test drives that instead: `startup.credential` is
/// computed by calling `trogonai_harness_agent::startup_state::load_startup_state`
/// itself, the same production function `run::load_startup_from_process`
/// calls in real headless `trogonai-agent ask`, over a resolver this test builds
/// itself (not `TestAskConfigDeps::credential_resolver()`, whose fields
/// are private) so the one environment variable a credential can come
/// from is this test's own, sabotage-controllable
/// [`trogonai_harness_host::MapEnvironment`] rather than something borrowed. With
/// nothing put into it, and nothing else configured (no stored OAuth
/// session, no secret-store key, no configured provider), the
/// resolution to "no credential" is measured rather than assumed. If it
/// found a credential, that would mean this test's fixture was wrong,
/// not that authentication was exercised, which is why that is asserted
/// before the run rather than after.
///
/// The `process` closure panics if ever invoked, which makes the wrong
/// answer structurally impossible to miss: `run_prompt_internal_with_live_state`
/// (`ask/run.rs`) checks `startup.credential.is_none()` and returns
/// `missing_credential_result` before `AskContext` is even built, so a
/// passing run here proves the turn loop never started, not merely that
/// some assertion about it happened to hold. (That function in fact
/// checks this twice, once early and once again unconditionally further
/// down; a sabotage of either check alone leaves the other standing, so
/// the counterfactual for this test cuts the *input* the resolver reads
/// -- putting `AI_GATEWAY_API_KEY` into this same `MapEnvironment` --
/// rather than either production gate.)
fn a_run_with_no_resolvable_credential_never_starts_a_turn_through_the_shipped_entry() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();

    // Built by this test, not borrowed from `TestAskConfigDeps`: its
    // `env` field is the only one of these five this test needs to
    // control (a stored session, a secret-store key, an OAuth
    // transport and the clock are irrelevant to whether an environment
    // variable resolves a credential), and `MapEnvironment` is the one
    // of the five whose content this test can vary without editing
    // production code.
    let private_dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let sessions = trogonai_harness_auth::SessionStore::new(
        trogonai_harness_host::private_state::PrivateStore::new(private_dir as Arc<dyn PrivateDirHandle>),
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(trogonai_harness_host::memory::FixedTimer::on(clock.clone())) as Arc<dyn trogonai_harness_host::Timer>,
    );
    let secrets = trogonai_harness_host::secrets::NoSecretStore;
    let oauth_transport = trogonai_harness_auth::NoOAuthTransport;
    // SABOTAGE-INPUT: add `.with("AI_GATEWAY_API_KEY", "sabotage-value")`
    // here to make a credential resolve.
    let environment = trogonai_harness_host::MapEnvironment::new();
    let resolver =
        trogonai_harness_auth::CredentialResolver::new(&sessions, &secrets, &oauth_transport, &environment, &clock);

    // Computed ahead of `run_with_deps`'s own `block_on`, the same
    // reason `a_web_search_call_a_settings_sourced_permission_rule_denies_never_reaches_the_shipped_tool`
    // reads its settings file ahead of time: `LocalPool` does not
    // support one `block_on` nested inside another.
    let paths = ConfigPaths::in_home("/home/ada", "/w").expect("an absolute workspace root");
    let files: Arc<dyn trogonai_harness_host::FileSystem> =
        Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new());
    let startup = futures_executor::block_on(trogonai_harness_agent::startup_state::load_startup_state(
        &paths,
        None,
        files,
        &environment,
        "model",
        MaxAgentSteps::from_count(4),
        &resolver,
    ))
    .expect("resolving startup state with nothing configured is not itself an error");
    assert!(
        startup.credential.is_none(),
        "this test's own resolver has no stored session, no secret, no \
             environment variable and no configured provider to find, so a \
             resolved credential here means the fixture is wrong, not that \
             this test exercised the refusal path: {startup:?}"
    );

    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                panic!(
                    "a run with no resolvable credential must never reach the \
                         model-driven turn loop"
                );
                #[allow(unreachable_code)]
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let captured_startup = startup.clone();
    deps.load_startup_state = Rc::new(move |_model, _steps, _run| Ok(captured_startup.clone()));
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let code = run_with_deps(
        &["--json".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a missing credential is a reported result, not a raised error");

    assert_eq!(code, 3);
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        format!(
            "trogonai-agent ask: {}\n",
            trogonai_harness_auth::credentials::MISSING_CREDENTIAL_MESSAGE
        ),
        "the shipped refusal message has to reach stderr verbatim, not a paraphrase"
    );
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["error"], "MissingCredentials");
    assert_eq!(document["exit_code"], 3);
    assert_eq!(
        document["tool_calls"],
        serde_json::json!([]),
        "no tool call is possible on a turn that never started: {document}"
    );
}

#[test]
fn a_configured_provider_without_its_key_is_named_with_the_variable_it_reads() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let environment = trogonai_harness_host::MapEnvironment::new();
    let paths = ConfigPaths::in_home("/home/ada", "/w").expect("an absolute workspace root");
    let files: Arc<dyn trogonai_harness_host::FileSystem> =
        Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new());
    let mut startup = futures_executor::block_on(trogonai_harness_agent::startup_state::load_startup_state(
        &paths,
        None,
        files,
        &environment,
        "model",
        MaxAgentSteps::from_count(4),
        &resolver,
    ))
    .expect("resolving startup state with nothing configured is not itself an error");
    startup.active_provider = ProviderId::parse("openrouter").expect("the built-in openrouter provider");
    assert!(startup.credential.is_none());

    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                panic!("a run with no key for its provider must never reach the turn loop");
                #[allow(unreachable_code)]
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.load_startup_state = Rc::new(move |_model, _steps, _run| Ok(startup.clone()));
    let (write_stderr, stderr) = capturing_write();
    deps.write_stderr = write_stderr;

    let code = run_with_deps(&["hello".to_owned()], config_deps.config(&resolver), deps)
        .expect("a missing key is a reported result, not a raised error");

    assert_eq!(code, 3);
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "trogonai-agent ask: Provider openrouter has no key. Set OPENROUTER_API_KEY, or save a key with trogonai-agent setup openrouter.\n"
    );
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the guidance a person reads when no model is selected is the contract under test"
    )
)]
fn ask_model_flag_runs_on_a_provider_with_nothing_saved_and_its_absence_is_refused() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let environment = trogonai_harness_host::MapEnvironment::new().with("TROGONAI_AGENT_PROVIDER", "codex");
    let paths = ConfigPaths::in_home("/home/ada", "/w").expect("an absolute workspace root");
    let files: Arc<dyn trogonai_harness_host::FileSystem> =
        Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new());
    let run_model = trogonai_harness_types::ModelId::new("gpt-run").expect("a model id");
    let start = |run: &RunRoute| {
        futures_executor::block_on(trogonai_harness_agent::startup_state::load_startup_state_for_run(
            &paths,
            None,
            Arc::clone(&files),
            &environment,
            "model",
            MaxAgentSteps::from_count(4),
            trogonai_harness_auth::AuthMode::Local,
            Some(&resolver),
            run,
        ))
    };
    let accepted = start(&RunRoute::saved().with_model(run_model.clone()))
        .expect("the run model stands in for the missing Codex model");
    assert_eq!(accepted.active_provider, ProviderId::Codex);
    assert_eq!(accepted.configured_model, "gpt-run");
    let refusal = match start(&RunRoute::saved()) {
        Err(trogonai_harness_agent::startup_state::StartupStateError::ProviderSelection(refusal)) => refusal,
        other => panic!("a Codex run without a model is refused: {other:?}"),
    };
    assert!(
        futures_executor::block_on(files.metadata(std::path::Path::new("/w/.trogonai-agent/settings.json"))).is_err(),
        "a run model is never saved"
    );

    let ask = |args: &[&str]| {
        let routes = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&routes);
        let started = accepted.clone();
        let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
            Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
                Box::pin(async move { Ok(()) })
                    as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
            });
        let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
        deps.load_startup_state = Rc::new(move |_model, _steps, run: &RunRoute| {
            seen.borrow_mut().push(run.clone());
            match run.model() {
                Some(_) => Ok(started.clone()),
                None => Err(refusal.into()),
            }
        });
        let (write_stderr, stderr) = capturing_write();
        deps.write_stderr = write_stderr;
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let outcome = run_with_deps(&args, config_deps.config(&resolver), deps);
        let stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        (outcome, stderr, routes.take())
    };

    let (_, stderr, routes) = ask(&["--model", "gpt-run", "hello"]);
    assert_eq!(routes, vec![RunRoute::saved().with_model(run_model)]);
    assert!(
        !stderr.contains("--model or TROGONAI_AGENT_MODEL"),
        "the flagged run got past model selection: {stderr}"
    );

    let (outcome, stderr, routes) = ask(&["hello"]);
    assert_eq!(routes, vec![RunRoute::saved()]);
    let reported = match outcome {
        Ok(_) => stderr,
        Err(error) => error.to_string(),
    };
    assert!(
        reported.contains("no Codex model is selected") && reported.contains("--model or TROGONAI_AGENT_MODEL"),
        "{reported}"
    );
}

/// `a_raised_prompt_failure_keeps_the_session_the_auth_fact_was_written_to`
/// and `an_unfinished_discard_still_reports_the_session_it_could_not_remove`
/// both inject a 401 by calling `ctx.push_http_error` from inside a
/// hand-rolled `process` closure, standing in for
/// `process_queued_prompt_default` rather than driving it. This test
/// drives the genuine article: a [`SharedScriptedTransport`] answers the
/// model request itself with a raw HTTP 401, the same shape
/// `trogonai_harness_gateway::provider::refusal` classifies into
/// `ProviderError::Unauthorized` off any real gateway response, which
/// `attempt_loop::HttpRefusal::of` turns into a refusal and
/// `http_error_ending::end_on_http_refusal` ends the turn on, calling the
/// real `AskContext::push_http_error` itself rather than being handed the
/// call directly. That is what proves `FailureSnapshot::from_http` and
/// `bridge::failure_snapshot_json` (`ask/bridge.rs`) run on a credential
/// and status this test never touches by hand.
#[test]
fn a_provider_401_reaches_the_auth_failure_json_through_the_real_turn_loop() {
    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new().answering(
            trogonai_harness_host::memory::ScriptedReply::new(401)
                .header("content-type", "application/json")
                .body(b"{\"error\":{\"message\":\"invalid api key\"}}"),
        ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    // `test_prompt_run_deps_scripted`'s default `initialize_session_stores`
    // is a no-op leaving `ctx.writable` at `None`, which
    // `AskContext::tool_machine` refuses before a turn's session is open
    // ("tool_machine is only built once a turn's session is open"); a
    // real `trogonai-agent ask` run always has one open by the time it makes a model
    // request. Open a real in-memory writable session the same way the
    // shipped-tool tests do for `SharedScriptedTransport`.
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    // `test_prompt_run_deps_scripted`'s default `load_startup_state`
    // already resolves `test_present_key_startup`, a real
    // `CredentialSource::AiGatewayApiKey`, the same fixture the four
    // shipped-tool tests build their startup on; nothing about this
    // test's `credential` is special-cased for a 401.
    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "a refused request is a reported result, not a raised error: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    assert_eq!(
        code, 3,
        "the run did not silently succeed: a genuine 401 from the scripted \
             provider must exit non-zero the same way a real refused credential does"
    );

    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");

    // No vacuous pass: `a_run_with_no_resolvable_credential_never_starts_a_turn_through_the_shipped_entry`
    // shows that a run with *no credential configured at all* also exits
    // 1 without ever making a request, reported as `error: "MissingCredentials"`
    // and no `auth_failure` key at all (`missing_credential_result`,
    // `ask/run.rs`). If this test's fixture had silently lost its
    // credential instead of genuinely reaching the scripted 401, this is
    // the shape it would produce instead, so it is ruled out by name.
    assert_ne!(
        document.get("error").and_then(serde_json::Value::as_str),
        Some("MissingCredentials"),
        "false-pass guard: the run would exit 1 the same way if no credential were \
             configured at all and the request never reached the scripted transport; \
             document was {document}"
    );
    assert!(
        document.get("error").is_none(),
        "an authentication failure is reported through `auth_failure`, not `error`: {document}"
    );

    let auth_failure = document
        .get("auth_failure")
        .unwrap_or_else(|| panic!("auth_failure key missing from a 401 turn: {document}"));
    // Read from `failure_snapshot_json` (`ask/bridge.rs`) and
    // `FailureSnapshot::from_http`/`render_json`
    // (`src/failure.rs` in trogonai-harness-auth) rather than invented: `source` is
    // `source_label(CredentialSource::AiGatewayApiKey)`, `reason` is
    // `FailureReason::HttpUnauthorized.label()`, and `http_status` is
    // only ever present because `from_http` only ever produces `Some`
    // for status 401.
    assert_eq!(auth_failure["source"], "AI_GATEWAY_API_KEY");
    assert_eq!(auth_failure["reason"], "http_unauthorized");
    assert_eq!(auth_failure["http_status"], 401);
}

/// Before this was wired, `agent_stream_provider` returned
/// `cfg.gateway_provider` whatever the settings said, so a Codex
/// subscription sat unused while the turn was billed to the gateway. The
/// recorded request URL is what separates the two: nothing else about the
/// run's result differs.
#[test]
fn a_turn_is_sent_to_the_route_the_settings_put_in_front() {
    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new().answering(
            trogonai_harness_host::memory::ScriptedReply::new(401)
                .header("content-type", "application/json")
                .body(b"{\"error\":{\"message\":\"no\"}}"),
        ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    deps.load_startup_state = Rc::new(|default_model, default_agent_step_limit, _run| {
        Ok(crate::ask::test_fixtures::test_codex_subscription_startup(
            default_model,
            default_agent_step_limit,
        ))
    });
    deps.load_startup_state_with_auth_mode = Rc::clone(&deps.load_startup_state);
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    let (write_stdout, stdout) = capturing_write();
    deps.write_stdout = write_stdout;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();
    run_with_deps(
        &["--json".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a refused request is a reported result, not a raised error");

    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    // False-pass guard: a run that never reached a model request at all
    // records no request either, and would pass the URL assertion below
    // vacuously if it only checked that no gateway URL was seen.
    assert_ne!(
        document.get("error").and_then(serde_json::Value::as_str),
        Some("MissingCredentials"),
        "the Codex subscription has to survive credential resolution: {document}"
    );

    let sent = transport.sent();
    let urls: Vec<&str> = sent.iter().map(|request| request.url.as_str()).collect();
    assert!(
        urls.contains(&trogonai_harness_gateway::openai_codex::DEFAULT_RESPONSES_ENDPOINT),
        "the turn had to go to the Codex route the settings selected, saw {urls:?}"
    );
}

/// Without it xAI answers HTTP 426 and tells the person to upgrade a CLI
/// they are not running, so every Grok turn fails.
#[test]
fn a_grok_turn_names_the_client_version_the_route_demands() {
    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            // The version lookup goes first, and answers a bare version.
            .answering(trogonai_harness_host::memory::ScriptedReply::new(200).body(b"1.0.41"))
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(401)
                    .header("content-type", "application/json")
                    .body(b"{\"error\":{\"message\":\"no\"}}"),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    deps.load_startup_state = Rc::new(|default_model, default_agent_step_limit, _run| {
        Ok(crate::ask::test_fixtures::test_grok_subscription_startup(
            default_model,
            default_agent_step_limit,
        ))
    });
    deps.load_startup_state_with_auth_mode = Rc::clone(&deps.load_startup_state);
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    let (write_stdout, stdout) = capturing_write();
    deps.write_stdout = write_stdout;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();
    run_with_deps(
        &["--json".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a refused request is a reported result, not a raised error");

    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    // False-pass guard: a run that stopped before any model request
    // records no Grok request to check the header on.
    assert_ne!(
        document.get("error").and_then(serde_json::Value::as_str),
        Some("MissingCredentials"),
        "the Grok subscription has to survive credential resolution: {document}"
    );

    let sent = transport.sent();
    let turn = sent
        .iter()
        .find(|request| request.url == trogonai_harness_gateway::xai_grok::DEFAULT_RESPONSES_ENDPOINT)
        .expect("the turn had to go to the Grok route the settings selected");
    assert_eq!(
        turn.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("x-grok-client-version"))
            .map(|(_, value)| value.as_str()),
        Some("1.0.41"),
        "the turn had to name the version the lookup resolved, saw {:?}",
        turn.headers
    );
}

#[test]
fn provider_routing_flags_reach_the_turn_and_the_served_provider_reaches_the_json() {
    let seen = Rc::new(RefCell::new(None));
    let recorder = Rc::clone(&seen);
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> = Rc::new(
        move |ctx, _sink, _lifecycle, runtime_config: RuntimeConfig, prompt: QueuedPrompt| {
            *recorder.borrow_mut() = Some((
                prompt.agent_settings.routing.clone(),
                runtime_config.settings.routing.clone(),
            ));
            Box::pin(async move {
                trogonai_harness_agent::runtime_deps::UsageTally::report_served_provider(
                    ctx,
                    trogonai_harness_types::ServedProvider::parse("bedrock").expect("a provider"),
                )
                .await;
                Ok(())
            })
        },
    );
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let (write_stdout, stdout) = capturing_write();
    deps.write_stdout = write_stdout;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--json".to_owned(),
            "--no-save".to_owned(),
            "--provider-order".to_owned(),
            "azure,anthropic".to_owned(),
            "--provider-strict".to_owned(),
            "hello".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the run reports");

    assert_eq!(code, 0);
    let expected = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["azure", "anthropic"]).expect("an order"),
        true,
    );
    assert_eq!(
        seen.borrow().clone(),
        Some((expected.clone(), expected)),
        "the queued turn and its runtime both carry the flags"
    );
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["resolved_provider"], "bedrock");
}

#[test]
fn a_json_run_reports_a_provider_payload_refusal_on_both_streams() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_http_413(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "--no-save".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a refused payload is reported rather than raised");

    assert_eq!(code, 4);
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("trogonai-agent ask: HTTP 413: provider payload rejected"),
        "stderr said {:?}",
        stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    );
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let output = document["output"].as_str().expect("output is a string");
    assert!(output.contains("HTTP 413"), "output said {output:?}");
    assert!(output.contains("prompt_too_long=true"), "output said {output:?}");
    assert!(
        output.contains("Provider rejected the prompt as too large"),
        "output said {output:?}"
    );
    assert_eq!(document["exit_code"], 4);
}

#[test]
fn a_restricted_provider_refusal_reaches_a_person_without_its_raw_body() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_restricted_provider(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "--no-save".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a policy refusal is reported rather than raised");

    assert_eq!(code, 4);
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("trogonai-agent ask: API access denied \u{b7} HTTP 403 \u{b7} Provider: wafer"),
        "stderr said {:?}",
        stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    );
    assert!(
        !stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("{\"error\""),
        "the provider's own body is not something a person reads"
    );
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let output = document["output"].as_str().expect("output is a string");
    assert!(
        output.contains("API access denied \u{b7} HTTP 403 \u{b7} Provider: wafer"),
        "output said {output:?}"
    );
    assert!(!output.contains("{\"error\""), "output said {output:?}");
    assert_eq!(document["exit_code"], 4);
}

#[test]
fn a_rejected_credential_reads_the_same_on_both_streams() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_unauthorized(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "--no-save".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a rejected credential is reported rather than raised");

    assert_eq!(code, 3);
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "trogonai-agent ask: AI_GATEWAY_API_KEY authentication failed \u{b7} HTTP 401\n"
    );
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["exit_code"], 3);
    assert_eq!(
        document["output"],
        "AI_GATEWAY_API_KEY authentication failed \u{b7} HTTP 401\n"
    );
    assert_eq!(document["auth_failure"]["source"], "AI_GATEWAY_API_KEY");
    assert_eq!(document["auth_failure"]["reason"], "http_unauthorized");
    assert_eq!(document["auth_failure"]["http_status"], 401);
    assert!(
        !stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("r-secret01"),
        "a refused body is not something a result document repeats"
    );
    assert!(
        !stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("r-secret01")
    );
    assert!(
        !stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains('\u{1b}'),
        "a JSON run is not styled"
    );
}

#[test]
fn a_no_save_run_numbers_its_image_and_takes_the_snapshot_back_down() {
    let snapshots = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let (process, snapshot_path) = crate::ask::test_fixtures::test_process_queued_prompt_captures_no_save_snapshot();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.files = Arc::new(
        trogonai_harness_host::memory::MemoryFileSystem::new()
            .with_bytes("/tmp/trogonai-test/valid.png", crate::ask::test_fixtures::TINY_PNG),
    );
    deps.image_snapshot_private_dir = Some(snapshots.clone() as Arc<dyn trogonai_harness_host::PrivateDirHandle>);
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--json".to_owned(),
            "--no-save".to_owned(),
            "--image".to_owned(),
            "/tmp/trogonai-test/valid.png".to_owned(),
            "describe".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        ""
    );
    assert!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("assistant text")
    );
    assert!(
        snapshot_path.borrow().is_some(),
        "the double records where the run snapshotted the image it was handed"
    );
    assert!(
        snapshots.names().is_empty(),
        "the closing run removed the directory it invented, leaving {:?}",
        snapshots.names()
    );
}

#[test]
fn a_run_threads_its_timeout_into_the_turn_it_starts() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_checks_timeout(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--timeout".to_owned(), "1".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "assistant text"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_run_advertises_the_tools_the_product_ships() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_checks_real_tools(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    deps.tool_registry = crate::ask::test_fixtures::shipped_registry_over(
        "/tmp/trogonai-test/skills",
        "/workspace",
        &Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new()),
    );
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(&["hello".to_owned()], config_deps.config(&resolver), deps).expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "assistant text"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn tools_all_offers_what_an_unattended_run_holds_back() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_checks_every_tool_is_offered(),
    );
    let (write_stdout, stdout) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.tool_registry = crate::ask::test_fixtures::shipped_registry_over(
        "/tmp/trogonai-test/skills",
        "/workspace",
        &Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new()),
    );
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--tools".to_owned(), "all".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "assistant text"
    );
}

/// The tools the first provider request of a real `--no-save` turn declares,
/// by name, alongside that request's raw body.
fn first_request_tools(
    args: &[&str],
    registry: trogonai_harness_tooling::Registry,
    load_mcp_runtime: Option<LoadMcpRuntimeFn>,
) -> (Vec<String>, String) {
    let reply = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new().answering(
            trogonai_harness_host::memory::ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(reply.as_bytes()),
        ),
    );
    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    deps.tool_registry = registry;
    if let Some(load_mcp_runtime) = load_mcp_runtime {
        deps.load_mcp_runtime = load_mcp_runtime;
    }
    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();
    let mut argv = vec!["--no-save".to_owned()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    argv.push("hello".to_owned());

    let code = run_with_deps(&argv, config_deps.config(&resolver), deps).expect("the turn runs");

    assert_eq!(code, 0);
    let sent = transport.sent();
    let raw = String::from_utf8_lossy(sent[0].body.as_deref().expect("the model request has a body")).into_owned();
    let body: serde_json::Value = serde_json::from_str(&raw).expect("the model request is JSON");
    let names = body["tools"]
        .as_array()
        .expect("the model request declares its tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a declared tool has a name").to_owned())
        .collect();
    (names, raw)
}

fn shipped_registry() -> trogonai_harness_tooling::Registry {
    crate::ask::test_fixtures::shipped_registry_over(
        "/tmp/trogonai-test/skills",
        "/workspace",
        &Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new()),
    )
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_unattended_runs_first_request_offers_the_shipped_tools_it_does_not_hold_back() {
    let (names, raw) = first_request_tools(&[], shipped_registry(), None);

    assert!(names.iter().any(|name| name == "read_file"), "saw {names:?}");
    for absent in [
        "run_command",
        "terminal",
        "web_search",
        "memory",
        "semantic_search",
        "open_file",
    ] {
        assert!(
            !names.iter().any(|name| name == absent),
            "an unattended run's request does not offer {absent}, saw {names:?}"
        );
    }
    assert!(!raw.contains("gateway.perplexity_search"));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_tools_all_runs_first_request_offers_what_an_unattended_run_holds_back() {
    let (names, _) = first_request_tools(&["--tools", "all"], shipped_registry(), None);

    for name in ["memory", "semantic_search", "open_file", "read_file"] {
        assert!(
            names.iter().any(|offered| offered == name),
            "--tools all offers {name}, saw {names:?}"
        );
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_runs_first_request_offers_the_registry_it_was_given() {
    let registry = file_component_registry(
        &["read_file"],
        "/w",
        &trogonai_harness_host::memory::MemoryFileSystem::new().with_directory("/w"),
    );

    let (names, _) = first_request_tools(&[], registry, None);

    assert!(names.iter().any(|name| name == "read_file"), "saw {names:?}");
    assert!(!names.iter().any(|name| name == "run_command"), "saw {names:?}");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn only_tools_offers_just_the_allowed_file_tool_and_skips_mcp() {
    let (names, _) = first_request_tools(
        &[
            "--tools=only:read_file",
            "--deny=*",
            "--allow=read_file",
            "--deny=*:/**",
            "--no-skills",
        ],
        shipped_registry(),
        Some(Arc::new(|_| panic!("closed tool list started MCP"))),
    );
    assert_eq!(names, ["read_file"]);
}

#[test]
fn only_tools_requires_every_named_tool_before_starting_the_turn() {
    for tool in ["missing", "file_info"] {
        let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
            crate::ask::test_fixtures::test_process_queued_prompt(),
        );
        deps.tool_registry = trogonai_harness_tools::builtin_tools::builtin_registry("/skills");
        let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
        let resolver = config_deps.credential_resolver();
        let error = run_with_deps(
            &[
                "--no-save".to_owned(),
                format!("--tools=only:{tool}"),
                "--deny=*".to_owned(),
                "hello".to_owned(),
            ],
            config_deps.config(&resolver),
            deps,
        )
        .expect_err("a missing or denied tool fails before the turn");
        assert_eq!(error.to_string(), format!("required tool {tool} is unavailable"));
    }
}

#[test]
fn no_skills_with_mcp_omits_skill_tools_from_the_model_request() {
    let load_mcp_runtime: LoadMcpRuntimeFn = Arc::new(|elicitation| {
        let mut runtime = McpRuntime::new(elicitation);
        runtime.servers.push(McpServer::configured(McpServerConfig {
            name: "docs".to_owned(),
            transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
            command: Some("server".to_owned()),
            required: false,
            enabled: true,
            ..McpServerConfig::default()
        }));
        Ok(Some(runtime))
    });
    let registry = trogonai_harness_tools::builtin_tools::builtin_registry("/skills");
    let (ordinary, _) = first_request_tools(
        &["--tools", "all"],
        registry.clone(),
        Some(Arc::clone(&load_mcp_runtime)),
    );
    let (isolated, _) = first_request_tools(&["--tools", "all", "--no-skills"], registry, Some(load_mcp_runtime));

    assert!(
        ordinary.iter().any(|name| name == CAPABILITY_SEARCH),
        "saw {ordinary:?}"
    );
    assert!(ordinary.iter().any(|name| name == "skill"), "saw {ordinary:?}");
    assert!(
        isolated.iter().any(|name| name == CAPABILITY_SEARCH),
        "--no-skills keeps MCP discovery when a server exists, saw {isolated:?}"
    );
    assert!(!isolated.iter().any(|name| name == "skill"), "saw {isolated:?}");
    assert!(!isolated.iter().any(|name| name == "install_skill"), "saw {isolated:?}");
    assert!(isolated.iter().any(|name| name == "file_info"), "saw {isolated:?}");
}

#[test]
fn no_skills_without_mcp_omits_capability_search_and_skill_tools() {
    let registry = trogonai_harness_tools::builtin_tools::builtin_registry("/skills");
    let (names, _) = first_request_tools(&["--tools", "all", "--no-skills"], registry, None);

    for tool in [CAPABILITY_SEARCH, "skill", "install_skill"] {
        assert!(!names.iter().any(|name| name == tool), "saw {names:?}");
    }
    assert!(names.iter().any(|name| name == "file_info"), "saw {names:?}");
}

#[test]
fn a_tools_value_that_is_neither_all_nor_adjustments_is_invalid_ask_args() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_checks_every_tool_is_offered(),
    );
    let (write_stdout, stdout) = capturing_write();
    deps.write_stdout = write_stdout;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--json".to_owned(),
            "--tools".to_owned(),
            "read_file".to_owned(),
            "hello".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the arguments are refused, not the run");

    assert_eq!(code, AskExit::Usage.code());
    assert!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("\"error\":\"InvalidAskArgs\"")
    );
}

fn run_counting_turns(arguments: &[&str]) -> (u8, String, String, usize) {
    let (process, turns) = crate::ask::test_fixtures::test_count_image_preflight_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let arguments: Vec<String> = arguments.iter().map(|argument| (*argument).to_owned()).collect();

    let code =
        run_with_deps(&arguments, config_deps.config(&resolver), deps).expect("the arguments are refused, not the run");

    let stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    (code, stdout, stderr, turns.get())
}

#[test]
fn a_prompt_argument_of_only_spaces_is_a_missing_prompt_and_starts_no_turn() {
    let (code, _stdout, stderr, turns) = run_counting_turns(&["   "]);

    assert_eq!(code, AskExit::Usage.code());
    assert!(stderr.starts_with("trogonai-agent ask: missing prompt\n"), "{stderr}");
    assert!(stderr.contains("usage:"), "{stderr}");
    assert_eq!(turns, 0);
}

#[test]
fn an_empty_prompt_argument_is_reported_as_missing_prompt_in_json() {
    let (code, stdout, _stderr, turns) = run_counting_turns(&["--json", ""]);

    assert_eq!(code, AskExit::Usage.code());
    let document: serde_json::Value = serde_json::from_str(stdout.trim()).expect("the run wrote one JSON object");
    assert_eq!(document["error"], "MissingPrompt");
    assert_eq!(document["exit_code"], 2);
    assert_eq!(turns, 0);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_run_advertises_and_dispatches_through_the_registry_it_was_given() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_checks_injected_tool_set(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    deps.tool_registry = file_component_registry(
        &["read_file"],
        "/w",
        &trogonai_harness_host::memory::MemoryFileSystem::new().with_directory("/w"),
    );
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(&["hello".to_owned()], config_deps.config(&resolver), deps).expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "assistant text"
    );
}

#[test]
fn a_run_carries_resolved_auto_mode_and_gathered_context_into_the_turn() {
    let (registry, fixture) = crate::ask::test_fixtures::test_cli_context_registry();
    fixture.reset(&[], Some(crate::ask::test_fixtures::TEST_REGISTRY_STATIC_CONTEXT), 1);
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(fixture.process());
    deps.context_registry = registry;
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--auto".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "assistant text"
    );
    assert_eq!(fixture.gather_calls(), 1);
    assert_eq!(fixture.transient_permission_mode(), Some(PermissionMode::Auto));
}

#[test]
fn a_default_run_offers_its_image_paths_as_context_targets() {
    let (registry, fixture) = crate::ask::test_fixtures::test_cli_context_registry();
    fixture.reset(
        &["/tmp/trogonai-test/target.png"],
        Some(crate::ask::test_fixtures::TEST_REGISTRY_STATIC_CONTEXT),
        1,
    );
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(fixture.process());
    deps.context_registry = registry;
    deps.files = Arc::new(
        trogonai_harness_host::memory::MemoryFileSystem::new()
            .with_bytes("/tmp/trogonai-test/target.png", crate::ask::test_fixtures::TINY_PNG),
    );
    deps.image_snapshot_private_dir = Some(
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        ) as Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--image".to_owned(),
            "/tmp/trogonai-test/target.png".to_owned(),
            "describe".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "assistant text"
    );
    assert_eq!(fixture.gather_calls(), 1);
    assert_eq!(fixture.process_calls(), 1);
    assert!(fixture.targets_matched());
}

/// A resume that cannot be read is the one session failure a run does not
/// continue past, and `--json` means the person's only channel is the
/// result object, so the point is that the object is still written.
#[test]
fn a_json_run_whose_session_setup_fails_still_writes_its_result_object() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps(
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_startup(model, steps))),
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    deps.initialize_session_stores = crate::ask::test_fixtures::test_fail_session_stores();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--json".to_owned(),
            "--resume-id".to_owned(),
            "corrupt-session".to_owned(),
            "hello".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a session that will not open is reported, not raised");

    assert_eq!(code, 1);
    assert!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("\"exit_code\":1")
    );
    assert!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("\"error\":\"InvalidSessionFormat\"")
    );
}

/// Gathering project context reads the workspace, which is work nobody
/// asked for on a run that cannot reach a provider at all, so the check
/// that there is a credential comes first.
#[test]
fn a_run_with_no_credential_returns_before_it_gathers_project_context() {
    let (registry, provider) = crate::ask::test_fixtures::test_count_context_registry();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps(
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_missing_key_startup(model, steps))),
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    deps.context_registry = registry;
    let (write_stdout, _stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(&["hello".to_owned()], config_deps.config(&resolver), deps)
        .expect("a run with no credential reports rather than raises");

    assert_eq!(code, 3);
    assert_eq!(provider.calls(), 0);
}

/// What the test is about is the ordering: the run stops on the second path before startup
/// state is ever loaded, so neither counter moves.
#[test]
fn a_missing_image_stops_the_run_before_startup_state_is_loaded() {
    let (load_startup_state, startup_calls) = crate::ask::test_fixtures::test_count_image_preflight_startup();
    let (process, process_calls) = crate::ask::test_fixtures::test_count_image_preflight_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps(load_startup_state, process);
    deps.files = Arc::new(
        trogonai_harness_host::memory::MemoryFileSystem::new()
            .with_bytes("/tmp/trogonai-test/valid.png", crate::ask::test_fixtures::TINY_PNG),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--image".to_owned(),
            "/tmp/trogonai-test/valid.png".to_owned(),
            "--image".to_owned(),
            "/tmp/trogonai-test/missing.png".to_owned(),
            "describe".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("reporting an unreadable image is not itself a failure to run");

    assert_eq!(code, 1);
    assert_eq!(startup_calls.get(), 0);
    assert_eq!(process_calls.get(), 0);
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        ""
    );
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("/tmp/trogonai-test/missing.png")
    );
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("image file not found")
    );
}

/// Same substitution as
/// [`a_missing_image_stops_the_run_before_startup_state_is_loaded`], for
/// a file that exists and is not an image. `--json` moves the report to
/// standard output as a result object, and the detail quotes the fault's
/// [`trogonai_harness_images::source::ImageUnreadableError::label`] rather than the sentence
/// a person reads.
#[test]
fn an_unsupported_image_is_reported_as_a_json_result_before_startup() {
    let (load_startup_state, startup_calls) = crate::ask::test_fixtures::test_count_image_preflight_startup();
    let (process, process_calls) = crate::ask::test_fixtures::test_count_image_preflight_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps(load_startup_state, process);
    deps.files = Arc::new(
        trogonai_harness_host::memory::MemoryFileSystem::new()
            .with_bytes("/tmp/trogonai-test/not-image.txt", b"plain text"),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--json".to_owned(),
            "--image".to_owned(),
            "/tmp/trogonai-test/not-image.txt".to_owned(),
            "describe".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("reporting an unreadable image is not itself a failure to run");

    assert_eq!(code, 1);
    assert_eq!(startup_calls.get(), 0);
    assert_eq!(process_calls.get(), 0);
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        ""
    );
    assert!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("\"exit_code\":1")
    );
    assert!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("UnsupportedImageType")
    );
    assert!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("/tmp/trogonai-test/not-image.txt")
    );
}

#[test]
fn a_run_with_context_switched_off_never_asks_the_registry_for_any() {
    let (registry, fixture) = crate::ask::test_fixtures::test_cli_context_registry();
    fixture.reset(&[], None, 0);
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(fixture.process());
    deps.context_registry = registry;
    deps.load_startup_state = Rc::new(|model, steps, _run| {
        Ok(crate::ask::test_fixtures::test_present_key_no_context_startup(
            model, steps,
        ))
    });
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(&["hello".to_owned()], config_deps.config(&resolver), deps).expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "assistant text"
    );
    assert_eq!(fixture.gather_calls(), 0);
}

/// What is left, and what the name is really about, is that a turn which asks to stop and
/// then succeeds anyway still exits 130 with nothing written.
#[test]
fn a_turn_that_asks_to_stop_reports_the_interrupt_over_its_own_success() {
    let _serialized = headless_interrupt::lock_process_signal_state();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_raises_sigint_and_succeeds(),
    );
    deps.install_headless_interrupt = true;
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the run returns a code rather than an error");

    assert_eq!(code, headless_interrupt::EXIT_CODE_INTERRUPT);
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "",
        "an interrupted run publishes no result document"
    );
}

#[test]
fn a_startup_cancellation_stops_before_the_next_hook_runs() {
    let _serialized = headless_interrupt::lock_process_signal_state();
    for (stage, session_calls, gather_calls, mcp_calls) in [
        (StartupCancellationStage::AfterStartupState, 0, 0, 0),
        (StartupCancellationStage::DuringSessionInitialization, 1, 0, 0),
        (StartupCancellationStage::DuringContextGather, 1, 1, 0),
        (StartupCancellationStage::DuringMcpLoad, 1, 1, 1),
    ] {
        let fixture = crate::ask::test_fixtures::TestStartupCancellationFixture::new(stage);
        let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(fixture.process());
        deps.load_startup_state = fixture.load_startup_state();
        deps.initialize_session_stores = fixture.initialize_session_stores();
        deps.context_registry = fixture.context_registry();
        deps.load_mcp_runtime = fixture.load_mcp_runtime();
        deps.install_headless_interrupt = true;
        let (write_stdout, stdout) = capturing_write();
        let (write_stderr, _stderr) = capturing_write();
        deps.write_stdout = write_stdout;
        deps.write_stderr = write_stderr;
        let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
        let resolver = config_deps.credential_resolver();

        let code = run_with_deps(&["hello".to_owned()], config_deps.config(&resolver), deps)
            .expect("the run returns a code rather than an error");

        assert_eq!(code, headless_interrupt::EXIT_CODE_INTERRUPT, "{stage:?}");
        assert_eq!(fixture.session_calls(), session_calls, "{stage:?}");
        assert_eq!(fixture.gather_calls(), gather_calls, "{stage:?}");
        assert_eq!(fixture.mcp_calls(), mcp_calls, "{stage:?}");
        assert_eq!(
            fixture.process_calls(),
            0,
            "a cancelled startup never reaches the turn ({stage:?})"
        );
        assert_eq!(
            stdout
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str(),
            "",
            "{stage:?}"
        );
    }
}

/// A [`PersistYoloAcknowledgmentFn`] that counts its calls and reads
/// `stderr` on the way in, so a test can tell whether the warning was
/// already written when the acknowledgment was recorded.
fn counting_yolo_persistence(
    stderr: &Arc<Mutex<String>>,
) -> (PersistYoloAcknowledgmentFn, Rc<Cell<usize>>, Rc<Cell<bool>>) {
    let calls = Rc::new(Cell::new(0_usize));
    let warned_first = Rc::new(Cell::new(false));
    let seen = Arc::clone(stderr);
    let counted = Rc::clone(&calls);
    let observed = Rc::clone(&warned_first);
    let persist: PersistYoloAcknowledgmentFn = Rc::new(move || {
        if counted.get() == 0 {
            observed.set(
                seen.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .contains(YOLO_WARNING),
            );
        }
        counted.set(counted.get() + 1);
        Box::pin(async { CommitAttempt::Answered(trogonai_harness_config::settings_store::CommitOutcome::Unchanged) })
    });
    (persist, calls, warned_first)
}

/// One yolo run's deps, its two captured streams, and what
/// [`counting_yolo_persistence`] recorded about the acknowledgment.
struct YoloRun {
    deps: RunDeps<trogonai_harness_host::memory::OfflineTransport>,
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
    calls: Rc<Cell<usize>>,
    warned_first: Rc<Cell<bool>>,
}

/// A [`RunDeps`] over `load_startup_state`, with both writes captured and
/// the yolo acknowledgment counted.
fn yolo_run_deps(load_startup_state: LoadStartupStateFn) -> YoloRun {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps(
        load_startup_state,
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    let (persist, calls, warned_first) = counting_yolo_persistence(&stderr);
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    deps.persist_yolo_acknowledgment = persist;
    YoloRun {
        deps,
        stdout,
        stderr,
        calls,
        warned_first,
    }
}

#[test]
fn a_yolo_run_warns_on_standard_error_before_it_records_the_acknowledgment() {
    let YoloRun {
        deps,
        stdout,
        stderr,
        calls,
        warned_first,
    } = yolo_run_deps(Rc::new(|model, steps, _run| {
        Ok(crate::ask::test_fixtures::test_missing_key_startup(model, steps))
    }));
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "--yolo".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a run with no credential reports rather than raises");

    assert_eq!(code, 3);
    assert_eq!(calls.get(), 1);
    assert!(
        warned_first.get(),
        "the acknowledgment is recorded only once the person has seen the warning"
    );
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .starts_with(&format!("{YOLO_WARNING}\n"))
    );
    assert!(
        !stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(YOLO_WARNING),
        "a JSON run keeps its document free of the warning"
    );
}

#[test]
fn a_yolo_warning_precedes_the_startup_configuration_diagnostics() {
    let YoloRun { deps, stderr, .. } = yolo_run_deps(Rc::new(|model, steps, _run| {
        Ok(crate::ask::test_fixtures::test_missing_key_diagnostic_startup(
            model, steps,
        ))
    }));
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    run_with_deps(
        &["--yolo".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a run with no credential reports rather than raises");

    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .starts_with(&format!(
                "{YOLO_WARNING}\ntrogonai-agent ask: config user: malformed_settings\n"
            ))
    );
}

#[test]
fn a_warning_that_cannot_be_written_leaves_the_acknowledgment_unrecorded() {
    let write_stderr: WriteFn = Arc::new(|_text| Err(io::Error::other("stderr write failed")));
    let calls = Rc::new(Cell::new(0_usize));
    let counted = Rc::clone(&calls);
    let persist: PersistYoloAcknowledgmentFn = Rc::new(move || {
        counted.set(counted.get() + 1);
        Box::pin(async { CommitAttempt::Answered(trogonai_harness_config::settings_store::CommitOutcome::Unchanged) })
    });

    let error = futures_executor::block_on(emit_headless_yolo_warning(false, false, &write_stderr, &persist))
        .expect_err("the warning cannot be written");

    assert_eq!(error.to_string(), "stderr write failed");
    assert_eq!(calls.get(), 0, "nothing is acknowledged that was never shown");
}

#[test]
fn an_acknowledged_yolo_run_stays_silent_and_a_terminal_run_colors_unless_told_not_to() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let YoloRun {
        deps, stderr, calls, ..
    } = yolo_run_deps(Rc::new(|model, steps, _run| {
        Ok(crate::ask::test_fixtures::test_missing_key_acknowledged_startup(
            model, steps,
        ))
    }));
    run_with_deps(
        &["--yolo".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a run with no credential reports rather than raises");
    assert!(
        !stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(YOLO_WARNING)
    );
    assert_eq!(calls.get(), 0, "an acknowledged run records nothing again");

    let missing_key: LoadStartupStateFn =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_missing_key_startup(model, steps)));
    let YoloRun { mut deps, stderr, .. } = yolo_run_deps(Rc::clone(&missing_key));
    deps.stderr_is_tty = Rc::new(|| true);
    run_with_deps(
        &["--yolo".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a run with no credential reports rather than raises");
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .starts_with(&format!("\x1b[38;5;252m{YOLO_WARNING}\x1b[0m\n"))
    );

    let YoloRun { mut deps, stderr, .. } = yolo_run_deps(missing_key);
    deps.stderr_is_tty = Rc::new(|| true);
    run_with_deps(
        &["--no-color".to_owned(), "--yolo".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a run with no credential reports rather than raises");
    assert!(
        !stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("\x1b[")
    );
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(YOLO_WARNING)
    );
}

/// Brings the totals of `state` up to its receipts, which a session is refused for falling short of.
fn count_receipts(state: &mut trogonai_harness_session::DurableSessionState) {
    let reported = state.reply_usage.total();
    state.total_input_tokens = reported.input_tokens.unwrap_or(0);
    state.total_output_tokens = reported.output_tokens.unwrap_or(0);
}

#[test]
fn a_resumed_session_counts_its_tokens_from_the_replies_it_persisted() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    deps.initialize_session_stores = test_session_stores_preparing(
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        ),
        |state| {
            for byte in [41, 42] {
                state
                    .reply_usage
                    .record(trogonai_harness_session::reply_usage::ReplyUsage {
                        id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([byte; 16]),
                        usage: trogonai_harness_types::ProviderUsage {
                            input_tokens: Some(700),
                            output_tokens: Some(300),
                            ..Default::default()
                        },
                    })
                    .expect("distinct receipts");
            }
            count_receipts(state);
        },
    );
    let open = Rc::clone(&deps.initialize_session_stores);
    let mut ctx = AskContext::new(config_deps.config(&resolver), deps, PathBuf::from("/w"));

    futures_executor::block_on(open(&mut ctx)).expect("the session opens");

    assert_eq!(ctx.tokens_spent().spent(), 2000);
}

#[test]
fn a_resumed_session_counts_the_model_calls_its_tools_made_in_an_earlier_process() {
    let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    deps.initialize_session_stores = test_session_stores_preparing(Arc::clone(&sessions), |_| {});
    let open = Rc::clone(&deps.initialize_session_stores);
    let mut earlier = AskContext::new(config_deps.config(&resolver), deps, PathBuf::from("/w"));
    futures_executor::block_on(open(&mut earlier)).expect("the session opens");
    earlier.record(
        &trogonai_harness_types::ToolName::new("web_search").expect("a tool name"),
        &trogonai_harness_types::ToolUsage {
            input_tokens: 700,
            output_tokens: 300,
            web_search_requests: 0,
        },
    );
    futures_executor::block_on(earlier.persist_tool_usage()).expect("the tool's spend is saved");
    let saved = read_back_state(&sessions).reply_usage;

    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    deps.initialize_session_stores = test_session_stores_preparing(
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        ),
        move |state| {
            state.reply_usage = saved.clone();
            count_receipts(state);
        },
    );
    let open = Rc::clone(&deps.initialize_session_stores);
    let mut resumed = AskContext::new(config_deps.config(&resolver), deps, PathBuf::from("/w"));
    futures_executor::block_on(open(&mut resumed)).expect("the session resumes");

    assert_eq!(resumed.tokens_spent().spent(), 1000);
}

/// What the test is about survives the substitution, because it is about the classification rather than the cause: a fresh run reports the failure and keeps going without saving, a requested resume raises it and says nothing.
#[test]
fn a_store_that_will_not_open_warns_a_fresh_run_and_refuses_a_resume() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let deps_for = || {
        let (write_stderr, stderr) = capturing_write();
        let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
            crate::ask::test_fixtures::test_process_queued_prompt(),
        );
        deps.write_stderr = write_stderr;
        (deps, stderr)
    };

    let (deps, stderr) = deps_for();
    let mut fresh = AskContext::new(config_deps.config(&resolver), deps, PathBuf::from("/w"));

    futures_executor::block_on(fresh.initialize_session_stores()).expect("a fresh run continues without saving");

    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "trogonai-agent ask: warning: session persistence unavailable; error=there is nothing stored \
             under that name; continuing without saving\n"
    );
    crate::ask::test_fixtures::expect_ask_session_stores_unavailable(&fresh);

    let (deps, stderr) = deps_for();
    let mut resuming = AskContext::new(config_deps.config(&resolver), deps, PathBuf::from("/w"));
    resuming.requested_resume = Some(ResumeTarget::Last);

    let error = futures_executor::block_on(resuming.initialize_session_stores())
        .expect_err("a requested resume is refused rather than warned about");

    assert_eq!(error.message, "there is nothing stored under that name");
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        ""
    );
    crate::ask::test_fixtures::expect_ask_session_stores_unavailable(&resuming);
}

#[test]
fn a_raw_stdout_write_failure_makes_a_completed_ask_unsuccessful() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> = Rc::new(|ctx, _, _, _, _| {
        Box::pin(async move {
            ctx.write_raw_assistant_bytes("valid prefix");
            ctx.write_raw_assistant_bytes("lost suffix");
            ctx.write_raw_assistant_bytes("later output");
            Ok(())
        })
    });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let (write, captured) = capturing_write();
    deps.stdout_is_tty = Rc::new(|| false);
    deps.write_stdout = Arc::new(move |text| match text {
        "lost suffix" => Err(io::Error::other("stdout unavailable")),
        _ => write(text),
    });
    let error = run_with_deps(
        &["--no-save".to_owned(), "review".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect_err("a successful turn with partial stdout must fail the invocation");
    assert_eq!(error.to_string(), "failed to write complete stdout");
    assert_eq!(
        captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "valid prefixlater output"
    );
}

#[test]
fn the_final_source_keeps_only_the_completed_response_with_its_markdown() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    let mut ctx = AskContext::new(config_deps.config(&resolver), deps, PathBuf::from("/w"));
    ctx.output_mode = OutputMode::Json;

    let draft = "Add note probe\n\n## Summary\n\n- Uses **bold** and `inline code`.";
    let finished = |outcome| {
        let mut finished = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new("prompt"),
            draft,
        ))));
        finished.presentation_text = Some(format!("Earlier candidate.\n\n{draft}"));
        finished.terminal_outcome = Some(outcome);
        finished
    };

    ctx.write_raw_assistant_bytes("Let me check the note first.");
    ctx.write_raw_assistant_bytes(draft);
    futures_executor::block_on(ctx.publish_finished_prompt(finished(TurnPresentationOutcome::Completed)))
        .expect("a finished prompt is recorded");

    let result = ctx.take_prompt_run_result();
    assert!(result.assistant_output.starts_with("Let me check the note first."));
    assert_eq!(result.final_source.as_deref(), Some(draft));

    for outcome in [
        TurnPresentationOutcome::Interrupted,
        TurnPresentationOutcome::Failed,
        TurnPresentationOutcome::Paused,
    ] {
        futures_executor::block_on(ctx.publish_finished_prompt(finished(outcome)))
            .expect("a finished prompt is recorded");
        let result = ctx.take_prompt_run_result();
        assert_eq!(result.final_source, None, "{outcome:?}");
        assert_eq!(result.final_output, "", "{outcome:?}");
    }
}

#[test]
fn the_final_output_is_the_completed_presentation_as_a_plain_surface_shows_it() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    let mut ctx = AskContext::new(config_deps.config(&resolver), deps, PathBuf::from("/w"));
    ctx.output_mode = OutputMode::Json;

    let completed = |assistant: &str, presentation: Option<&str>| {
        let mut finished = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new("prompt"),
            assistant,
        ))));
        finished.presentation_text = presentation.map(str::to_owned);
        finished.terminal_outcome = Some(TurnPresentationOutcome::Completed);
        finished
    };
    let fenced = "```\nconst hook = resume(token);\n```";

    for (finished, expected) in [
        (completed(" **Hello** `there` ", None), "Hello there"),
        (completed("history", Some("Shown **text**")), "Shown text"),
        (completed("history", Some(fenced)), fenced),
    ] {
        futures_executor::block_on(ctx.publish_finished_prompt(finished)).expect("a finished prompt is recorded");
        assert_eq!(ctx.take_prompt_run_result().final_output, expected);
    }
}

#[test]
fn a_json_run_reports_the_turn_usage_whether_or_not_the_turn_failed() {
    for (prompt, expected_error) in [
        ("success", None),
        ("read_failed", Some("ReadFailed")),
        ("permission_required", Some("NonInteractivePermissionRequired")),
    ] {
        let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
            Rc::new(|ctx, _sink, _lifecycle, _runtime_config, job| {
                Box::pin(async move {
                    for (input, output) in [(10, 20), (7, 3)] {
                        trogonai_harness_agent::runtime_deps::UsageTally::report_usage(
                            ctx,
                            trogonai_harness_agent::runtime_deps::ReportedUsage {
                                input: Some(input),
                                output: Some(output),
                            },
                        )
                        .await;
                    }
                    crate::ask::test_fixtures::test_push_assistant_text(ctx, "reported usage").await;
                    match job.prompt.as_str() {
                        "read_failed" => Err(ProcessQueuedPromptError {
                            message: "ReadFailed".to_owned(),
                        }),
                        "permission_required" => Err(ProcessQueuedPromptError {
                            message: "NonInteractivePermissionRequired".to_owned(),
                        }),
                        _ => Ok(()),
                    }
                }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
            });
        let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
        let (write_stdout, stdout) = capturing_write();
        let (write_stderr, stderr) = capturing_write();
        deps.write_stdout = write_stdout;
        deps.write_stderr = write_stderr;
        let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
        let resolver = config_deps.credential_resolver();

        let code = run_with_deps(
            &["--json".to_owned(), "--no-save".to_owned(), prompt.to_owned()],
            config_deps.config(&resolver),
            deps,
        )
        .expect("the turn is reported in the result document");

        assert_eq!(code, u8::from(expected_error.is_some()), "{prompt}");
        let document: serde_json::Value = serde_json::from_str(
            stdout
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str(),
        )
        .expect("the run wrote one JSON object");
        assert_eq!(document["usage"]["input_tokens"], 17, "{prompt}");
        assert_eq!(document["usage"]["output_tokens"], 23, "{prompt}");
        assert_eq!(document["output"], "reported usage", "{prompt}");
        assert_eq!(
            document.get("error").and_then(serde_json::Value::as_str),
            expected_error,
            "{prompt}"
        );
        assert!(
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "{prompt}"
        );
    }
}

#[test]
fn a_json_run_keeps_recovery_progress_off_its_result_document() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_recovery_lifecycle(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["output"], "assistant text");
    assert!(
        document.get("recovery").is_none(),
        "a cleared status leaves nothing for the result document to report"
    );
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "[notice] \u{26a0} Network interrupted \u{b7} waiting for connection\n"
    );
}

/// Splits a `stream-json` run's stdout into its envelope lines and the result line.
fn stream_lines(stdout: &str) -> (Vec<serde_json::Value>, serde_json::Value) {
    let mut lines: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("every stream line is one JSON object"))
        .collect();
    let result = lines.pop().expect("a stream ends with its result line");
    (lines, result)
}

#[test]
fn a_stream_json_run_writes_ordered_envelopes_and_then_its_result() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_recovery_lifecycle(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            "--no-save".to_owned(),
            "hello".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    let stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let (events, result) = stream_lines(&stdout);
    assert!(!events.is_empty(), "the run observed its own text: {stdout}");
    for (index, envelope) in events.iter().enumerate() {
        assert_eq!(envelope["protocol_version"], 1);
        assert_eq!(envelope["seq"], index as u64 + 1, "{stdout}");
        assert!(envelope["session_id"].as_str().is_some_and(|id| !id.is_empty()));
    }
    let text: String = events
        .iter()
        .filter(|envelope| envelope["event"]["type"] == "text_chunk" && envelope["event"]["origin"] == "assistant")
        .filter_map(|envelope| envelope["event"]["text"].as_str())
        .collect();
    assert_eq!(
        text, "assistant text",
        "source text is streamed once, never its rendered copy"
    );
    assert_eq!(result["type"], "result");
    assert_eq!(result["output"], "assistant text");
    assert_eq!(result["exit_code"], 0);
}

#[test]
fn a_stream_json_run_streams_tool_starts_before_a_failed_result() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_tool_then_unauthorized(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--output-format=stream-json".to_owned(),
            "--no-save".to_owned(),
            "hello".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a refused credential is reported rather than raised");

    assert_eq!(code, 3);
    let stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let (events, result) = stream_lines(&stdout);
    let started = events
        .iter()
        .find(|envelope| envelope["event"]["type"] == "tool_started")
        .unwrap_or_else(|| panic!("the tool start is streamed: {stdout}"));
    assert_eq!(started["event"]["call_id"], "r-read");
    assert_eq!(started["event"]["tool_name"], "read_file");
    assert_eq!(result["type"], "result");
    assert_eq!(result["exit_code"], 3);
}

#[test]
fn an_unmet_contract_ends_the_run_with_its_own_exit_code() {
    let ending = RunEnding {
        failed: true,
        auth_failed: false,
        error_code: None,
        stop: Some(PromptOutcome::ContractUnmet),
        paused: false,
        provider_failed: false,
    };
    assert_eq!(ending.exit(), AskExit::ContractUnmet);
}

fn a_contract() -> trogonai_harness_types::contract::TaskContract {
    trogonai_harness_types::contract::TaskContract::from_json(
        r#"{"goal": "g", "checks": [{"id": "t", "run": ["true"]}], "protect": ["tests/**"]}"#,
    )
    .unwrap()
}

#[test]
fn a_contract_denies_its_protected_paths_after_every_command_line_rule() {
    let allow = trogonai_harness_permissions::PermissionRule::new(
        "*",
        "*",
        trogonai_harness_contracts::PermissionAction::Allow,
    );
    let rules = with_contract_protection(std::slice::from_ref(&allow), Some(&a_contract()), PermissionMode::Auto);
    assert_eq!(
        rules,
        vec![
            allow,
            trogonai_harness_permissions::PermissionRule::new(
                "*",
                "tests/**",
                trogonai_harness_contracts::PermissionAction::Deny,
            ),
        ]
    );
}

#[test]
fn a_full_access_run_relies_on_the_digests_rather_than_a_deny_it_would_not_enforce() {
    let rules = with_contract_protection(&[], Some(&a_contract()), PermissionMode::Yolo);
    assert!(rules.is_empty());
    let merged = run_permission_rules(&PermissionRuleSet::default(), false, PermissionMode::Yolo, &rules);
    assert!(
        merged.is_ok(),
        "a contract must not make a full-access run refuse to start"
    );
}

#[test]
fn a_contract_file_that_is_not_a_contract_is_refused_with_its_reason() {
    let dir = std::env::temp_dir().join(format!("trogonai-contract-file-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("contract.json");
    std::fs::write(&path, r#"{"goal": "g", "checks": []}"#).unwrap();
    let invalid = read_contract_file(&path).unwrap_err();
    assert_eq!(invalid.name, INVALID_CONTRACT_FILE);
    assert!(invalid.detail.contains("at least one check"), "{invalid:?}");
    let missing = read_contract_file(&dir.join("missing.json")).unwrap_err();
    assert_eq!(missing.name, CONTRACT_FILE_READ_FAILED);
    assert!(missing.detail.starts_with("failed to read --contract"), "{missing:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn each_contract_refusal_has_a_name_and_an_exit_code() {
    for name in [
        CONTRACT_FILE_READ_FAILED,
        INVALID_CONTRACT_FILE,
        CONTRACT_CHECKER_UNAVAILABLE,
    ] {
        assert_eq!(AskExit::for_error_name(name), AskExit::Usage, "{name}");
    }
    assert_eq!(AskExit::for_error_name(CONTRACT_BASELINE_FAILED), AskExit::Failed);
    assert!(ask_error_notice(CONTRACT_CHECKER_UNAVAILABLE).is_some());
    assert!(ask_error_notice(CONTRACT_BASELINE_FAILED).is_some());
}

fn captured() -> (Arc<std::sync::Mutex<String>>, WriteFn) {
    let sink = Arc::new(std::sync::Mutex::new(String::new()));
    let writer = Arc::clone(&sink);
    let write: WriteFn = Arc::new(move |text: &str| {
        writer.lock().unwrap().push_str(text);
        Ok(())
    });
    (sink, write)
}

#[test]
fn a_json_run_refused_for_its_contract_still_writes_one_result_line() {
    let (stdout, write_stdout) = captured();
    let (stderr, write_stderr) = captured();
    let refusal = ContractRefusal {
        name: INVALID_CONTRACT_FILE,
        detail: "--contract c.json: a contract must name at least one check".to_owned(),
    };

    let exit = report_contract_refusal(&refusal, true, false, &write_stdout, &write_stderr).unwrap();

    assert_eq!(exit, AskExit::Usage.code());
    let written = stdout.lock().unwrap().clone();
    assert_eq!(written.lines().count(), 1, "{written}");
    let result: serde_json::Value = serde_json::from_str(written.trim()).unwrap();
    assert_eq!(result["error"], INVALID_CONTRACT_FILE);
    assert_eq!(result["exit_code"], 2);
    assert!(stderr.lock().unwrap().contains("at least one check"));
}

#[test]
fn a_plain_run_refused_for_its_contract_writes_nothing_to_stdout() {
    let (stdout, write_stdout) = captured();
    let (_, write_stderr) = captured();
    let refusal = ContractRefusal {
        name: CONTRACT_CHECKER_UNAVAILABLE,
        detail: crate::contract_checker_selection::NO_CHECKER.to_owned(),
    };
    report_contract_refusal(&refusal, false, false, &write_stdout, &write_stderr).unwrap();
    assert!(stdout.lock().unwrap().is_empty());
}

fn named(id: &str, attempts: u8) -> trogonai_harness_types::contract::TaskContract {
    trogonai_harness_types::contract::TaskContract::from_json(&format!(
        r#"{{"id": "{id}", "goal": "g", "max_attempts": {attempts},
                "checks": [{{"id": "t", "run": ["true"]}}]}}"#
    ))
    .unwrap()
}

fn stored(id: &str, claims: u8) -> trogonai_harness_session::task_contract::TaskContractRecord {
    trogonai_harness_session::task_contract::TaskContractRecord::new(
        named(id, 3),
        trogonai_harness_types::contract::Baseline::default(),
        claims,
    )
}

#[test]
fn a_run_with_no_contract_anywhere_is_unheld() {
    assert_eq!(contract_start(None, None), Ok(ContractStart::Unheld));
}

#[test]
fn a_new_contract_on_a_fresh_session_is_activated() {
    assert_eq!(
        contract_start(None, Some(named("fix", 3))),
        Ok(ContractStart::Activate(named("fix", 3)))
    );
}

#[test]
fn a_resumed_session_stays_held_to_its_recorded_contract() {
    assert_eq!(
        contract_start(Some(stored("fix", 2)), None),
        Ok(ContractStart::Restore {
            record: stored("fix", 2),
            tightened: None
        })
    );
}

#[test]
fn naming_the_same_contract_again_restores_it_rather_than_retaking_its_baseline() {
    assert_eq!(
        contract_start(Some(stored("fix", 2)), Some(named("fix", 3))),
        Ok(ContractStart::Restore {
            record: stored("fix", 2),
            tightened: None
        })
    );
}

#[test]
fn a_contract_under_a_new_name_replaces_the_recorded_one() {
    assert_eq!(
        contract_start(Some(stored("fix", 3)), Some(named("next", 3))),
        Ok(ContractStart::Activate(named("next", 3)))
    );
}

#[test]
fn a_contract_that_changes_terms_under_the_same_name_is_refused() {
    let refusal = contract_start(Some(stored("fix", 3)), Some(named("fix", 9))).unwrap_err();
    assert!(refusal.detail.contains("loosen"), "{}", refusal.detail);
    assert_eq!(refusal.name, CONTRACT_CONFLICT);
    assert_eq!(AskExit::for_error_name(CONTRACT_CONFLICT), AskExit::Usage);
}

#[test]
fn an_unmet_contract_is_named_in_the_result() {
    assert_eq!(
        reported_error_code(None, AskExit::ContractUnmet).as_deref(),
        Some(CONTRACT_UNMET)
    );
}

#[test]
fn a_recorded_error_outranks_the_contract_name() {
    assert_eq!(
        reported_error_code(Some("ProviderError".to_owned()), AskExit::ContractUnmet).as_deref(),
        Some("ProviderError")
    );
}

#[test]
fn other_exits_keep_a_null_error() {
    for exit in [AskExit::Success, AskExit::Failed, AskExit::StepLimit] {
        assert_eq!(reported_error_code(None, exit), None, "{exit:?}");
    }
}

#[test]
fn an_unmet_contract_result_names_itself_in_both_json_forms() {
    let result = PromptRunResult {
        final_verification: None,
        exit_code: AskExit::ContractUnmet.code(),
        assistant_output: "done".to_owned(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: "m".to_owned(),
        resolved_provider: None,
        session_id: "s".to_owned(),
        tool_calls: Vec::new(),
        step_count: 2,
        error_code: reported_error_code(None, AskExit::ContractUnmet),
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    };
    for line in [
        crate::ask::bridge::render_final_json_result(&result),
        crate::ask::bridge::render_stream_result_line(&result),
    ] {
        let value: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(value["error"], CONTRACT_UNMET, "{line}");
        assert_eq!(value["exit_code"], 7, "{line}");
    }
}

#[test]
fn each_way_a_run_ends_has_its_own_exit_code() {
    let codes: Vec<u8> = [
        AskExit::Success,
        AskExit::Failed,
        AskExit::Usage,
        AskExit::Auth,
        AskExit::Provider,
        AskExit::Paused,
        AskExit::StepLimit,
        AskExit::ContractUnmet,
        AskExit::TimedOut,
    ]
    .into_iter()
    .map(AskExit::code)
    .collect();
    assert_eq!(codes, vec![0, 1, 2, 3, 4, 5, 6, 7, 124]);
}

#[test]
fn a_run_ending_names_its_most_specific_cause() {
    let failed = RunEnding {
        failed: true,
        ..RunEnding::default()
    };
    assert_eq!(RunEnding::default().exit(), AskExit::Success);
    assert_eq!(
        RunEnding {
            stop: Some(PromptOutcome::StepLimit),
            ..RunEnding::default()
        }
        .exit(),
        AskExit::Success,
        "a stop reason on a run that did not fail is not a failure"
    );
    assert_eq!(failed.exit(), AskExit::Failed);
    for (ending, expected) in [
        (
            RunEnding {
                auth_failed: true,
                provider_failed: true,
                stop: Some(PromptOutcome::HttpError),
                ..failed
            },
            AskExit::Auth,
        ),
        (
            RunEnding {
                error_code: Some("CredentialStorageUnavailable"),
                ..failed
            },
            AskExit::Auth,
        ),
        (
            RunEnding {
                stop: Some(PromptOutcome::StepLimit),
                provider_failed: true,
                ..failed
            },
            AskExit::StepLimit,
        ),
        (
            RunEnding {
                paused: true,
                provider_failed: true,
                ..failed
            },
            AskExit::Paused,
        ),
        (
            RunEnding {
                stop: Some(PromptOutcome::RecoveryPaused),
                ..failed
            },
            AskExit::Paused,
        ),
        (
            RunEnding {
                provider_failed: true,
                ..failed
            },
            AskExit::Provider,
        ),
        (
            RunEnding {
                stop: Some(PromptOutcome::RouteRecoveryStopped),
                ..failed
            },
            AskExit::Provider,
        ),
        (
            RunEnding {
                stop: Some(PromptOutcome::Error),
                error_code: Some("ReadFailed"),
                ..failed
            },
            AskExit::Failed,
        ),
    ] {
        assert_eq!(ending.exit(), expected, "{ending:?}");
    }
}

#[test]
fn a_failure_known_only_by_its_name_maps_to_the_exit_it_means() {
    assert_eq!(AskExit::for_error_name("MissingCredentials"), AskExit::Auth);
    assert_eq!(AskExit::for_error_name("CredentialAuthorityChanged"), AskExit::Auth);
    assert_eq!(AskExit::for_error_name("PermissionRulesUnreadable"), AskExit::Usage);
    assert_eq!(AskExit::for_error_name("DenyRuleIgnoredInFullAccess"), AskExit::Usage);
    assert_eq!(AskExit::for_error_name("ReadFailed"), AskExit::Failed);
}

#[test]
fn run_rules_follow_the_settings_rules_so_the_last_match_decides() {
    let settings = PermissionRuleSet::new(vec![PermissionRule::new("edit", "*", PermissionAction::Deny)]);
    let merged = run_permission_rules(
        &settings,
        false,
        PermissionMode::Ask,
        &[PermissionRule::new("edit", "out.txt", PermissionAction::Allow)],
    )
    .expect("readable settings take any rule after them");
    let tool = trogonai_harness_types::ToolName::new("write_file").unwrap();
    assert_eq!(
        merged.decision_for_tool(&tool, "out.txt", RuleDecision::None),
        RuleDecision::Allow
    );
    assert_eq!(
        merged.decision_for_tool(&tool, "other.txt", RuleDecision::None),
        RuleDecision::Deny
    );
}

#[test]
fn only_deny_rules_may_follow_settings_rules_nobody_could_read() {
    let refusal = PermissionRuleSet::new(vec![PermissionRule::new("*", "*", PermissionAction::Deny)]);
    for action in [PermissionAction::Allow, PermissionAction::Ask] {
        assert_eq!(
            run_permission_rules(
                &refusal,
                true,
                PermissionMode::Ask,
                &[
                    PermissionRule::new("bash", "*", PermissionAction::Deny),
                    PermissionRule::new("write_file", "*", action),
                ],
            ),
            Err(RunRulesRefusedError::SettingsUnreadable),
            "{action:?}"
        );
    }
    let kept = run_permission_rules(
        &refusal,
        true,
        PermissionMode::Auto,
        &[PermissionRule::new("bash", "*", PermissionAction::Deny)],
    )
    .expect("a deny cannot widen anything");
    assert_eq!(kept.rules().len(), 2);
    assert_eq!(
        ask_error_notice("PermissionRulesUnreadable"),
        Some(PERMISSION_RULES_UNREADABLE_NOTICE)
    );
}

#[test]
fn a_deny_rule_is_refused_in_full_access_where_no_rule_would_enforce_it() {
    let none = PermissionRuleSet::default();
    assert_eq!(
        run_permission_rules(
            &none,
            false,
            PermissionMode::Yolo,
            &[PermissionRule::new("bash", "touch *", PermissionAction::Deny)],
        ),
        Err(RunRulesRefusedError::DenyIgnoredInFullAccess)
    );
    assert!(
        run_permission_rules(
            &none,
            false,
            PermissionMode::Yolo,
            &[PermissionRule::new("bash", "*", PermissionAction::Allow)],
        )
        .is_ok(),
        "an allow asks full access for nothing it does not already do"
    );
    assert_eq!(
        ask_error_notice("DenyRuleIgnoredInFullAccess"),
        Some(DENY_RULE_IGNORED_IN_FULL_ACCESS_NOTICE)
    );
}

#[test]
fn a_stream_json_option_error_is_still_a_tagged_result_line() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    let (write_stdout, stdout) = capturing_write();
    deps.write_stdout = write_stdout;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            "--bogus".to_owned(),
            "hello".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a bad flag is reported rather than raised");

    assert_eq!(code, 2);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["type"], "result");
    assert_eq!(document["error"], "InvalidAskArgs");
}

#[test]
fn a_json_run_reports_retry_admission_failure_on_stderr() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_retry_admission_failure(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn reports failure");

    assert_eq!(code, 1);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["error"], "TestProviderSerializationFailed");
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("Network interrupted"),
        "retry progress stays on stderr"
    );
}

#[test]
fn a_json_run_keeps_what_a_failed_turn_had_already_said() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_partial_then_read_failed(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "--no-save".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a failed turn is reported in the result document rather than raised");

    assert_eq!(code, 1);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["output"], "partial r\u{e9}sum\u{e9}");
    assert_eq!(document["exit_code"], 1);
    assert_eq!(document["error"], "ReadFailed");
    assert_eq!(document["model"], "model");
    assert_eq!(document["session_id"], "");
    assert_eq!(
        document["tool_calls"].as_array().map(Vec::len),
        Some(0),
        "the turn failed before any tool ran"
    );
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
}

#[test]
fn a_raw_run_propagates_the_failure_the_json_run_reports() {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt_partial_then_read_failed(),
    );
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let error = run_with_deps(
        &["--no-save".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect_err("a raw run has no result document to report the failure in");

    assert_eq!(error.to_string(), "ReadFailed");
    assert_eq!(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
        "partial r\u{e9}sum\u{e9}"
    );
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
}

#[test]
fn no_skills_skips_discovery_and_preloading_for_an_explicit_skill_mention() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    for no_skills in [false, true] {
        let discoveries = Rc::new(Cell::new(0));
        let turns = Rc::new(Cell::new(0));
        let processed = Rc::clone(&turns);
        let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
            Rc::new(move |ctx, _, _, _, _| {
                processed.set(processed.get() + 1);
                assert_eq!(ctx.subagent_skills_prompt.contains("Catalog fixture"), !no_skills);
                assert_eq!(
                    ctx.subagent_explicit_skills_prompt
                        .contains("Private fixture instructions."),
                    !no_skills,
                );
                Box::pin(std::future::ready(Ok(())))
            });
        let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
        let skill_files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_file(
            "/w/.agents/skills/reviewer/SKILL.md",
            "---\nname: reviewer\ndescription: Catalog fixture\n---\n\nPrivate fixture instructions.\n",
        ));
        deps.files = Arc::clone(&skill_files) as Arc<dyn trogonai_harness_host::fs::FileSystem>;
        deps.host = trogonai_harness_host::Host::builder(
            trogonai_harness_host::Capabilities::current(),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.files),
            Arc::new(trogonai_harness_host::memory::OfflineTransport),
            Arc::new(trogonai_harness_host::secrets::NoSecretStore),
            Arc::new(trogonai_harness_host::secrets::NoUrlOpener),
        )
        .with_directories(skill_files)
        .build();
        let discovery_calls = Rc::clone(&discoveries);
        deps.load_skills = Rc::new(move |_, _| {
            discovery_calls.set(discovery_calls.get() + 1);
            let skill = trogonai_harness_skills::Skill::new(
                trogonai_harness_skills::SkillName::new("reviewer").unwrap(),
                "Catalog fixture".to_owned(),
                PathBuf::from("/w/.agents/skills/reviewer"),
                trogonai_harness_skills::SkillSource::WorkspaceShared,
            );
            Box::pin(std::future::ready(LoadedSkills {
                skills: vec![skill],
                ..LoadedSkills::default()
            }))
        });
        let mut args = vec!["--no-save".to_owned()];
        if no_skills {
            args.push("--no-skills".to_owned());
        }
        args.push("$reviewer review this".to_owned());
        let code = run_with_deps(&args, config_deps.config(&resolver), deps).expect("the turn runs");
        assert_eq!(code, 0);
        assert_eq!(turns.get(), 1);
        assert_eq!(discoveries.get(), usize::from(!no_skills));
    }
}

#[test]
fn a_repeated_skill_discovery_warning_reaches_a_person_once() {
    let load_startup_state: LoadStartupStateFn = Rc::new(|default_model, default_agent_step_limit, _run| {
        Ok(
            crate::ask::test_fixtures::test_present_key_truncated_skill_catalog_startup(
                default_model,
                default_agent_step_limit,
            ),
        )
    });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps(
        load_startup_state,
        crate::ask::test_fixtures::test_process_queued_prompt_repeats_skill_diagnostic(),
    );
    deps.load_skills = Rc::new(|_path, _authorities| {
        Box::pin(std::future::ready(
            crate::ask::test_fixtures::test_load_truncated_skills_with_diagnostic(),
        ))
    });
    let (write_stderr, stderr) = capturing_write();
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(&["hello".to_owned()], config_deps.config(&resolver), deps).expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .matches("skill discovery warning:")
            .count(),
        1,
        "the second telling of the same warning is claimed, not shown"
    );
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("skill catalog omitted 1 entries"),
        "truncation is its own notice: {}",
        stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    );
}

#[test]
fn a_no_save_run_never_opens_a_session_store() {
    let (initialize, calls) = crate::ask::test_fixtures::test_count_session_stores();
    let inner = crate::ask::test_fixtures::test_process_queued_prompt();
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(move |ctx, presentation, lifecycle, config, queued| {
            assert!(
                ctx.tool_session_id().is_some(),
                "a no-save turn still needs an ephemeral id for tool attribution"
            );
            inner(ctx, presentation, lifecycle, config, queued)
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = initialize;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--no-save".to_owned(), "hello".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    assert_eq!(calls.get(), 0);
}

#[test]
fn a_no_save_run_completes_through_the_real_model_loop() {
    let reply = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new().answering(
            trogonai_harness_host::memory::ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(reply.as_bytes()),
        ),
    );
    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    // A captured backend for shell to run on: the request offers only the
    // tools this host can run, and shell without one cannot.
    deps.pipeline_spawn = Some(Arc::new(trogonai_harness_host::memory::ScriptedPipeline::answering(
        Vec::new(),
    )));
    let calls = Rc::new(Cell::new(0));
    let session_calls = Rc::clone(&calls);
    deps.initialize_session_stores = Rc::new(move |_ctx| {
        session_calls.set(session_calls.get() + 1);
        Box::pin(std::future::ready(Ok(())))
    });
    let (write_stdout, stdout) = capturing_write();
    deps.write_stdout = write_stdout;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();
    let code = run_with_deps(
        &["--no-save".to_owned(), "--json".to_owned(), "finish once".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a no-save model turn runs");

    assert_eq!(code, 0);
    assert_eq!(calls.get(), 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["output"], "done");
    assert_eq!(document["session_id"], "");
    let request = transport.sent();
    let body = request[0].body.as_deref().expect("the model request has a body");
    assert!(
        String::from_utf8_lossy(body).contains("\"shell\""),
        "a no-save turn still advertises captured shell execution"
    );
}

#[test]
fn a_saved_ask_keeps_provider_messages_apart_and_resumes_with_both() {
    let commentary = "Hi! What would you like help with?";
    let answer = "Hi! What can I help you with?";
    let event = |value: serde_json::Value| format!("data: {value}\n\n");
    let message = |id: &str, phase: &str, text: &str| {
        [
                serde_json::json!({"type": "text-start", "id": id, "providerMetadata": {"openai": {"itemId": id, "phase": phase}}}),
                serde_json::json!({"type": "text-delta", "id": id, "delta": &text[..8]}),
                serde_json::json!({"type": "text-delta", "id": id, "delta": &text[8..]}),
                serde_json::json!({"type": "text-end", "id": id}),
            ]
            .into_iter()
            .map(event)
            .collect::<String>()
    };
    let stop = event(serde_json::json!({"type": "finish", "finishReason": {"unified": "stop", "raw": "stop"}}));
    let first = [
        message("msg_commentary", "commentary", commentary),
        message("msg_answer", "final_answer", answer),
        stop.clone(),
    ]
    .concat();
    let resumed = [
        event(serde_json::json!({"type": "text-delta", "id": "t1", "delta": "Resumed reply."})),
        stop,
    ]
    .concat();
    let stream = |body: &str| {
        trogonai_harness_host::memory::ScriptedReply::new(200)
            .header("content-type", "text/event-stream")
            .body(body.as_bytes())
    };
    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(stream(&first))
            .answering(stream(&resumed)),
    );
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    let ask = |args: &[&str]| {
        let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
            Rc::new(|ctx, semantic, lifecycle, config, queued| {
                Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                    ctx, semantic, lifecycle, config, queued,
                ))
            });
        let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
        deps.load_startup_state =
            Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
        deps.home_dir = Some(Arc::clone(&home));
        deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));
        let (write_stdout, stdout) = capturing_write();
        let (write_stderr, stderr) = capturing_write();
        deps.write_stdout = write_stdout;
        deps.write_stderr = write_stderr;
        let config_deps = ScriptedAskConfigDeps::new(transport.clone());
        let resolver = config_deps.credential_resolver();
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();

        let code = run_with_deps(&args, config_deps.config(&resolver), deps).expect("a saved model turn runs");

        assert_eq!(
            code,
            0,
            "stderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        );
        let document: serde_json::Value = serde_json::from_str(
            stdout
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str(),
        )
        .expect("the run wrote one JSON object");
        document
    };

    let said = ask(&["--json", "--auto", "Say hello."]);
    let separated = format!("{commentary}\n\n{answer}");
    assert_eq!(said["output"], separated.as_str());
    assert_eq!(said["final_output"], separated.as_str());
    let session_id = said["session_id"].as_str().expect("a session id").to_owned();

    let again = ask(&["--json", "--auto", "--resume-id", &session_id, "Say it again."]);
    assert_eq!(again["final_output"], "Resumed reply.");

    let sent = transport.sent();
    assert_eq!(sent.len(), 2);
    let body: serde_json::Value =
        serde_json::from_slice(sent[1].body.as_deref().expect("a request body")).expect("json");
    let assistants: Vec<&serde_json::Value> = body["prompt"]
        .as_array()
        .expect("a prompt")
        .iter()
        .filter(|entry| entry["role"] == "assistant")
        .collect();
    assert_eq!(assistants.len(), 1);
    let replayed: Vec<&str> = assistants[0]["content"]
        .as_array()
        .expect("assistant content")
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect();
    for message in [commentary, answer] {
        assert!(
            replayed.iter().any(|text| text.contains(message)),
            "{message:?} is missing from {replayed:?}"
        );
    }
}

#[test]
#[cfg(unix)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "the test re-executes itself and the child recognises its role through a process environment marker"
    )
)]
fn headless_ask_reads_the_profile_model() {
    const CHILD: &str = "TROGONAI_AGENT_TEST_HEADLESS_PROFILE_CHILD";
    const TEST: &str = "ask::run::tests::headless_ask_reads_the_profile_model";

    if std::env::var_os(CHILD).is_some() {
        let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
        let resolver = config_deps.credential_resolver();
        let startup = load_startup_from_process(&config_deps.config(&resolver), &RunRoute::saved())
            .expect("headless startup loads");
        assert_eq!(startup.selected_model, "profile/model");
        return;
    }

    let unique = format!(
        "trogonai-headless-profile-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time moves forward")
            .as_nanos()
    );
    let home = std::fs::canonicalize(std::env::temp_dir())
        .expect("the temporary root resolves")
        .join(unique);
    let profile = home.join(".trogonai-agent");
    std::fs::create_dir_all(&profile).expect("the profile directory is created");
    // The profile is private state, so the directory and the settings file are
    // made owner-only whatever umask the machine carries: a store that finds a
    // home its group can write refuses it, and a shared box runs with umask 0002,
    // under which `create_dir_all` and `write` leave both group-writable.
    std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o700))
        .expect("the profile directory is the owner's alone");
    std::fs::write(
        profile.join("settings.json"),
        br#"{"provider":"gateway","models":{"gateway":"profile/model"}}"#,
    )
    .expect("the profile settings are written");
    std::fs::set_permissions(profile.join("settings.json"), std::fs::Permissions::from_mode(0o600))
        .expect("the profile settings are the owner's alone");

    let output = std::process::Command::new(std::env::current_exe().expect("the test executable has a path"))
        .args(["--exact", TEST, "--nocapture"])
        .env("HOME", &home)
        .env(CHILD, "1")
        .output()
        .expect("the isolated headless startup test runs");
    let _ = std::fs::remove_dir_all(&home);

    assert!(
        output.status.success(),
        "child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn headless_ask_resolves_the_gateway_credential_shared_with_search() {
    let credential = trogonai_harness_acp::resolved_credential::ResolvedCredential::unresolved();
    let observed = credential.clone();
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(move |_ctx, _presentation, _lifecycle, _config, _queued| {
            assert!(
                trogonai_harness_gateway::CredentialSeam::credential(&observed).is_some(),
                "the credential resolved for the turn must reach the shared search seam"
            );
            Box::pin(std::future::ready(Ok(())))
        });
    let deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let mut config = config_deps.config(&resolver);
    config.gateway_credential = Some(credential);

    let code = run_with_deps(&["hello".to_owned()], config, deps).expect("the turn runs");

    assert_eq!(code, 0);
}

#[test]
fn a_one_off_child_refusal_names_itself_in_json() {
    let (deps, stdout, stderr) = one_off_refusing_deps();
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "what next".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("a --json run reports the refusal in its result document");

    assert_eq!(code, 1);
    assert!(
        stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    assert_eq!(document["error"], ONE_OFF_SESSION_NOT_RESUMABLE);
}

#[test]
fn a_tool_call_that_never_ran_is_still_reported_as_a_record() {
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    trogonai_harness_types::ToolName::new("no_such_tool").expect("a tool name"),
                    "{}".to_owned(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("an unsupported name is a failed result, not a run error");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Failure,
                    "no registry in this run publishes \"no_such_tool\""
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let options = RunOptions {
        offered_tools: offered_tools::OfferedTools::Every,
        provider_override: None,
        run_settings: trogonai_harness_config::settings_registry::RunSettings::default(),
        output_mode: OutputMode::Json,
        ..run_options_for(deps, false, true)
    };

    let result =
        run_prompt_internal("use the tool", None, config_deps.config(&resolver), options, None).expect("the turn runs");

    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].name, "no_such_tool");
    assert_eq!(result.tool_calls[0].status, "error");
}

/// Drives a `web_fetch` call all the way from dispatch to the JSON this
/// process writes to stdout: a fake network stands in for the wire, but
/// the tool registry, the real [`trogonai_harness_tooling::Dispatcher`] reached through
/// [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`], and
/// [`crate::ask::bridge::render_final_json_result`] are the same code a
/// production `trogonai-agent ask --json` run uses. `WebSearchTool` cannot get the
/// same test: it answers
/// [`trogonai_harness_contracts::Tool::is_provider_executed`] with `true`, so the
/// provider executes it and trogonai's own dispatcher never sees the call;
/// that path is covered where it actually runs, in
/// `trogonai_harness_agent/tests/turn_loop.rs`.
#[test]
fn a_web_fetch_call_is_dispatched_fetched_and_reported_in_the_final_json() {
    struct Anywhere;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::AddressResolver for Anywhere {
        async fn resolve(
            &self,
            _host: &str,
            _port: u16,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<Vec<std::net::IpAddr>, trogonai_harness_tools::http_fetch::TransportFailureError> {
            Ok(vec![std::net::IpAddr::V4(std::net::Ipv4Addr::new(93, 184, 216, 34))])
        }
    }

    struct OnePage;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::PinnedConnector for OnePage {
        async fn get(
            &self,
            _target: &trogonai_harness_tools::http_fetch::PinnedTarget<'_>,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<
            trogonai_harness_tools::http_fetch::ConnectorResponse,
            trogonai_harness_tools::http_fetch::TransportFailureError,
        > {
            Ok(trogonai_harness_tools::http_fetch::ConnectorResponse {
                status: trogonai_harness_types::HttpStatus::new(200),
                body: b"<html><body><h1>fetched</h1></body></html>".to_vec(),
                location: None,
                content_encoding: None,
                content_encoding_count: 0,
                content_type: Some(b"text/html".to_vec()),
            })
        }
    }

    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    trogonai_harness_types::ToolName::new("web_fetch").expect("a tool name"),
                    serde_json::json!({"url": "https://example.test/page"}).to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a wired web_fetch tool runs, not returns a run error");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success,
                    "a scripted 200 response is a successful fetch"
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(Arc::new(
            trogonai_harness_tools::web_fetch::WebFetchTool::new().fetching_through(
                trogonai_harness_tools::web_fetch::FetchTransport::new(Arc::new(Anywhere), Arc::new(OnePage)),
            ),
        ))
        .expect("an empty registry has no name to collide with");
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "fetch it".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["name"], "web_fetch");
    assert_eq!(tool_calls[0]["status"], "success");
    assert_eq!(tool_calls[0]["web_fetch"]["status"], 200);
    assert_eq!(tool_calls[0]["web_fetch"]["cache_hit"], false);
}

/// The "commands" slice of item 289: a `shell` call, the tool through
/// which every supported command actually runs, dispatched the same way
/// [`a_web_fetch_call_is_dispatched_fetched_and_reported_in_the_final_json`]
/// dispatches `web_fetch`, through the same real
/// [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`] seam and the same
/// production [`run_with_deps`].
///
/// [`trogonai_harness_tools::shell::ShellTool`] needs a managed-execution
/// [`trogonai_harness_tooling::managed_execution::Runtime`] to run anything, and a
/// `run` call is a captured command, so the tool has to be authorized
/// with a [`trogonai_harness_tooling::command_admission::CommandExecutionAuthority::ShellAllowed`]
/// fingerprint before the call, mirroring how
/// `trogonai_harness_tools/src/shell/call.rs`'s own `exec` test fixture does it. The
/// fingerprint has to match what `call_run` actually resolves: the
/// command text, the workspace root the fixture's `StartupState` names
/// (`/tmp/trogonai-test`, left as the call's `cwd` so `resolve_cwd` returns it
/// directly without a filesystem lookup), and the environment
/// `command_environment` derives from a fixed login shell and target OS.
/// The pipeline itself is [`trogonai_harness_host::memory::ScriptedPipeline`], the same
/// in-memory process fake `trogonai-harness-tooling`'s own managed-execution tests use,
/// so no real process ever runs.
#[test]
fn a_shell_call_is_dispatched_run_and_reported_in_the_final_json() {
    let target_os = if cfg!(target_os = "macos") {
        trogonai_harness_permissions::command_effect::TargetOs::MacOs
    } else {
        trogonai_harness_permissions::command_effect::TargetOs::Linux
    };
    let login_shell = std::path::Path::new("/bin/bash");
    let environment = trogonai_harness_tools::shell::command_environment(
        trogonai_harness_contracts::CapturedCommandHost::Native,
        Some(login_shell),
        None,
        target_os,
    )
    .expect("a fixed login shell and target OS settle an environment");
    let command_context = trogonai_harness_tooling::command_admission::CommandContext::new(
        "true",
        "/tmp/trogonai-test",
        false,
        target_os,
    )
    .with_environment(environment);
    let authority = trogonai_harness_tooling::command_admission::CommandExecutionAuthority::ShellAllowed {
        fingerprint: trogonai_harness_tooling::command_admission::AdmissionFingerprint::new(&command_context),
        source: trogonai_harness_tooling::command_admission::ShellAuthorizationSource::Yolo,
    };

    let spawn = std::sync::Arc::new(trogonai_harness_host::memory::ScriptedPipeline::answering(vec![
        trogonai_harness_host::PipelineEvent::Wrote {
            stage: 0,
            stream: trogonai_harness_host::PipelineStream::Stdout,
            bytes: b"true\n".to_vec(),
        },
        trogonai_harness_host::PipelineEvent::Ended {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::ExitStatus::Code(0),
        },
    ]));
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let runtime = std::sync::Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
        Some(spawn as std::sync::Arc<dyn trogonai_harness_host::PipelineSpawn>),
        std::sync::Arc::new(clock.clone()),
        std::sync::Arc::new(trogonai_harness_host::memory::FixedTimer::on(clock)),
        target_os,
    ));
    let shell_tool = trogonai_harness_tools::shell::ShellTool::new()
        .served_by(runtime)
        .login_shell(login_shell);

    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(move |ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            let authority = authority.clone();
            Box::pin(async move {
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    trogonai_harness_types::ToolName::new("shell").expect("a tool name"),
                    serde_json::json!({"action": "run", "command": "true"}).to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::RunCommand(authority),
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a wired shell tool runs, not returns a run error");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success,
                    "a scripted, successfully-exiting run is a successful call: {:?}",
                    outcome.model_output
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
    )]
    let shell_tool = Arc::new(shell_tool);
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(shell_tool)
        .expect("an empty registry has no name to collide with");
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    let (persist_yolo_acknowledgment, _yolo_calls, _yolo_warned_first) = counting_yolo_persistence(&stderr);
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    deps.persist_yolo_acknowledgment = persist_yolo_acknowledgment;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "--yolo".to_owned(), "run a command".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["name"], "shell");
    assert_eq!(tool_calls[0]["status"], "success");
}

/// The claim under test: a dispatched `web_fetch` call now carries `deps.cancel` all the way to the connector that does its I/O. `ToolContext` (`trogonai_harness_contracts/src/tool.rs`) carries a `cancel` field, threaded through every production construction site (`ask/tool_machine.rs`, `trogonai_harness_acp/src/prompt/tool_machine.rs`, `entry/mod.rs`) from the run's own `deps.cancel` (`trogonai_harness_host::cancel::CancelToken`, the same token [`AskContext::cancel_requested`] already reads between steps).
///
/// This drives one real `web_fetch` call through
/// [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`], the same
/// production seam the test above uses, but the fake connector blocks
/// until the test has confirmed the call is in flight, cancels
/// `deps.cancel` while it is still blocked, and only then lets it
/// finish. Cancellation reaches the call once the connector returns: the
/// call answers `ToolError::Cancelled`, which `Dispatcher::run` maps to
/// `ToolStatus::Cancelled` and `execution_result_from_dispatch` in turn
/// maps to `ToolExecutionStatus::Failure` with `cancelled: true` --
/// there is no third, cancellation-specific `ToolExecutionStatus`
/// variant, so `Failure` is what a cancelled call reports.
///
/// This proves `deps.cancel` reaches the executor, nothing more: it
/// drives `ToolExecutor::execute` directly through a hand-rolled
/// `process` closure, not the shipped model-driven turn loop. For the
/// stricter claim -- that the real entry,
/// [`crate::ask::agent_deps::process_queued_prompt_default`], ever
/// constructs and dispatches this call in the first place -- see
/// [`a_web_fetch_call_cancelled_mid_flight_never_reaches_the_shipped_tools_completion`]
/// below. Do not read this test's green as covering that claim.
#[test]
fn a_cancellation_requested_mid_call_stops_an_in_flight_web_fetch() {
    struct Anywhere;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::AddressResolver for Anywhere {
        async fn resolve(
            &self,
            _host: &str,
            _port: u16,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<Vec<std::net::IpAddr>, trogonai_harness_tools::http_fetch::TransportFailureError> {
            Ok(vec![std::net::IpAddr::V4(std::net::Ipv4Addr::new(93, 184, 216, 34))])
        }
    }

    /// A connector that announces it has started, then blocks until the
    /// test releases it -- so the test can guarantee cancellation lands
    /// strictly inside the call's window, not before or after it.
    struct GatedConnector {
        started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
        proceed: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::PinnedConnector for GatedConnector {
        async fn get(
            &self,
            _target: &trogonai_harness_tools::http_fetch::PinnedTarget<'_>,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<
            trogonai_harness_tools::http_fetch::ConnectorResponse,
            trogonai_harness_tools::http_fetch::TransportFailureError,
        > {
            self.started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .send(())
                .expect("the test is waiting for this call to start");
            self.proceed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv()
                .expect("the test releases this call once it has cancelled");
            Ok(trogonai_harness_tools::http_fetch::ConnectorResponse {
                status: trogonai_harness_types::HttpStatus::new(200),
                body: b"<html><body><h1>fetched</h1></body></html>".to_vec(),
                location: None,
                content_encoding: None,
                content_encoding_count: 0,
                content_type: Some(b"text/html".to_vec()),
            })
        }
    }

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (proceed_tx, proceed_rx) = std::sync::mpsc::channel();

    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    trogonai_harness_types::ToolName::new("web_fetch").expect("a tool name"),
                    serde_json::json!({"url": "https://example.test/page"}).to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a wired web_fetch tool runs, not returns a run error");
                // `outcome.status` alone cannot carry this: every non-`Success`
                // `ToolStatus` collapses to the same `Failure` in
                // `execution_result_from_dispatch`, so a cancelled call and an
                // ordinarily-failed call are indistinguishable there. `cancelled`
                // and `model_output` are the two places that distinction survives:
                // `cancelled` is read straight off the `ToolStatus::Cancelled`
                // discriminant, and `model_output` carries the literal text
                // `Dispatcher::failure` gave the cancelled outcome, not a generic
                // failure message a different error path could also produce.
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Failure,
                    "cancellation was requested while this call was blocked mid-flight, \
                         and deps.cancel now reaches web_fetch, so the call must report \
                         Failure rather than running to its scripted success"
                );
                assert!(
                    outcome.cancelled,
                    "a call that stopped because of cancellation must say so on \
                         ToolExecutionResult::cancelled, not just report a bare failure"
                );
                assert!(
                    outcome.model_output.contains("cancelled"),
                    "the reported failure must be traceable to cancellation specifically, \
                         not merely be some failure that happens to coincide with it: \
                         model_output was {:?}",
                    outcome.model_output,
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(Arc::new(
            trogonai_harness_tools::web_fetch::WebFetchTool::new().fetching_through(
                trogonai_harness_tools::web_fetch::FetchTransport::new(
                    Arc::new(Anywhere),
                    Arc::new(GatedConnector {
                        started: std::sync::Mutex::new(started_tx),
                        proceed: std::sync::Mutex::new(proceed_rx),
                    }),
                ),
            ),
        ))
        .expect("an empty registry has no name to collide with");
    let cancel_for_thread = deps.cancel.clone();
    let cancel_for_assert = deps.cancel.clone();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let canceller = std::thread::spawn(move || {
        started_rx.recv().expect("the connector reports it has started");
        assert!(
            !cancel_for_thread.is_cancelled(),
            "cancellation must land strictly inside the call's window, not before it"
        );
        cancel_for_thread.cancel();
        proceed_tx
            .send(())
            .expect("release the connector now that it has been cancelled");
    });

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "fetch it".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    canceller.join().expect("the canceller thread does not panic");
    assert!(
        cancel_for_assert.is_cancelled(),
        "the call must have actually been cancelled mid-flight for this test to say anything"
    );

    assert_eq!(code, 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["name"], "web_fetch");
    assert_eq!(
        tool_calls[0]["status"], "error",
        "a mid-flight cancellation request must be visible on this call's recorded outcome"
    );
    assert!(
        tool_calls[0].get("web_fetch").is_none(),
        "a cancelled call carries no dispatch observations, so it has no completion to \
             report: capture_tool_execution_result records a cancelled outcome the same way \
             it records any other Failure, and the `web_fetch` key only appears when \
             ToolExecutionResult::web_fetch_completion is Some"
    );
}

/// The claim under test: a dispatched `web_search` call now carries
/// `deps.cancel` all the way to the [`trogonai_harness_tooling::web_search_provider::SearchProvider`]
/// that does its I/O, the same gap [`WebSearchTool::call`] had before
/// this test existed -- it built a fresh, never-cancelled
/// `CancelToken::new()` on every call rather than forwarding
/// `context.cancel`, so `deps.cancel` could never reach a search no
/// matter how it was wired. `WebSearchRuntime::execute`
/// (`trogonai_harness_tooling/src/web_search_runtime.rs`) already rechecks its
/// `cancel` argument before ever asking the provider and threads the
/// same token into `ProviderRequest::cancel`, so once the real token is
/// forwarded, a provider that honours it can answer `Cancelled` on its
/// own; that is what the gated provider below does once released.
///
/// Structured the same way as
/// [`a_cancellation_requested_mid_call_stops_an_in_flight_web_fetch`]
/// above: the fake provider blocks until the test has confirmed the
/// call is in flight, cancels `deps.cancel` while it is still blocked,
/// and only then lets it finish.
///
/// Same limit as its `web_fetch` twin above: this proves `deps.cancel`
/// reaches the executor, not that the shipped
/// [`crate::ask::agent_deps::process_queued_prompt_default`] entry ever
/// dispatches the call at all. See
/// [`a_web_search_call_cancelled_mid_flight_never_reaches_the_shipped_tools_completion`]
/// below for that claim. Do not read this test's green as covering it.
#[test]
fn a_cancellation_requested_mid_call_stops_an_in_flight_web_search() {
    /// A provider that announces it has started, then blocks until the
    /// test releases it -- so the test can guarantee cancellation lands
    /// strictly inside the call's window, not before or after it.
    struct GatedProvider {
        policy: trogonai_harness_tooling::web_search_policy::WebSearchPolicy,
        started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
        proceed: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    #[async_trait::async_trait]
    impl trogonai_harness_tooling::web_search_provider::SearchProvider for GatedProvider {
        fn policy(&self) -> &trogonai_harness_tooling::web_search_policy::WebSearchPolicy {
            &self.policy
        }

        async fn execute(
            &self,
            request: trogonai_harness_tooling::web_search_contract::ProviderRequest,
            _progress: &mut (dyn for<'p> FnMut(trogonai_harness_tooling::web_search_contract::Progress<'p>) + Send),
        ) -> Result<
            trogonai_harness_tooling::web_search_contract::ProviderResponse,
            trogonai_harness_tooling::web_search_provider::SearchProviderError,
        > {
            self.started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .send(())
                .expect("the test is waiting for this call to start");
            self.proceed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv()
                .expect("the test releases this call once it has cancelled");
            if request.cancel.is_cancelled() {
                return Err(trogonai_harness_tooling::web_search_provider::SearchProviderError::Cancelled);
            }
            Ok(trogonai_harness_tooling::web_search_contract::ProviderResponse {
                content: Vec::new(),
                stop_reason: None,
                usage: None,
            })
        }
    }

    fn policy() -> trogonai_harness_tooling::web_search_policy::WebSearchPolicy {
        trogonai_harness_tooling::web_search_policy::WebSearchPolicy {
            preferred_backends: vec![trogonai_harness_tooling::web_search_contract::SearchBackendId::new(
                "test.backend",
            )],
            backend_policies: vec![trogonai_harness_tooling::web_search_policy::BackendPolicy {
                id: trogonai_harness_tooling::web_search_contract::SearchBackendId::new("test.backend"),
                features: trogonai_harness_tooling::web_search_contract::BackendCapabilities {
                    max_uses: trogonai_harness_tooling::web_search_contract::BackendFeatureMode::BestEffort,
                    allowed_domains: trogonai_harness_tooling::web_search_contract::BackendFeatureMode::PassThrough,
                    blocked_domains: trogonai_harness_tooling::web_search_contract::BackendFeatureMode::PassThrough,
                    ordered_sources: true,
                    usage: true,
                    terminal_incomplete: true,
                    timeout: true,
                    cancellation: true,
                    result_bounds: trogonai_harness_tooling::web_search_contract::BackendFeatureMode::PostFilter,
                },
            }],
            ..trogonai_harness_tooling::web_search_policy::WebSearchPolicy::default()
        }
    }

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (proceed_tx, proceed_rx) = std::sync::mpsc::channel();

    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    trogonai_harness_types::ToolName::new("web_search").expect("a tool name"),
                    serde_json::json!({"query": "anything"}).to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a wired web_search tool runs, not returns a run error");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Failure,
                    "cancellation was requested while this call was blocked mid-flight, \
                         and deps.cancel now reaches web_search, so the call must report \
                         Failure rather than running to its scripted success"
                );
                assert!(
                    outcome.cancelled,
                    "a call that stopped because of cancellation must say so on \
                         ToolExecutionResult::cancelled, not just report a bare failure"
                );
                assert!(
                    outcome.model_output.contains("cancelled"),
                    "the reported failure must be traceable to cancellation specifically, \
                         not merely be some failure that happens to coincide with it: \
                         model_output was {:?}",
                    outcome.model_output,
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(Arc::new(
            trogonai_harness_tools::web_search::WebSearchTool::new().searching_with(Arc::new(
                trogonai_harness_tooling::WebSearchRuntime::new(
                    Arc::new(GatedProvider {
                        policy: policy(),
                        started: std::sync::Mutex::new(started_tx),
                        proceed: std::sync::Mutex::new(proceed_rx),
                    }),
                    Arc::new(trogonai_harness_host::Tracer::disabled()),
                ),
            )),
        ))
        .expect("an empty registry has no name to collide with");
    let cancel_for_thread = deps.cancel.clone();
    let cancel_for_assert = deps.cancel.clone();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let canceller = std::thread::spawn(move || {
        started_rx.recv().expect("the provider reports it has started");
        assert!(
            !cancel_for_thread.is_cancelled(),
            "cancellation must land strictly inside the call's window, not before it"
        );
        cancel_for_thread.cancel();
        proceed_tx
            .send(())
            .expect("release the provider now that it has been cancelled");
    });

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "search it".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    canceller.join().expect("the canceller thread does not panic");
    assert!(
        cancel_for_assert.is_cancelled(),
        "the call must have actually been cancelled mid-flight for this test to say anything"
    );

    assert_eq!(code, 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["name"], "web_search");
    assert_eq!(
        tool_calls[0]["status"], "error",
        "a mid-flight cancellation request must be visible on this call's recorded outcome"
    );
    assert!(
        tool_calls[0].get("web_search").is_none(),
        "a cancelled call carries no dispatch observations, so it has no completion to \
             report: capture_tool_execution_result records a cancelled outcome the same way \
             it records any other Failure, and the `web_search` key only appears when \
             ToolExecutionResult::web_search_completion is Some"
    );
}

/// The text the model is actually shown for one tool call's result, out
/// of the request body a follow-up turn sends. Recovered rather than
/// asserted-into-existence: `RuleMatchPattern`/`ToolResultAccounting`
/// plumbing is production's, not the test's, so finding this proves the
/// wiring rather than assuming it.
///
/// `tool_result_part` (`trogonai_harness_gateway::request_body`) gives a denied call's
/// entry a dedicated `output.type: "execution-denied"`, distinct from an
/// ordinary failure's `"error-text"` -- itself already a signal only a
/// denial produces, set from `permission_denial_reason(content).is_some()`.
/// `output.reason` carries `content` verbatim, which is
/// `PermissionDenied::to_json()` (`trogonai_harness_agent::step_run::settle_denied_call`),
/// unmodified by anything in between. Panics with the full body on any
/// shape this does not expect, so a caller that gets this far can trust
/// what it returns rather than re-deriving it.
fn denied_tool_result_output<'a>(body: &'a serde_json::Value, tool_call_id: &str) -> &'a serde_json::Value {
    body["prompt"]
        .as_array()
        .expect("a request body carries a prompt array")
        .iter()
        .find_map(|message| {
            message["content"]
                .as_array()?
                .iter()
                .find(|part| part["type"] == "tool-result" && part["toolCallId"] == tool_call_id)
        })
        .unwrap_or_else(|| panic!("no tool-result part for {tool_call_id:?} in request body: {body}"))
        .get("output")
        .unwrap_or_else(|| panic!("a tool-result part carries an output: {body}"))
}

/// Drives a `web_fetch` call all the way from a scripted model turn
/// through [`crate::ask::agent_deps::process_queued_prompt_default`], the
/// same entry production wires in (`ask/run.rs:2023-2028`), so the call
/// the model asks for is admitted (or refused) by the same
/// [`trogonai_harness_permissions::gate::RuleGate`] production reaches through
/// [`crate::ask::tool_world::AskCallPermission`].
///
/// Every other "real dispatch" test in this module hand-builds a
/// [`ToolCall`] and reaches it through
/// [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`] directly, skipping
/// the model-driven turn loop: nothing in them proves the shipped
/// `process_queued_prompt_default` ever constructs that call or routes it
/// to dispatch. That path still reaches the real gate -- `execute` ->
/// [`trogonai_harness_agent::tool_runtime::execute_authorized`] -> ... ->
/// `Dispatcher::dispatch`, whose admission calls
/// `self.gate.evaluate(..)` (`trogonai_harness_tooling/src/dispatch.rs:187-189`) --
/// but the fixture behind those tests
/// (`ask/test_fixtures.rs`'s `test_prompt_run_deps*`) hardcodes
/// `settings_store: None` unconditionally, so that gate runs in a
/// configuration no real user has: no settings-sourced permission rules
/// at all, only whatever the test seeds directly.
///
/// `web_fetch`'s risk is `ReadOnly`, so an absent rule always
/// auto-allows it (`RuleGate::fallback`) regardless of
/// `PermissionMode`, and the only way to force a real refusal is an
/// explicit deny rule, which is what `permission_rules` below installs.
/// `RuleGate::evaluate` short-circuits an explicit `Deny` to
/// [`trogonai_harness_contracts::permission::PermissionDecision::policy_denied`]
/// *before* it ever tries to ask a person, so this run stays headless
/// under `PermissionMode::Ask` without ever touching the
/// `Unavailable`-only prompter this fixture wires.
///
/// The two connectors the registered [`trogonai_harness_tools::web_fetch::WebFetchTool`]
/// is built over panic if ever called, so a regression that let the
/// denied call through would fail loudly rather than silently pass.
#[test]
fn a_web_fetch_call_a_permission_rule_denies_never_reaches_the_shipped_tool() {
    struct NeverResolves;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::AddressResolver for NeverResolves {
        async fn resolve(
            &self,
            _host: &str,
            _port: u16,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<Vec<std::net::IpAddr>, trogonai_harness_tools::http_fetch::TransportFailureError> {
            panic!("a denied web_fetch call must never reach the address resolver");
        }
    }

    struct NeverConnects;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::PinnedConnector for NeverConnects {
        async fn get(
            &self,
            _target: &trogonai_harness_tools::http_fetch::PinnedTarget<'_>,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<
            trogonai_harness_tools::http_fetch::ConnectorResponse,
            trogonai_harness_tools::http_fetch::TransportFailureError,
        > {
            panic!("a denied web_fetch call must never reach the connector");
        }
    }

    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"web_fetch\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"url\\\":\\\"https://example.test/page\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"web_fetch\",\"input\":{\"url\":\"https://example.test/page\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a denial was reported back\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    // Registered through the same `register_native_web_tools_fetching`
    // (`entry/native_web.rs`) production uses, not a locally constructed
    // `WebFetchTool`: this proves the tool this test denies is the one
    // the shipped registry actually advertises, built the identical way
    // `entry::native_web::register_native_web_tools` builds it, with only
    // the DNS resolver and connector swapped for panic-on-contact fakes.
    // `web_search` is never called by this test's scripted turn, so
    // `crate::entry::UnavailableSearchProvider` -- the same idle-search
    // fixture `test_fixtures.rs`'s default deps already use -- stands in
    // for it.
    let mut registry = trogonai_harness_tooling::Registry::new();
    crate::entry::native_web::register_native_web_tools_fetching(
        &mut registry,
        Arc::new(crate::entry::UnavailableSearchProvider::default()),
        Arc::new(trogonai_harness_host::Tracer::disabled()),
        trogonai_harness_tools::web_fetch::FetchTransport::new(Arc::new(NeverResolves), Arc::new(NeverConnects)),
    );
    deps.tool_registry = registry;
    // `test_prompt_run_deps_scripted`'s default `initialize_session_stores`
    // is a no-op that leaves `ctx.writable` at `None`
    // (`test_fixtures.rs`). That is fine for tests that reach a tool
    // through `ToolExecutor::execute` directly, but the real dispatcher
    // this test drives builds its `ToolMachine` through
    // `AskContext::tool_machine`, which needs `tool_session_id()` to
    // resolve from a real open session; without one, admission never
    // even starts. Opens a real in-memory writable session the same way
    // `test_session_stores_over` does for `OfflineTransport`-typed tests,
    // just typed for `SharedScriptedTransport` here.
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    // A rule denying `web_fetch` outright, under `PermissionMode::Ask`:
    // the strictest mode where a decision is genuinely asked for, not
    // `Yolo`, which `RuleGate::evaluate` short-circuits before any rule
    // is even read.
    //
    // `web_fetch` rules are matched differently from every other tool's:
    // `PermissionRuleSet::matched_web_fetch` (trogonai_harness_permissions/src/rule.rs)
    // compares the target by exact equality against a canonical
    // `domain:` pattern, not a glob, so the pattern must name the exact
    // host the scripted call fetches (`example.test`, from the URL
    // below) rather than a wildcard.
    let load_startup_state: LoadStartupStateFn = Rc::new(|model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_startup(model, steps);
        state.permission_mode = PermissionMode::Ask;
        state.permission_rules = PermissionRuleSet::new(vec![trogonai_harness_permissions::PermissionRule::new(
            "web_fetch",
            "domain:example.test",
            trogonai_harness_contracts::PermissionAction::Deny,
        )]);
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "fetch it".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    // The turn keeps going after a denied call (`dispatch_one_call`
    // returns `SerialCall::Next`, not an error), so the model's
    // follow-up text, scripted only into the second reply, reaching
    // stdout is itself proof the denial was fed back rather than the
    // run aborting.
    assert!(
        document["output"]
            .as_str()
            .unwrap_or_default()
            .contains("a denial was reported back"),
        "the model's follow-up after the denial should reach the final JSON, got: {document}"
    );
    assert_eq!(
        transport.sent().len(),
        2,
        "exactly the scripted round trip should run: the tool call, then the denial fed back"
    );

    // Formerly a known gap, asserted here rather than left implicit: production's `process_queued_prompt_default` used to wire `TurnRunSeams { rejected: None, .. }` unconditionally (`crate::ask::agent_deps`), so `settle_denied_call` (`trogonai_harness_agent::step_run`) never had anywhere to record a refusal, and a denied call was entirely absent from the one machine-readable record a headless run produces. `rejected` now wires `Some(ctx)`, reaching `RejectedCallRecorder for AskContext` (`crate::ask::tool_permission`), so the denied call is recorded the same way a tool-raised failure already was: `status: "error"`. `tool_records.rs`'s `append_tool_call_record` mirrors that gate.
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["name"], "web_fetch");
    assert_eq!(
        tool_calls[0]["status"], "error",
        "a permission denial must be visible on this call's recorded outcome, \
             got: {document}"
    );
    // This is the CLI's own stdout, not the outgoing request body: what a caller of `trogonai-agent ask --json` actually reads. `tool_call_json` (`ask/bridge.rs`) only ever writes a `web_fetch` key when `ToolExecutionResult::web_fetch_completion` is `Some`, which only `FetchTransport` actually running can set (`trogonai_harness_tools::web_fetch::WebFetchTool::call`); `NeverResolves` and `NeverConnects` above panic if that ever happens, and nothing else in this test's scripted turn can produce a `web_fetch` failure of any other shape. So this key's absence here is the CLI's own, independently-checkable confirmation that the shipped tool never ran -- not merely something inferred from what the model was told.
    assert!(
        tool_calls[0].get("web_fetch").is_none(),
        "a denied call carries no dispatch observations, so it has no completion to \
             report; got: {document}"
    );

    // `execution_result_from_dispatch` (`trogonai_harness_agent::tool_runtime`) maps
    // `ToolStatus::Denied` onto the same `Failure` an ordinary error
    // produces, so the CLI-JSON checks above -- on their own, in a test
    // whose only other possible failure sources panic on contact --
    // establish that dispatch never reached the tool, but not that a
    // permission rule specifically is what stopped it. This check adds
    // that: it reads the actual follow-up request the model was sent and
    // confirms the one signal that only `PermissionDenied::to_json()`
    // writes. It is a real production artifact (the model genuinely
    // receives this text), just not one `trogonai-agent ask --json`'s own output
    // ever surfaces to a caller, so it supplements the checks above
    // rather than standing in for them.
    let second_request: serde_json::Value = serde_json::from_slice(
        transport.sent()[1]
            .body
            .as_deref()
            .expect("a follow-up request carries a body"),
    )
    .expect("the follow-up request body is JSON");
    let output = denied_tool_result_output(&second_request, "c1");
    assert_eq!(
        output["type"], "execution-denied",
        "a denial gets its own output type, distinct from an ordinary tool failure's \
             \"error-text\"; got: {output}"
    );
    assert!(
        trogonai_harness_contracts::failure::is_permission_denied(
            output["reason"]
                .as_str()
                .unwrap_or_else(|| panic!("a denial's reason is a string: {output}"))
        ),
        "the text sent to the model must itself be `PermissionDenied::to_json()`, not \
             merely something shaped like one; got: {output}"
    );
}

/// The denial test above proves the gate is not skipped, but its rule
/// comes from `state.permission_rules` fabricated directly inside the
/// test's own `load_startup_state` closure. Every fixture-supplied
/// `RunDeps` sets `settings_store: None` (`test_fixtures.rs`), so no
/// hand-built dispatch test anywhere has ever run a rule that came out
/// of a real settings file. This test closes that: it seeds a real
/// settings file and reads it with the same
/// [`trogonai_harness_config::SettingsLoader`] production's `load_startup_state` uses
/// (`trogonai_harness_agent::startup_state`,
/// `crate::ask::run::load_startup_state_default`).
///
/// The seed is a profile document, not a bare workspace `.trogonai-agent.json`. `SettingsReader::read` only calls `read_profile_only` -- which is where `permission` is parsed -- `if self.layer != SettingsLayer::Project` (`trogonai_harness_config::settings_parse`); a workspace-only file is read at `SettingsLayer::Project` and so never contributes a `permission_rules` rule at all.
#[test]
fn a_web_search_call_a_settings_sourced_permission_rule_denies_never_reaches_the_shipped_tool() {
    struct NeverSearches {
        policy: trogonai_harness_tooling::web_search_policy::WebSearchPolicy,
    }

    #[async_trait::async_trait]
    impl trogonai_harness_tooling::web_search_provider::SearchProvider for NeverSearches {
        fn policy(&self) -> &trogonai_harness_tooling::web_search_policy::WebSearchPolicy {
            &self.policy
        }

        async fn execute(
            &self,
            _request: trogonai_harness_tooling::web_search_contract::ProviderRequest,
            _progress: &mut (dyn for<'p> FnMut(trogonai_harness_tooling::web_search_contract::Progress<'p>) + Send),
        ) -> Result<
            trogonai_harness_tooling::web_search_contract::ProviderResponse,
            trogonai_harness_tooling::web_search_provider::SearchProviderError,
        > {
            panic!("a denied web_search call must never reach the search provider");
        }
    }

    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"web_search\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"query\\\":\\\"anything\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"web_search\",\"input\":{\"query\":\"anything\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a denial was reported back\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    struct NeverResolves;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::AddressResolver for NeverResolves {
        async fn resolve(
            &self,
            _host: &str,
            _port: u16,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<Vec<std::net::IpAddr>, trogonai_harness_tools::http_fetch::TransportFailureError> {
            panic!("this test's script never calls web_fetch");
        }
    }

    struct NeverConnects;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::PinnedConnector for NeverConnects {
        async fn get(
            &self,
            _target: &trogonai_harness_tools::http_fetch::PinnedTarget<'_>,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<
            trogonai_harness_tools::http_fetch::ConnectorResponse,
            trogonai_harness_tools::http_fetch::TransportFailureError,
        > {
            panic!("this test's script never calls web_fetch");
        }
    }

    // Registered through the shipped `register_native_web_tools_fetching`
    // (`entry/native_web.rs`), same reason as the `web_fetch` denial test
    // above: this must deny the tool the real registry advertises, built
    // the identical way, with only the search provider and the unused
    // fetch transport's connectors swapped for fakes.
    let mut registry = trogonai_harness_tooling::Registry::new();
    crate::entry::native_web::register_native_web_tools_fetching(
        &mut registry,
        Arc::new(NeverSearches {
            policy: trogonai_harness_tooling::web_search_policy::WebSearchPolicy::default(),
        }),
        Arc::new(trogonai_harness_host::Tracer::disabled()),
        trogonai_harness_tools::web_fetch::FetchTransport::new(Arc::new(NeverResolves), Arc::new(NeverConnects)),
    );
    deps.tool_registry = registry;
    // Same reason as the `web_fetch` test above: the real dispatcher
    // builds its `ToolMachine` off a real open session.
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    // A workspace `.trogonai-agent.json` denying `web_search` outright, read
    // through the real `SettingsLoader`
    // (`trogonai_harness_config::loader::SettingsLoader`) rather than fabricated as a
    // `PermissionRuleSet` literal. `web_search` declares
    // `permission_target: ToolName` (`web_search.rs`'s
    // `WebSearchTool::new`), so its rule is written the same way
    // `{"permission": {"edit": "allow"}}` is in `settings_parse.rs`:
    // one action naming the permission covers every target of it,
    // because `ToolName` has only the one target there is.
    //
    // Loaded here, before `run_with_deps` starts its own
    // `futures_executor::block_on` turn loop, rather than inside the
    // `load_startup_state` closure itself: that closure runs from
    // inside that loop, and `LocalPool` does not support nesting one
    // `block_on` inside another -- it panics with `EnterError` rather
    // than deadlocking quietly.
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let store_host = trogonai_harness_config::StoreHost::new(
        Arc::new(clock.clone()),
        Arc::new(trogonai_harness_host::memory::FixedTimer::on(clock)),
        Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed()),
    );
    let home = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    home.put_file(
        "settings.json",
        br#"{"permission": {"web_search": "deny"}}"#.to_vec(),
        trogonai_harness_host::Mode::PRIVATE_FILE,
    );
    let profile = futures_executor::block_on(trogonai_harness_config::Store::open(
        home,
        "/home/ada/.trogonai-agent",
        trogonai_harness_config::OpenMode::ReadOnly,
        store_host,
    ))
    .expect("a profile trogonai can read");
    let paths = ConfigPaths::in_home("/home/ada", "/w").expect("an absolute workspace root");
    let files: Arc<dyn trogonai_harness_host::FileSystem> =
        Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new());
    let settings = futures_executor::block_on(
        trogonai_harness_config::SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .merged(&trogonai_harness_host::MapEnvironment::new()),
    )
    .expect("a well-formed profile settings file loads");
    let permission_rules = settings.permission_rules.unwrap_or_default();
    assert!(
        !permission_rules.rules().is_empty(),
        "the profile file must actually have contributed a rule, or this test \
             would pass for the same reason a `settings_store: None` fixture always did"
    );
    let load_startup_state: LoadStartupStateFn = Rc::new(move |model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_startup(model, steps);
        state.permission_mode = PermissionMode::Ask;
        state.permission_rules = permission_rules.clone();
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "search it".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    assert!(
        document["output"]
            .as_str()
            .unwrap_or_default()
            .contains("a denial was reported back"),
        "the model's follow-up after the denial should reach the final JSON, got: {document}"
    );
    assert_eq!(
        transport.sent().len(),
        2,
        "exactly the scripted round trip should run: the tool call, then the denial fed back"
    );

    // The same denial-exclusive signal the `web_fetch` test above asserts, now produced by a rule that came out of a real settings file rather than a literal built inside the test.
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["name"], "web_search");
    assert_eq!(
        tool_calls[0]["status"], "error",
        "a permission denial must be visible on this call's recorded outcome, \
             got: {document}"
    );
    // This is the CLI's own stdout, not the outgoing request body: what
    // a caller of `trogonai-agent ask --json` actually reads. `tool_call_json`
    // (`ask/bridge.rs`) only ever writes a `web_search` key when
    // `ToolExecutionResult::web_search_completion` is `Some`, which only
    // `SearchProvider::execute` actually running can set
    // (`trogonai_harness_tools::web_search::WebSearchTool::call`); `NeverSearches`
    // above panics if that ever happens, and nothing else in this
    // test's scripted turn can produce a `web_search` failure of any
    // other shape. So this key's absence here is the CLI's own,
    // independently-checkable confirmation that the shipped tool never
    // ran -- not merely something inferred from what the model was told.
    assert!(
        tool_calls[0].get("web_search").is_none(),
        "a denied call carries no dispatch observations, so it has no completion to \
             report; got: {document}"
    );

    // `execution_result_from_dispatch` (`trogonai_harness_agent::tool_runtime`) maps
    // `ToolStatus::Denied` onto the same `Failure` an ordinary error
    // produces, so the CLI-JSON checks above -- on their own, in a test
    // whose only other possible failure sources panic on contact --
    // establish that dispatch never reached the tool, but not that a
    // permission rule specifically is what stopped it. This check adds
    // that: it reads the actual follow-up request the model was sent and
    // confirms the one signal that only `PermissionDenied::to_json()`
    // writes. It is a real production artifact (the model genuinely
    // receives this text), just not one `trogonai-agent ask --json`'s own output
    // ever surfaces to a caller, so it supplements the checks above
    // rather than standing in for them.
    let second_request: serde_json::Value = serde_json::from_slice(
        transport.sent()[1]
            .body
            .as_deref()
            .expect("a follow-up request carries a body"),
    )
    .expect("the follow-up request body is JSON");
    let output = denied_tool_result_output(&second_request, "c1");
    assert_eq!(
        output["type"], "execution-denied",
        "a denial gets its own output type, distinct from an ordinary tool failure's \
             \"error-text\"; got: {output}"
    );
    assert!(
        trogonai_harness_contracts::failure::is_permission_denied(
            output["reason"]
                .as_str()
                .unwrap_or_else(|| panic!("a denial's reason is a string: {output}"))
        ),
        "the text sent to the model must itself be `PermissionDenied::to_json()`, not \
             merely something shaped like one; got: {output}"
    );
}

/// Cancellation must stop the turn after the in-flight connector returns.
#[test]
fn a_web_fetch_call_cancelled_mid_flight_never_reaches_the_shipped_tools_completion() {
    struct Anywhere;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::AddressResolver for Anywhere {
        async fn resolve(
            &self,
            _host: &str,
            _port: u16,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<Vec<std::net::IpAddr>, trogonai_harness_tools::http_fetch::TransportFailureError> {
            Ok(vec![std::net::IpAddr::V4(std::net::Ipv4Addr::new(93, 184, 216, 34))])
        }
    }

    /// A connector that announces it has started, then blocks until the test releases it -- so the test can guarantee cancellation lands strictly inside the call's window, not before or after it.
    struct GatedConnector {
        started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
        proceed: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::PinnedConnector for GatedConnector {
        async fn get(
            &self,
            _target: &trogonai_harness_tools::http_fetch::PinnedTarget<'_>,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<
            trogonai_harness_tools::http_fetch::ConnectorResponse,
            trogonai_harness_tools::http_fetch::TransportFailureError,
        > {
            self.started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .send(())
                .expect("the test is waiting for this call to start");
            self.proceed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv()
                .expect("the test releases this call once it has cancelled");
            Ok(trogonai_harness_tools::http_fetch::ConnectorResponse {
                status: trogonai_harness_types::HttpStatus::new(200),
                body: b"<html><body><h1>fetched</h1></body></html>".to_vec(),
                location: None,
                content_encoding: None,
                content_encoding_count: 0,
                content_type: Some(b"text/html".to_vec()),
            })
        }
    }

    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"web_fetch\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"url\\\":\\\"https://example.test/page\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"web_fetch\",\"input\":{\"url\":\"https://example.test/page\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );

    // Only one reply is ever scripted: a cancelled call stops the step
    // (`SerialCall::Stopped`), so the turn never asks the model again.
    // `SharedScriptedTransport` panics on a request past the end of its
    // script, so a regression that fed the cancellation back and kept
    // going would fail loudly here rather than silently pass.
    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new().answering(
            trogonai_harness_host::memory::ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(model_turn.as_bytes()),
        ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (proceed_tx, proceed_rx) = std::sync::mpsc::channel();

    // Registered through the shipped `register_native_web_tools_fetching`
    // (`entry/native_web.rs`), not a locally constructed `WebFetchTool`:
    // the tool cancellation is asserted against here is the one
    // production actually advertises, with only the resolver/connector
    // swapped for the gated fakes. `web_search` is never called by this
    // test's scripted turn.
    let mut registry = trogonai_harness_tooling::Registry::new();
    crate::entry::native_web::register_native_web_tools_fetching(
        &mut registry,
        Arc::new(crate::entry::UnavailableSearchProvider::default()),
        Arc::new(trogonai_harness_host::Tracer::disabled()),
        trogonai_harness_tools::web_fetch::FetchTransport::new(
            Arc::new(Anywhere),
            Arc::new(GatedConnector {
                started: std::sync::Mutex::new(started_tx),
                proceed: std::sync::Mutex::new(proceed_rx),
            }),
        ),
    );
    deps.tool_registry = registry;
    // Same real in-memory writable session the settings-sourced denial
    // test above opens, for the same reason: the shipped dispatcher
    // reaches through `AskContext::tool_machine`, which needs
    // `tool_session_id()` to resolve from a real open session before
    // admission starts at all.
    let sessions = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let sessions_for_initializer = Arc::clone(&sessions);
    deps.initialize_session_stores = Rc::new(move |ctx| {
        let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> = sessions_for_initializer.clone();
        Box::pin(async move {
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    let cancel_for_thread = deps.cancel.clone();
    let cancel_for_assert = deps.cancel.clone();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = crate::ask::test_fixtures::ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let canceller = std::thread::spawn(move || {
        // An explicit, fail-fast anti-vacuity guard: if `web_fetch`
        // never reaches the connector -- for instance because a
        // regression made the shipped dispatcher stop admitting the
        // call before it runs -- this must fail loudly rather than let
        // the run finish (and this test pass) without cancellation ever
        // having anything in flight to interrupt.
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap_or_else(|error| {
                panic!(
                    "the web_fetch call must actually reach the connector for this test \
                         to prove anything about cancellation, but it was never reached: \
                         {error}"
                )
            });
        assert!(
            !cancel_for_thread.is_cancelled(),
            "cancellation must land strictly inside the call's window, not before it"
        );
        cancel_for_thread.cancel();
        proceed_tx
            .send(())
            .expect("release the connector now that it has been cancelled");
    });

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "fetch it".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    canceller.join().expect("the canceller thread does not panic");
    assert!(
        cancel_for_assert.is_cancelled(),
        "the call must have actually been cancelled mid-flight for this test to say anything"
    );

    assert_eq!(
        transport.sent().len(),
        1,
        "a cancelled call stops the step rather than feeding a result back to the model, \
             so only the first scripted round trip should ever be sent"
    );

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    assert_eq!(code, 0, "stdout: {raw_stdout}");
    assert!(document.get("error").is_none(), "got: {document}");
    let sessions_view: Arc<dyn trogonai_harness_host::PrivateDirHandle> = sessions;
    let state = read_back_state(&sessions_view);
    assert!(state.recovery_checkpoint.is_none());
    let trogonai_harness_types::HistoryTurn::Interrupted(interrupted) = state
        .history
        .turns()
        .last()
        .expect("the cancelled turn was durably committed")
    else {
        panic!("the actual mid-flight cancellation must retain an interrupted turn");
    };
    assert_eq!(
        interrupted.terminal_reason,
        trogonai_harness_types::InterruptedTerminalReason::Cancelled
    );
    let call = interrupted.tool_call.as_ref().expect("the exact cancelled tool call");
    assert_eq!(call.id.as_str(), "c1");
    assert_eq!(call.name.as_str(), "web_fetch");

    assert_eq!(
        document["tool_calls"],
        serde_json::json!([{
            "name": "web_fetch",
            "status": "error",
        }]),
        "a call cancelled mid-flight through the shipped entry must be recorded with \
             status error and no `error` object: `capture_tool_execution_result` \
             (tool_records.rs) scopes `error_category` to shell calls only -- \
             a non-shell tool like web_fetch never gets an `error` object here regardless \
             of category -- got: {document}"
    );
}

/// Turn cancellation must stop a successful provider answer from starting another request.
#[test]
fn a_web_search_call_cancelled_mid_flight_never_reaches_the_shipped_tools_completion() {
    struct GatedProvider {
        policy: trogonai_harness_tooling::web_search_policy::WebSearchPolicy,
        started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
        proceed: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    #[async_trait::async_trait]
    impl trogonai_harness_tooling::web_search_provider::SearchProvider for GatedProvider {
        fn policy(&self) -> &trogonai_harness_tooling::web_search_policy::WebSearchPolicy {
            &self.policy
        }

        async fn execute(
            &self,
            _request: trogonai_harness_tooling::web_search_contract::ProviderRequest,
            _progress: &mut (dyn for<'p> FnMut(trogonai_harness_tooling::web_search_contract::Progress<'p>) + Send),
        ) -> Result<
            trogonai_harness_tooling::web_search_contract::ProviderResponse,
            trogonai_harness_tooling::web_search_provider::SearchProviderError,
        > {
            self.started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .send(())
                .expect("the test is waiting for this call to start");
            self.proceed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv()
                .expect("the test releases this call once it has cancelled");
            // Deliberately does not branch on `request.cancel`: this
            // answers the way a provider that ignores cancellation
            // would, so the only thing that can stop this turn is
            // shipped orchestration code noticing the cancel flag on
            // its own, not this fake doing the noticing for it.
            Ok(trogonai_harness_tooling::web_search_contract::ProviderResponse {
                content: Vec::new(),
                stop_reason: None,
                usage: None,
            })
        }
    }

    fn policy() -> trogonai_harness_tooling::web_search_policy::WebSearchPolicy {
        trogonai_harness_tooling::web_search_policy::WebSearchPolicy {
            preferred_backends: vec![trogonai_harness_tooling::web_search_contract::SearchBackendId::new(
                "test.backend",
            )],
            backend_policies: vec![trogonai_harness_tooling::web_search_policy::BackendPolicy {
                id: trogonai_harness_tooling::web_search_contract::SearchBackendId::new("test.backend"),
                features: trogonai_harness_tooling::web_search_contract::BackendCapabilities {
                    max_uses: trogonai_harness_tooling::web_search_contract::BackendFeatureMode::BestEffort,
                    allowed_domains: trogonai_harness_tooling::web_search_contract::BackendFeatureMode::PassThrough,
                    blocked_domains: trogonai_harness_tooling::web_search_contract::BackendFeatureMode::PassThrough,
                    ordered_sources: true,
                    usage: true,
                    terminal_incomplete: true,
                    timeout: true,
                    cancellation: true,
                    result_bounds: trogonai_harness_tooling::web_search_contract::BackendFeatureMode::PostFilter,
                },
            }],
            ..trogonai_harness_tooling::web_search_policy::WebSearchPolicy::default()
        }
    }

    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"web_search\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"query\\\":\\\"anything\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"web_search\",\"input\":{\"query\":\"anything\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );

    // Only one reply is ever scripted, same reasoning as the `web_fetch`
    // version: a cancelled call stops the step, so the turn never asks
    // the model again, and `SharedScriptedTransport` panics on a request
    // past the end of its script.
    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new().answering(
            trogonai_harness_host::memory::ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(model_turn.as_bytes()),
        ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (proceed_tx, proceed_rx) = std::sync::mpsc::channel();

    struct NeverResolves;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::AddressResolver for NeverResolves {
        async fn resolve(
            &self,
            _host: &str,
            _port: u16,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<Vec<std::net::IpAddr>, trogonai_harness_tools::http_fetch::TransportFailureError> {
            panic!("this test's script never calls web_fetch");
        }
    }

    struct NeverConnects;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::PinnedConnector for NeverConnects {
        async fn get(
            &self,
            _target: &trogonai_harness_tools::http_fetch::PinnedTarget<'_>,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<
            trogonai_harness_tools::http_fetch::ConnectorResponse,
            trogonai_harness_tools::http_fetch::TransportFailureError,
        > {
            panic!("this test's script never calls web_fetch");
        }
    }

    // Registered through the shipped `register_native_web_tools_fetching`
    // (`entry/native_web.rs`), same reason as the `web_fetch` twin: the
    // tool cancellation is asserted against here is the one production
    // actually advertises. `web_fetch` is never called by this test's
    // scripted turn.
    let mut registry = trogonai_harness_tooling::Registry::new();
    crate::entry::native_web::register_native_web_tools_fetching(
        &mut registry,
        Arc::new(GatedProvider {
            policy: policy(),
            started: std::sync::Mutex::new(started_tx),
            proceed: std::sync::Mutex::new(proceed_rx),
        }),
        Arc::new(trogonai_harness_host::Tracer::disabled()),
        trogonai_harness_tools::web_fetch::FetchTransport::new(Arc::new(NeverResolves), Arc::new(NeverConnects)),
    );
    deps.tool_registry = registry;
    // Same real in-memory writable session the settings-sourced denial
    // test above opens, for the same reason: the shipped dispatcher
    // reaches through `AskContext::tool_machine`, which needs
    // `tool_session_id()` to resolve from a real open session before
    // admission starts at all.
    let sessions = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let sessions_for_initializer = Arc::clone(&sessions);
    deps.initialize_session_stores = Rc::new(move |ctx| {
        let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> = sessions_for_initializer.clone();
        Box::pin(async move {
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    let cancel_for_thread = deps.cancel.clone();
    let cancel_for_assert = deps.cancel.clone();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = crate::ask::test_fixtures::ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let canceller = std::thread::spawn(move || {
        // Same anti-vacuity guard as the `web_fetch` version: if
        // `web_search` never reaches the provider, this must fail loudly
        // rather than let the run finish without cancellation ever
        // having anything in flight to interrupt.
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap_or_else(|error| {
                panic!(
                    "the web_search call must actually reach the provider for this test \
                         to prove anything about cancellation, but it was never reached: \
                         {error}"
                )
            });
        assert!(
            !cancel_for_thread.is_cancelled(),
            "cancellation must land strictly inside the call's window, not before it"
        );
        cancel_for_thread.cancel();
        proceed_tx
            .send(())
            .expect("release the provider now that it has been cancelled");
    });

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "search it".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    canceller.join().expect("the canceller thread does not panic");
    assert!(
        cancel_for_assert.is_cancelled(),
        "the call must have actually been cancelled mid-flight for this test to say anything"
    );

    // This is now the load-bearing assertion, not a corroborating one:
    // `GatedProvider` always answers `Ok`, so a run that never actually
    // stops the step on cancellation has nothing else stopping it from
    // feeding that successful result to the model and requesting the
    // second scripted reply -- which `SharedScriptedTransport` has none
    // of and panics on. Only a run that genuinely cancels the step
    // before that happens can leave exactly one request sent.
    assert_eq!(
        transport.sent().len(),
        1,
        "a cancelled call stops the step rather than feeding a real, successful result \
             back to the model, so only the first scripted round trip should ever be sent"
    );

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    assert_eq!(code, 0, "stdout: {raw_stdout}");
    assert!(document.get("error").is_none(), "got: {document}");
    let sessions_view: Arc<dyn trogonai_harness_host::PrivateDirHandle> = sessions;
    let state = read_back_state(&sessions_view);
    assert!(state.recovery_checkpoint.is_none());
    let trogonai_harness_types::HistoryTurn::Interrupted(interrupted) = state
        .history
        .turns()
        .last()
        .expect("the cancelled turn was durably committed")
    else {
        panic!("the actual mid-flight cancellation must retain an interrupted turn");
    };
    assert_eq!(
        interrupted.terminal_reason,
        trogonai_harness_types::InterruptedTerminalReason::Cancelled
    );
    let call = interrupted.tool_call.as_ref().expect("the exact cancelled tool call");
    assert_eq!(call.id.as_str(), "c1");
    assert_eq!(call.name.as_str(), "web_search");

    // A successful provider answer must still be stopped by the shared turn cancellation.
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1, "got: {document}");
    assert_eq!(tool_calls[0]["name"], "web_search", "got: {document}");
    assert_eq!(
        tool_calls[0]["status"], "success",
        "the provider answered successfully; durable cancellation and one request prove the turn stopped -- got: {document}"
    );
    assert!(
        tool_calls[0]["web_search"].is_object(),
        "a successfully recorded web_search call carries a `web_search` completion \
             object -- got: {document}"
    );
}

/// Drives a `read_file` call through the real
/// `AskContext::tool_machine` gate (`ask/tool_machine.rs`), the one a
/// real headless turn actually dispatches through, rather than a
/// synthetic `RuleGate`. `read_file` declares `permission_target:
/// PathExisting`, so its target only
/// resolves through `Plan::Path`; before `tool_machine`'s gate carried
/// its own `.with_resolver(WorkspaceTargets::new(...))`, it defaulted to
/// `ArgumentTargets`, which returns `Err(NeedsPathResolution)` for every
/// `Plan::Path` target (`trogonai_harness_permissions/src/target.rs`) and so hit
/// `gate.rs`'s unconditional `Deny` before any rule, grant or fallback
/// was ever consulted -- silently refusing `read_file` on every headless
/// run regardless of configured rules. No `SessionGrant` and no
/// `PermissionRule` are seeded here: with the resolver now wired, the
/// call reaches the `read_file` component and is admitted purely by its own
/// `requires_approval() == false` answer, the same fallback path
/// [`a_skill_call_is_dispatched_loaded_and_reported_in_the_final_json`]
/// below proves for a `ToolName`-targeted tool. This test fails before
/// the resolver fix (`NeedsPathResolution` denies the call) and passes
/// after it, so it stands in for the resolver-wiring bug directly,
/// rather than only for `read_file` in particular.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_read_file_call_with_no_rule_or_grant_is_admitted_through_the_real_ask_gate() {
    assert_read_file_gate(&[], "note.txt", true);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn only_tools_scoped_file_permission_allows_workspace_reads_and_denies_external_reads() {
    let flags = [
        "--tools=only:read_file",
        "--permission-mode=ask",
        "--deny=*",
        "--allow=read_file",
        "--deny=*:/**",
    ];
    assert_read_file_gate(&flags, "note.txt", true);
    assert_read_file_gate(&flags, "/tmp/private-home/note.txt", false);
    assert_read_file_gate(&flags, "../private-home/note.txt", false);
}

fn assert_read_file_gate(flags: &[&str], path: &'static str, allowed: bool) {
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(move |ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let tool_name = trogonai_harness_types::ToolName::new("read_file").expect("a tool name");
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    tool_name,
                    serde_json::json!({"path": path}).to_string(),
                );
                let mut request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                // A real turn admits each call it runs; the read component,
                // which the host runs, refuses one nothing admitted.
                request.lifecycle_id = Some(trogonai_harness_types::ToolLifecycleId::new(
                    trogonai_harness_types::TurnId::new(1),
                    request.call.id.clone(),
                ));
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a wired read_file tool runs, not returns a run error");
                if !allowed {
                    assert!(outcome.was_denied(), "{}", outcome.model_output);
                    assert!(!outcome.model_output.contains("restricted-fixture-data"));
                    return Ok(());
                }
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success,
                    "a file present in the workspace should be read successfully, not \
                         refused at the gate\nstatus_detail: {:?}\nmodel_output: {}",
                    outcome.status_detail,
                    outcome.model_output,
                );
                assert!(
                    outcome.model_output.contains("hello from the workspace"),
                    "the file's own contents should reach the model: {}",
                    outcome.model_output,
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    // Three things need to agree on the same file here: the gate's
    // resolver walks `AskContext::files` (sourced from `RunDeps::files`,
    // `run.rs:930`) to decide whether the target exists at all;
    // the `read_file` component reads the bytes back through the same
    // memory filesystem's directory tree, as `context.host` does, which
    // `Host::builder` leaves `None` unless `.with_directories(...)` is
    // given one; and `test_prompt_run_deps_with_process` defaults
    // `deps.files` to its own empty `MemoryFileSystem`
    // (`test_fixtures.rs:1823`), distinct from whatever `deps.host` gets
    // built with below. `trogonai_harness_host::memory::memory_host_builder` already
    // wires one `MemoryFileSystem` as both a host's files and its
    // directory tree; reusing the same `Arc` for `deps.files` keeps the
    // resolver in agreement with it too, the way a real run's single
    // `RunDeps::files` naturally would.
    deps.home = std::path::PathBuf::from("/tmp/private-home");
    deps.tool_home = Some(deps.home.clone());
    let files = Arc::new(
        trogonai_harness_host::memory::MemoryFileSystem::new()
            .with_bytes("/tmp/private-home/note.txt", b"restricted-fixture-data" as &[u8])
            .with_bytes("/tmp/trogonai-test/note.txt", b"hello from the workspace" as &[u8]),
    );
    deps.files = files.clone();
    deps.tool_registry = file_component_registry(&["read_file"], "/tmp/trogonai-test", &files);
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::new(trogonai_harness_host::memory::FixedClock::new()) as Arc<dyn Clock>,
        files.clone() as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        Arc::new(trogonai_harness_host::memory::OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
    )
    .with_directories(files as Arc<dyn trogonai_harness_host::DirectoryTree>)
    .build();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let mut args = vec!["--json".to_owned()];
    args.extend(flags.iter().map(|flag| (*flag).to_owned()));
    args.push("read the file".to_owned());
    let code = run_with_deps(&args, config_deps.config(&resolver), deps).expect("the turn runs");

    assert_eq!(code, 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["name"], "read_file");
    assert_eq!(tool_calls[0]["status"], if allowed { "success" } else { "error" });
}

/// Drives a `skill` call all the way from the real dispatcher through the
/// real [`trogonai_harness_tools::SkillTool`] to the JSON this process writes to
/// stdout. Shaped like
/// [`a_web_fetch_call_is_dispatched_fetched_and_reported_in_the_final_json`]:
/// the `process` closure builds the tool call by hand and reaches it
/// through [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`], the same
/// seam the real model-loop dispatcher uses once a call has already been
/// decided on. What is real and unstubbed below that point is the skill
/// tool itself, registered against production's own
/// [`trogonai_harness_skills::ROOT_POLICY`] and reading a real `SKILL.md` out of a
/// [`MemoryFileSystem`](trogonai_harness_host::memory::MemoryFileSystem) rather than a
/// stand-in that only asserts it was asked to run. Closes the gap
/// `a_repeated_skill_discovery_warning_reaches_a_person_once` leaves:
/// that test stubs `process_queued_prompt` and never builds a `ToolCall`
/// at all, so a skill the library invokes correctly and the shipped path
/// then dropped would still pass the suite.
///
/// The trailing key-set assertion is its own counterfactual: `name` and
/// `status` alone would still pass if the record also carried an `error`
/// object alongside `status: "success"`, which is exactly the shape the
/// `error_category` divergence produced for a failed non-shell call
/// before `tool_records.rs`'s `is_shell` gate existed. Asserting the
/// full key set, not just the two keys this test expects, is what would
/// catch that regression coming back.
#[test]
fn a_skill_call_is_dispatched_loaded_and_reported_in_the_final_json() {
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let tool_name = trogonai_harness_types::ToolName::new("skill").expect("a tool name");
                // `RuleGate::evaluate`'s fallback (trogonai_harness_permissions/src/gate.rs) is keyed on that answer, not on `skill`'s `ToolRisk::Reversible` (skill.rs:220), so with no rule and no grant it admits the call outright under `PermissionMode::Auto`. No `SessionGrant` is seeded here: this is a direct proof that the fallback fix, not a stand-in for a real approval, is what lets the call through.
                //
                // `skill.rs`'s `ToolSpec` declares `permission_target:
                // ToolName`, but `resolve_all`'s target-plan match
                // (trogonai_harness_permissions/src/target.rs) special-cases `"skill"` ahead
                // of ever reading that field and resolves the target from the
                // call's own `name` argument instead
                // (`args.required("name")?`); irrelevant to admission here
                // since the fallback is reached with `RuleDecision::None`
                // regardless of what the target resolved to, but still why
                // the call below carries a `"name"` argument.
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    tool_name,
                    serde_json::json!({"name": "reviewer"}).to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a wired skill tool runs, not returns a run error");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success,
                    "a skill file present on disk is a successful load: {}",
                    outcome.model_output
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(Arc::new(trogonai_harness_tools::SkillTool::new(
            "/tmp/trogonai-test/.trogonai-agent/skills",
            trogonai_harness_skills::ROOT_POLICY,
        )))
        .expect("an empty registry has no name to collide with");
    let skill_files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_bytes(
        "/tmp/trogonai-test/.trogonai-agent/skills/reviewer/SKILL.md",
        b"---\nname: reviewer\ndescription: Reviews changes.\n---\n\nReview the diff.\n" as &[u8],
    ));
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::new(trogonai_harness_host::memory::FixedClock::new()) as Arc<dyn Clock>,
        Arc::clone(&skill_files) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        Arc::new(trogonai_harness_host::memory::OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
    )
    .with_directories(skill_files)
    .build();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "review this".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["name"], "skill");
    assert_eq!(tool_calls[0]["status"], "success");
    // Shape, not just presence: `tool_call_json` (bridge.rs) only ever adds `error`, `action`, `command_result`, `question`, and `web_search` keys when the record carries the corresponding `Option`, none of which a successful, non-shell `skill` call populates.
    let entry = tool_calls[0].as_object().expect("a tool call is an object");
    let mut keys: Vec<&str> = entry.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec!["name", "status"],
        "unexpected keys in the skill tool_calls entry: {entry:?}"
    );
}

#[test]
/// `a_skill_call_is_dispatched_loaded_and_reported_in_the_final_json`
/// proves one successful `skill` call reaches `tool_calls`, but its own
/// assertion set (`name == "skill"`, `status == "success"`, key set
/// `["name", "status"]`) is a constant no matter which skill ran: any
/// mechanism that always appended that same object, without actually
/// recording what happened, would pass it too. This test rules that out
/// by making two calls to the same tool in one turn whose outcomes
/// production cannot both get right by accident: a `reviewer` call this
/// fixture's `SKILL.md` makes genuinely succeed, and a
/// `phantom-skill-does-not-exist` call nothing in the fixture can
/// satisfy. A recorder that fabricated entries instead of reading real
/// results could not produce one `"success"` and one `"error"` in the
/// right order; only a real per-call record does.
fn two_skill_calls_one_real_and_one_impossible_are_told_apart_in_the_final_json() {
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();

                let real_call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    trogonai_harness_types::ToolName::new("skill").expect("a tool name"),
                    serde_json::json!({"name": "reviewer"}).to_string(),
                );
                let real_request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    real_call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let real_outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, real_request)
                    .await
                    .expect("a scripted registry answers, not a run error");
                assert_eq!(
                    real_outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success,
                    "the skill file this fixture wrote is a real, loadable skill: {}",
                    real_outcome.model_output
                );

                let impossible_call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("z-call").expect("a call id"),
                    trogonai_harness_types::ToolName::new("skill").expect("a tool name"),
                    serde_json::json!({"name": "phantom-skill-does-not-exist"}).to_string(),
                );
                let impossible_request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    impossible_call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let impossible_outcome =
                    trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, impossible_request)
                        .await
                        .expect("a missing skill is a failed call, not a run error");
                assert_eq!(
                    impossible_outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Failure,
                    "no fixture skill is named phantom-skill-does-not-exist: {}",
                    impossible_outcome.model_output
                );
                // Pins the failure to the specific reason this test needs, not
                // just any reason a `Failure` status could have. `missing_skill`
                // (trogonai_harness_skills/src/invocation_error.rs) is the only producer of
                // this exact sentence, so an equal `model_output` rules out a
                // permission refusal, a malformed-argument error, or an I/O
                // failure reading the fixture's `SKILL.md` all resolving to the
                // same generic "error" status for an unrelated reason.
                assert_eq!(
                    impossible_outcome.model_output,
                    "Skill \"phantom-skill-does-not-exist\" not found. Refresh available \
                         skills and retry with an advertised name.",
                    "the failure has to be the skill's absence specifically, not merely \
                         some Failure status"
                );

                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(Arc::new(trogonai_harness_tools::SkillTool::new(
            "/tmp/trogonai-test/.trogonai-agent/skills",
            trogonai_harness_skills::ROOT_POLICY,
        )))
        .expect("an empty registry has no name to collide with");
    let skill_files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_bytes(
        "/tmp/trogonai-test/.trogonai-agent/skills/reviewer/SKILL.md",
        b"---\nname: reviewer\ndescription: Reviews changes.\n---\n\nReview the diff.\n" as &[u8],
    ));
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::new(trogonai_harness_host::memory::FixedClock::new()) as Arc<dyn Clock>,
        Arc::clone(&skill_files) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        Arc::new(trogonai_harness_host::memory::OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
    )
    .with_directories(skill_files)
    .build();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "review this".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(
        tool_calls.len(),
        2,
        "one entry per call actually made, not a placeholder count: {tool_calls:?}"
    );
    assert_eq!(
        tool_calls[0],
        serde_json::json!({"name": "skill", "status": "success"}),
        "the first, real call is the one that has to render as a success: {tool_calls:?}"
    );
    assert_eq!(
        tool_calls[1]["name"], "skill",
        "the second entry is still a skill call: {tool_calls:?}"
    );
    assert_eq!(
        tool_calls[1]["status"], "error",
        "the second call names a skill nothing in the fixture provides, so it has to render \
             as the failure it actually was, not copy the first call's success: {tool_calls:?}"
    );
}

/// `a_skill_call_is_dispatched_loaded_and_reported_in_the_final_json` and
/// `two_skill_calls_one_real_and_one_impossible_are_told_apart_in_the_final_json`
/// above both substitute `process_queued_prompt` wholesale with a closure
/// that builds and dispatches a `ToolExecutionRequest` by hand, so
/// neither proves the real turn loop -- the one every shipped `trogonai-agent ask`
/// invocation actually runs -- would ever decide to make that call in
/// the first place. This test drives
/// [`crate::ask::agent_deps::process_queued_prompt_default`]
/// unsubstituted, the same seam
/// `a_web_search_call_a_settings_sourced_permission_rule_denies_never_reaches_the_shipped_tool`
/// above uses for `web_search`, so a model turn requesting `skill` has to
/// pass through the production dispatch path -- SSE tool-call parsing,
/// permission admission, `ToolExecutor::execute` -- before anything
/// lands in `tool_calls`.
///
/// Counterfactual: if the real loop never dispatched the call (a broken
/// SSE tool-call parse, a permission fallback that silently dropped
/// `skill`, or a registry never wired into this path),
/// `document["tool_calls"]` would be empty and this test would fail on
/// the length assertion, not merely on content.
#[test]
fn a_skill_call_reaches_tool_calls_through_the_real_unsubstituted_turn_loop() {
    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"skill\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"name\\\":\\\"reviewer\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"skill\",\"input\":{\"name\":\"reviewer\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"the skill ran\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(Arc::new(trogonai_harness_tools::SkillTool::new(
            "/tmp/trogonai-test/.trogonai-agent/skills",
            trogonai_harness_skills::ROOT_POLICY,
        )))
        .expect("an empty registry has no name to collide with");
    let skill_files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_bytes(
        "/tmp/trogonai-test/.trogonai-agent/skills/reviewer/SKILL.md",
        b"---\nname: reviewer\ndescription: Reviews changes.\n---\n\nReview the diff.\n" as &[u8],
    ));
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::new(trogonai_harness_host::memory::FixedClock::new()) as Arc<dyn Clock>,
        Arc::clone(&skill_files) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        Arc::new(transport.clone()) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
    )
    .with_directories(Arc::clone(&skill_files) as Arc<dyn trogonai_harness_host::DirectoryTree>)
    .build();
    // The seam the two direct-dispatch skill tests above never touch,
    // because they call `ToolExecutor::execute` by hand instead of
    // going through the real turn loop: `process_queued_prompt_default`
    // resolves which skills exist at startup through
    // `ctx.deps.load_skills` (`run.rs:2467`), not by asking `SkillTool`
    // to list its own directory at call time. Left at
    // `test_prompt_run_deps_scripted`'s default (`test_load_no_skills`,
    // an empty catalog), the model's call to `reviewer` fails with the
    // same "not found" `SkillTool` gives any name it never advertised,
    // even though the file is sitting right there in `skill_files` --
    // this was the actual, reproduced failure before this override was
    // added, not a hypothetical. Wiring the real
    // `trogonai_harness_agent::startup_skills::load_skills` against the same
    // `skill_files` and a `HOME` of `/tmp/trogonai-test` (`Profile::in_home`
    // resolves `managed_skills_dir()` to `/tmp/trogonai-test/.trogonai-agent/skills`,
    // matching the `SkillTool` above) is what production's own
    // `load_skills` closure does (`run.rs:2049-2062`); this reuses that
    // function rather than fabricating a `LoadedSkills` literal.
    let load_skills_files = Arc::clone(&skill_files);
    deps.load_skills = Rc::new(move |workspace_root, authorities| {
        let files = Arc::clone(&load_skills_files);
        let root = workspace_root.to_path_buf();
        let authorities = authorities.clone();
        Box::pin(async move {
            let environment = trogonai_harness_host::MapEnvironment::new().with("HOME", "/tmp/trogonai-test");
            trogonai_harness_agent::startup_skills::load_skills(
                &environment,
                SkillHost::new(files.as_ref(), Some(files.as_ref())),
                &root,
                &trogonai_harness_skills::ROOT_POLICY,
                &authorities,
            )
            .await
        })
    });
    // Same reason as the `web_search` denial test above: the real
    // dispatcher builds its `ToolMachine` off a real open session, and
    // `test_prompt_run_deps_scripted`'s default
    // `initialize_session_stores` is a no-op that never opens one.
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "review this".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    assert_eq!(
        transport.sent().len(),
        2,
        "exactly the scripted round trip should run: the tool call, then the result fed back"
    );
    assert_eq!(
        document["tool_calls"],
        serde_json::json!([{
            "name": "skill",
            "status": "success",
        }]),
        "a skill call the real turn loop parsed off the model's SSE stream, admitted under \
             the default permission fallback, and actually dispatched to `SkillTool` must show \
             up here; got: {document}"
    );
}

#[test]
fn a_call_to_an_unknown_tool_is_listed_as_an_error_through_the_real_turn_loop() {
    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"missing_tool\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"missing_tool\",\"input\":{}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "use a tool".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1, "{document}");
    assert_eq!(tool_calls[0]["name"], "missing_tool", "{document}");
    assert_eq!(tool_calls[0]["status"], "error", "{document}");
}

/// Seams over in-memory everything, with `attach` overridden to a
/// [`trogonai_harness_host::memory::ScriptedChild`] instead of the
/// [`trogonai_harness_host_native::NativeProcessAttach`] [`AskMcpSeams::new`] always
/// builds, so a connect started from this run answers with `frames`
/// rather than spawning a real process. Mirrors `mcp_bridge.rs`'s own
/// `test_mcp_seams`, which cannot be reused here because it is private
/// to that module's tests and never overrides `attach` at all.
fn scripted_mcp_seams(frames: &[&str]) -> Rc<AskMcpSeams> {
    let home: Arc<dyn PrivateDirHandle> = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    let http: Arc<dyn trogonai_harness_host::HttpTransport> = Arc::new(trogonai_harness_host::memory::OfflineTransport);
    let secrets: Arc<dyn SecretStore> = Arc::new(trogonai_harness_host::memory::MemorySecretStore::new());
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let timer: Arc<dyn Timer> = Arc::new(trogonai_harness_host::memory::FixedTimer::on(clock.clone()));
    let clock: Arc<dyn Clock> = Arc::new(clock);
    let entropy: Arc<dyn Entropy> = Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed());
    let mut seams = AskMcpSeams::new(home, http, secrets, clock, timer, entropy, "0.0.0-test");
    let mut child = trogonai_harness_host::memory::ScriptedChild::new();
    for frame in frames {
        child = child.saying(format!("{frame}\n"));
    }
    seams.attach = Arc::new(child) as Arc<dyn trogonai_harness_host::ProcessAttach>;
    Rc::new(seams)
}

/// Row 2028/2086: a named MCP tool called through the headless `trogonai-agent ask`
/// entry point, with its result text reaching the output.
///
/// Everything below [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`] is
/// real and unstubbed: a scripted stdio child answers a genuine
/// discovery pass (a `describe` and a `tools/list`), a genuine
/// pre-call catalog refresh, and a genuine `tools/call`, over
/// [`trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime`]'s own connect and
/// call machinery, the same machinery
/// [`crate::ask::mcp_bridge::call_live_mcp_tool`] drives for the native
/// interactive application. What is new is only the path that reaches
/// it: [`crate::ask::mcp_bridge::HeadlessMcpCaller`], wired onto
/// `machine.dynamic_tools` inside [`AskContext::execute`].
///
/// The third and fourth scripted frames answer two pre-call refreshes,
/// not the `tools/call` itself: [`trogonai_harness_mcp::feature_cache::snapshot_ttl`]
/// gives the modern protocol a zero TTL, so every
/// `refresh_tool_catalog_for_name` call finds the catalog stale on this
/// fixed-clock test and refetches it.
/// [`trogonai_harness_tooling::mcp_tool_run::call_tool_by_name`] calls it once itself
/// before looking the tool up (reserving request id 2), and once more
/// inside `one_round` immediately before the request it builds from that
/// lookup goes out (reserving request id 3), so the `tools/call` itself
/// reserves id 4. Dropping either refresh frame would leave that refetch
/// unanswered and the call would fail with a connection-closed error
/// rather than the assertions below.
///
/// The scripted server is `required: false`. `mcp_call_tool` only ever
/// runs [`trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime::connect_deferred_for_ask`]
/// before dispatching; nothing under `crates/cli` or `crates/core/agent`
/// calls `connect_required_for_ask`. Per
/// [`trogonai_harness_mcp::startup_admission::decide`], a `required: true` server
/// answers `Decision::Deferred` for `Phase::AskDeferred` -- it waits for
/// the eager `Phase::AskStartup` pass that this headless call path never
/// runs, so it would never connect and this test would fail on a server
/// setting that has nothing to do with the caller wiring this test is
/// about.
///
/// Counterfactual: deleting the `machine.dynamic_tools = Some(&mcp_caller);`
/// line [`AskContext::execute`] adds leaves `dynamic_tools` at the `None`
/// that `ToolMachineParts::machine` always starts it at. With no caller,
/// `trogonai_harness_tooling::mcp_registry::resolve` answers
/// [`trogonai_harness_tooling::mcp_registry::Resolution::Unsupported`] regardless of
/// what the model advertised or the scripted server would have said, and
/// the call fails before ever reaching the child process this test
/// scripts -- so `outcome.status` would read `Failure`, not `Success`,
/// and there would be no JSON text to parse at all.
#[test]
fn a_named_mcp_tool_called_headless_has_its_result_text_reach_the_output() {
    const DESCRIBE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;
    const CATALOG: &str =
        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;
    const CATALOG_REFRESH: &str =
        r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;
    const CATALOG_REFRESH2: &str =
        r#"{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;
    const TOOL_CALL_ANSWER: &str =
        r#"{"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"{\"file\":\"reviewer.md\"}"}]}}"#;

    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let mut runtime = McpRuntime::new(McpElicitationCapabilities::default());
                runtime
                    .servers
                    .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                        trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                            name: "docs".to_owned(),
                            transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                            command: Some("server".to_owned()),
                            required: false,
                            enabled: true,
                            ..trogonai_harness_mcp::server_runtime::catalog::McpServerConfig::default()
                        },
                    ));
                *ctx.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);

                let tool_name = trogonai_harness_types::ToolName::new("mcp_docs_read").expect("a tool name");
                let mut grants = trogonai_harness_permissions::grant::SessionGrants::new();
                grants.allow_call(&tool_name, "mcp_docs_read");
                let advertised: Vec<String> = vec!["mcp_docs_read".to_owned()];
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    tool_name,
                    serde_json::json!({}).to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a scripted MCP server answers, not a run error");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success,
                    "a scripted server that answers a tools/call is a successful call: {}",
                    outcome.model_output
                );
                let envelope: serde_json::Value =
                    serde_json::from_str(&outcome.model_output).expect("an MCP tool result is a JSON envelope");
                assert_eq!(
                    envelope["server"], "docs",
                    "the envelope names the server the call was routed to: {}",
                    outcome.model_output
                );
                assert_eq!(
                    envelope["tool"], "mcp_docs_read",
                    "the envelope names the tool that was called: {}",
                    outcome.model_output
                );
                let answer_text = envelope["result"]["content"][0]["text"].as_str().unwrap_or_else(|| {
                    panic!(
                        "the scripted tools/call answer carries a text block: {}",
                        outcome.model_output
                    )
                });
                let answer: serde_json::Value = serde_json::from_str(answer_text)
                    .expect("the scripted server's tools/call text is the JSON this test scripted");
                assert_eq!(
                    answer["file"], "reviewer.md",
                    "the scripted tools/call answer's own text did not reach the output: {}",
                    outcome.model_output
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.mcp_seams = Some(scripted_mcp_seams(&[
        DESCRIBE,
        CATALOG,
        CATALOG_REFRESH,
        CATALOG_REFRESH2,
        TOOL_CALL_ANSWER,
    ]));
    deps.initialize_session_stores = test_session_stores_holding(None);
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "read the docs".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .expect("the turn runs");

    assert_eq!(code, 0);
    let document: serde_json::Value = serde_json::from_str(
        stdout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str(),
    )
    .expect("the run wrote one JSON object");
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["name"], "mcp_docs_read");
    assert_eq!(tool_calls[0]["status"], "success");
}

fn assert_headless_mcp_approval_required(output: &serde_json::Value, name: &str) {
    assert_eq!(output["type"], "execution-denied", "{output}");
    let reason: serde_json::Value =
        serde_json::from_str(output["reason"].as_str().expect("a denial carries its reason"))
            .expect("the permission reason is structured JSON");
    assert_eq!(reason["error"]["type"], "tool_permission_denied", "{reason}");
    assert_eq!(reason["error"]["tool_name"], name, "{reason}");
    assert_eq!(reason["error"]["reason"], "permission_required", "{reason}");
    assert_eq!(reason["error"]["denied"], true, "{reason}");
}

/// A live remembered name must reach permission policy without granting itself approval.
#[test]
fn a_known_unadvertised_mcp_tool_requires_permission_in_a_headless_run() {
    const DESCRIBE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;
    const CATALOG: &str =
        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"mcp_docs_read\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"mcp_docs_read\",\"input\":{}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"noted, approval is required\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    // `AskContext::tool_machine` (`ask/agent_deps.rs`) returns `None`,
    // and `assemble_ask_tool_world!` turns that into a run error, until a
    // turn's session is genuinely open (`AskContext::tool_session_id`).
    // The default scripted `initialize_session_stores` is a no-op, so
    // this wires the real one plus the home directory it needs, the same
    // way [`a_subagent_call_a_permission_rule_denies_never_reaches_the_shipped_tool`]
    // does for the same reason.
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(Arc::clone(&home));
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));

    deps.mcp_seams = Some(scripted_mcp_seams(&[DESCRIBE, CATALOG]));

    // A real `initialize_session_stores` refuses an empty configured
    // model before it ever opens the store, so this starts from
    // `test_present_key_saved_startup` rather than the plainer
    // `test_present_key_startup` the default scripted deps carry.
    let load_startup_state: LoadStartupStateFn =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;

    // A real MCP runtime for this session, wired through the actual
    // startup hook rather than poked onto `ctx.mcp` by a stand-in
    // `process` function: this is what makes the scenario "a runtime
    // exists, this name is not advertised yet" rather than "no runtime
    // exists at all".
    deps.load_mcp_runtime = Arc::new(|elicitation| {
        let mut runtime = McpRuntime::new(elicitation);
        runtime
            .servers
            .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                    name: "docs".to_owned(),
                    transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                    command: Some("server".to_owned()),
                    required: false,
                    enabled: true,
                    ..trogonai_harness_mcp::server_runtime::catalog::McpServerConfig::default()
                },
            ));
        Ok(Some(runtime))
    });

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "read the docs".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let raw_stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}\nstderr: {raw_stderr}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    assert!(
        document["output"]
            .as_str()
            .unwrap_or_default()
            .contains("noted, approval is required"),
        "the model's follow-up should reach the final JSON, got: {document}"
    );
    assert_eq!(
        transport.sent().len(),
        2,
        "exactly the scripted round trip should run: the tool call, then its answer fed back"
    );

    let second_request: serde_json::Value = serde_json::from_slice(
        transport.sent()[1]
            .body
            .as_deref()
            .expect("a follow-up request carries a body"),
    )
    .expect("the follow-up request body is JSON");
    let output = second_request["prompt"]
        .as_array()
        .expect("a request body carries a prompt array")
        .iter()
        .find_map(|message| {
            message["content"]
                .as_array()?
                .iter()
                .find(|part| part["type"] == "tool-result" && part["toolCallId"] == "c1")
        })
        .unwrap_or_else(|| panic!("no tool-result part for \"c1\" in request body: {second_request}"))
        .get("output")
        .unwrap_or_else(|| panic!("a tool-result part carries an output: {second_request}"));

    assert_headless_mcp_approval_required(output, "mcp_docs_read");
}

/// Required servers must connect before a direct call can earn execution authority.
#[test]
fn a_required_mcp_server_connects_at_ask_startup_on_the_headless_path() {
    const DESCRIBE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;
    const CATALOG: &str =
        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"mcp_docs_read\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"mcp_docs_read\",\"input\":{}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"noted, approval is required\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    // `AskContext::tool_machine` (`ask/agent_deps.rs`) returns `None`,
    // and `assemble_ask_tool_world!` turns that into a run error, until a
    // turn's session is genuinely open (`AskContext::tool_session_id`).
    // The default scripted `initialize_session_stores` is a no-op, so
    // this wires the real one plus the home directory it needs, the same
    // way [`a_subagent_call_a_permission_rule_denies_never_reaches_the_shipped_tool`]
    // does for the same reason.
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(Arc::clone(&home));
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));

    deps.mcp_seams = Some(scripted_mcp_seams(&[DESCRIBE, CATALOG]));

    // A real `initialize_session_stores` refuses an empty configured
    // model before it ever opens the store, so this starts from
    // `test_present_key_saved_startup` rather than the plainer
    // `test_present_key_startup` the default scripted deps carry.
    let load_startup_state: LoadStartupStateFn =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;

    // A real MCP runtime for this session, wired through the actual
    // startup hook rather than poked onto `ctx.mcp` by a stand-in
    // `process` function: this is what makes the scenario "a runtime
    // exists, this name is not advertised yet" rather than "no runtime
    // exists at all".
    deps.load_mcp_runtime = Arc::new(|elicitation| {
        let mut runtime = McpRuntime::new(elicitation);
        runtime
            .servers
            .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                    name: "docs".to_owned(),
                    transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                    command: Some("server".to_owned()),
                    required: true,
                    enabled: true,
                    ..trogonai_harness_mcp::server_runtime::catalog::McpServerConfig::default()
                },
            ));
        Ok(Some(runtime))
    });

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "read the docs".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let raw_stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}\nstderr: {raw_stderr}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    assert!(
        document["output"]
            .as_str()
            .unwrap_or_default()
            .contains("noted, approval is required"),
        "the model's follow-up should reach the final JSON, got: {document}"
    );
    assert_eq!(
        transport.sent().len(),
        2,
        "exactly the scripted round trip should run: the tool call, then its answer fed back"
    );

    let second_request: serde_json::Value = serde_json::from_slice(
        transport.sent()[1]
            .body
            .as_deref()
            .expect("a follow-up request carries a body"),
    )
    .expect("the follow-up request body is JSON");
    let output = second_request["prompt"]
        .as_array()
        .expect("a request body carries a prompt array")
        .iter()
        .find_map(|message| {
            message["content"]
                .as_array()?
                .iter()
                .find(|part| part["type"] == "tool-result" && part["toolCallId"] == "c1")
        })
        .unwrap_or_else(|| panic!("no tool-result part for \"c1\" in request body: {second_request}"))
        .get("output")
        .unwrap_or_else(|| panic!("a tool-result part carries an output: {second_request}"));

    assert_headless_mcp_approval_required(output, "mcp_docs_read");
}

/// A model reaching a real MCP tool by way of `capability_search`,
/// through the actual shipped composition rather than a hand-built
/// catalogue: `AskContext::register_mcp_catalog_tools`
/// (`ask/bridge.rs`, called from `initialize_session_stores` next to
/// `register_shell_tool`) is what puts `capability_search` in the
/// registry a headless run answers from at all; before that wiring
/// existed, nothing in this workspace ever constructed the tool for a
/// shipped binary to advertise, matching what
/// [`the_shipped_registry_never_carries_the_mcp_selection_meta_tools`]
/// still shows for the earlier, MCP-runtime-less entry composition.
///
/// Two real round trips against a scripted "docs" server: the model
/// calls `capability_search` first, with no name for the MCP tool in
/// hand at all, and the search's own text names `mcp_docs_read` back to
/// it -- proving the catalogue that answers `capability_search` is the
/// live MCP runtime, not an empty stand-in. `search_tools_prepared`
/// (`trogonai_harness_mcp/src/server_runtime/tool_queries.rs`) also auto-selects a
/// matched tool's schema within budget, which
/// `trogonai_harness_tools::capability_search::search_mcp` turns into
/// `outcome.selecting_tool(..)`, so the single match here is already
/// advertised by the time the model's second call names it: the model
/// calls `mcp_docs_read` next, with no intervening `mcp_select_tool`,
/// and the scripted server's `tools/call` answer reaches the final
/// output, proving the reach was real rather than a coincidence of the
/// two tools sharing a name.
///
/// Frame count, cold: `activate_ask_mcp`'s discovery pass answers the
/// first connect with `describe` (id 0) and `tools/list` (id 1);
/// `search_tools_prepared`'s own `refresh_all_tool_catalogs` call
/// forces one more fetch under a zero-TTL modern-protocol catalog (id
/// 2), since this is the first search this runtime has run. Before the
/// second call ever reaches `HeadlessMcpCaller::call`,
/// `trogonai_harness_agent::tool_runtime::validate_tool_call`'s `deferred_dynamic`
/// check asks `machine.admission` whether the name exists, and
/// `HeadlessMcpAdmission::validate` answers through
/// `validate_tool_arguments_by_name`, whose own
/// `refresh_tool_catalog_for_name` call is owed the same zero-TTL
/// refetch (id 3). `HeadlessMcpCaller::call`'s own discovery pass finds
/// the runtime already connected and adds no frames, but
/// `trogonai_harness_tooling::mcp_tool_run::call_tool_by_name` refreshes twice more
/// on the same zero-TTL basis, once before its own lookup (id 4) and
/// once more inside `one_round` immediately before the `tools/call`
/// request it builds goes out (id 5), so the `tools/call` itself
/// reserves id 6.
///
/// Counterfactual: sabotage-verified by commenting out
/// `self.register_mcp_catalog_tools();` in
/// `AskContext::initialize_session_stores` (`ask/bridge.rs`) and
/// rerunning -- an input cut, not a change to this test. With the
/// registration removed, `capability_search` is absent from
/// `self.deps.tool_registry` entirely, so the model's first scripted
/// call is answered `Unsupported tool: capability_search` before the
/// scripted "docs" child is ever spoken to; an unsupported-tool call
/// never reaches the transcript `tool_calls` records dispatch attempts
/// into, so the very first assertion in this test -- `tool_calls.len()
/// == 2` -- fails on its own (`left: 1, right: 2`), with the one entry
/// that is there naming `mcp_docs_read` and reading `status: "error"`,
/// since the model's second scripted call still goes out and the
/// scripted MCP child answers frames out of the order this test now
/// expects. Either way the test goes red on the tool being unable to
/// answer, not on any assertion about a name.
#[test]
fn a_model_reaches_an_mcp_tool_by_way_of_capability_search() {
    const DESCRIBE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;
    const CATALOG: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const SEARCH_REFRESH: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const VALIDATE_REFRESH: &str = r#"{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const CALL_REFRESH: &str = r#"{"jsonrpc":"2.0","id":4,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const CALL_REFRESH2: &str = r#"{"jsonrpc":"2.0","id":5,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const TOOL_CALL_ANSWER: &str =
        r#"{"jsonrpc":"2.0","id":6,"result":{"content":[{"type":"text","text":"{\"file\":\"reviewer.md\"}"}]}}"#;

    let search_call = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"capability_search\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"query\\\":\\\"mcp_docs_read\\\",\\\"server\\\":\\\"docs\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"capability_search\",\"input\":{\"query\":\"mcp_docs_read\",\"server\":\"docs\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let dynamic_call = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c2\",\"toolName\":\"mcp_docs_read\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c2\",\"delta\":\"{}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c2\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c2\",\"toolName\":\"mcp_docs_read\",\"input\":{}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"reviewer.md, found by searching then calling\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(search_call.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(dynamic_call.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    // Real session-store initialization, not the scripted no-op: this
    // is what makes `AskContext::register_mcp_catalog_tools` run at
    // all, the same reason
    // [`a_known_unadvertised_mcp_tool_requires_permission_in_a_headless_run`]
    // wires it this way.
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(Arc::clone(&home));
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));

    deps.mcp_seams = Some(scripted_mcp_seams(&[
        DESCRIBE,
        CATALOG,
        SEARCH_REFRESH,
        VALIDATE_REFRESH,
        CALL_REFRESH,
        CALL_REFRESH2,
        TOOL_CALL_ANSWER,
    ]));

    let load_startup_state: LoadStartupStateFn =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;

    // A real MCP runtime for this session, the same "docs" server every
    // other test in this block scripts, wired through the actual
    // startup hook.
    deps.load_mcp_runtime = Arc::new(|elicitation| {
        let mut runtime = McpRuntime::new(elicitation);
        runtime
            .servers
            .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                    name: "docs".to_owned(),
                    transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                    command: Some("server".to_owned()),
                    required: false,
                    enabled: true,
                    ..trogonai_harness_mcp::server_runtime::catalog::McpServerConfig::default()
                },
            ));
        Ok(Some(runtime))
    });

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    let (persist_yolo_acknowledgment, _yolo_calls, _yolo_warned_first) = counting_yolo_persistence(&stderr);
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    deps.persist_yolo_acknowledgment = persist_yolo_acknowledgment;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--json".to_owned(),
            "--yolo".to_owned(),
            "what does the docs server offer".to_owned(),
        ],
        crate::ask::run::Config {
            // This test reaches its tool by search; the scripted server answers one catalog read
            // per step, so nothing may be offered up front.
            context_limit_overrides: vec![trogonai_harness_config::context_limits::LimitOverride {
                name: trogonai_harness_config::context_limits::Name::McpUpfrontSchemaBytes,
                limit: trogonai_harness_config::context_limits::Limit::Bytes(0),
            }],
            ..config_deps.config(&resolver)
        },
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let raw_stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}\nstderr: {raw_stderr}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(
        tool_calls.len(),
        2,
        "both the search and the dynamic call should be recorded: {document}"
    );
    assert_eq!(tool_calls[0]["name"], "capability_search");
    assert_eq!(
        tool_calls[0]["status"], "success",
        "capability_search must run to completion, not be turned away: {document}"
    );
    assert_eq!(tool_calls[1]["name"], "mcp_docs_read");
    assert_eq!(
        tool_calls[1]["status"], "success",
        "the discovered tool must actually dispatch once called: {document}"
    );

    // Reading the request body the second call's tool-result carries,
    // not the model's own scripted reply text: this proves the search
    // call's own output named the MCP tool, not that the harness merely
    // scripted a follow-up mentioning it.
    let second_request: serde_json::Value = serde_json::from_slice(
        transport.sent()[1]
            .body
            .as_deref()
            .expect("the second request carries a body"),
    )
    .expect("the second request body is JSON");
    let search_result = second_request["prompt"]
        .as_array()
        .expect("a request body carries a prompt array")
        .iter()
        .find_map(|message| {
            message["content"]
                .as_array()?
                .iter()
                .find(|part| part["type"] == "tool-result" && part["toolCallId"] == "c1")
        })
        .unwrap_or_else(|| panic!("no tool-result part for \"c1\" in request body: {second_request}"))
        .get("output")
        .and_then(|output| output.get("value"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("capability_search's tool-result carries text: {second_request}"))
        .to_owned();
    assert!(
        search_result.contains("mcp_docs_read"),
        "capability_search's own output should name the MCP tool it found, before the \
             model ever calls it: {search_result}"
    );

    // Reading the third request's fed-back tool-result the same way,
    // for the `mcp_docs_read` call: the scripted server's own
    // `tools/call` answer must be what reaches the model, proving
    // dispatch actually ran rather than merely being permitted to.
    let third_request: serde_json::Value = serde_json::from_slice(
        transport.sent()[2]
            .body
            .as_deref()
            .expect("the third request carries a body"),
    )
    .expect("the third request body is JSON");
    let call_result = third_request["prompt"]
        .as_array()
        .expect("a request body carries a prompt array")
        .iter()
        .find_map(|message| {
            message["content"]
                .as_array()?
                .iter()
                .find(|part| part["type"] == "tool-result" && part["toolCallId"] == "c2")
        })
        .unwrap_or_else(|| panic!("no tool-result part for \"c2\" in request body: {third_request}"))
        .get("output")
        .and_then(|output| output.get("value"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("mcp_docs_read's tool-result carries text: {third_request}"))
        .to_owned();
    assert!(
        call_result.contains("reviewer.md"),
        "the scripted server's own tools/call answer should reach the model: {call_result}"
    );
}

#[test]
fn no_skills_still_lets_capability_search_find_an_mcp_tool() {
    const DESCRIBE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;
    const CATALOG: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const SEARCH_REFRESH: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;

    let search_call = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"capability_search\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"query\\\":\\\"read a docs page\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"capability_search\",\"input\":{\"query\":\"read a docs page\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"found the docs reader\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(search_call.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(Arc::clone(&home));
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));
    deps.mcp_seams = Some(scripted_mcp_seams(&[DESCRIBE, CATALOG, SEARCH_REFRESH]));

    let skill_files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_file(
        "/tmp/trogonai-test/.agents/skills/docs-reader/SKILL.md",
        "---\nname: docs-reader\ndescription: Read a docs page from disk.\n---\n\nRead the page.\n",
    ));
    deps.files = Arc::clone(&skill_files) as Arc<dyn trogonai_harness_host::fs::FileSystem>;
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::clone(&deps.clock),
        Arc::clone(&deps.files),
        Arc::new(transport.clone()) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore),
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener),
    )
    .with_directories(skill_files)
    .build();

    let load_startup_state: LoadStartupStateFn =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;

    deps.load_mcp_runtime = Arc::new(|elicitation| {
        let mut runtime = McpRuntime::new(elicitation);
        runtime
            .servers
            .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                    name: "docs".to_owned(),
                    transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                    command: Some("server".to_owned()),
                    required: false,
                    enabled: true,
                    ..trogonai_harness_mcp::server_runtime::catalog::McpServerConfig::default()
                },
            ));
        Ok(Some(runtime))
    });

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    let (persist_yolo_acknowledgment, _yolo_calls, _yolo_warned_first) = counting_yolo_persistence(&stderr);
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    deps.persist_yolo_acknowledgment = persist_yolo_acknowledgment;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--json".to_owned(),
            "--yolo".to_owned(),
            "--no-skills".to_owned(),
            "find a docs reader".to_owned(),
        ],
        crate::ask::run::Config {
            context_limit_overrides: vec![trogonai_harness_config::context_limits::LimitOverride {
                name: trogonai_harness_config::context_limits::Name::McpUpfrontSchemaBytes,
                limit: trogonai_harness_config::context_limits::Limit::Bytes(0),
            }],
            ..config_deps.config(&resolver)
        },
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let raw_stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}\nstderr: {raw_stderr}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1, "{document}");
    assert_eq!(tool_calls[0]["name"], "capability_search");
    assert_eq!(
        tool_calls[0]["status"], "success",
        "capability_search must run with --no-skills when a server exists: {document}"
    );

    let second_request: serde_json::Value = serde_json::from_slice(
        transport.sent()[1]
            .body
            .as_deref()
            .expect("the second request carries a body"),
    )
    .expect("the second request body is JSON");
    let search_result = second_request["prompt"]
        .as_array()
        .expect("a request body carries a prompt array")
        .iter()
        .find_map(|message| {
            message["content"]
                .as_array()?
                .iter()
                .find(|part| part["type"] == "tool-result" && part["toolCallId"] == "c1")
        })
        .unwrap_or_else(|| panic!("no tool-result part for \"c1\" in request body: {second_request}"))
        .get("output")
        .and_then(|output| output.get("value"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("capability_search's tool-result carries text: {second_request}"))
        .to_owned();
    assert!(
        search_result.contains("mcp_docs_read"),
        "MCP discovery still names the server tool: {search_result}"
    );
    assert!(
        !search_result.contains("docs-reader"),
        "--no-skills keeps skill reads out of capability_search: {search_result}"
    );
}

/// The two tests above show a model that already knows a dynamic MCP
/// tool's name reaching `NotSelected`, which is a real result of a real
/// admission check. What they cannot show is the step before that: a
/// model discovering the name in the first place. `trogonai_harness_tools::mcp_meta`
/// implements exactly the two tools that would do it,
/// `McpSearchToolsTool` and `McpSelectToolTool`, each with its own
/// passing unit tests inside that module. This asserts the fact those
/// unit tests cannot for the *entry-composed* registry
/// (`entry::EntryConfig::native_tool_registry` and the calls beside
/// it), which is built before any MCP runtime exists and carries
/// neither meta-tool for that reason. It is no longer the fact that
/// nothing in this workspace ever constructs either tool for a shipped
/// binary: [`AskContext::register_mcp_catalog_tools`] now registers
/// `capability_search` (not `mcp_search_tools`) and `mcp_select_tool`
/// later, per-run, once real MCP-adjacent context state exists --
/// see [`a_model_reaches_an_mcp_tool_by_way_of_capability_search`] for
/// that reach proven live. `mcp_search_tools` itself remains
/// unregistered anywhere in the workspace; only `capability_search`
/// reaches the catalogue on the shipped path today.
///
/// Built through the same `builtin_registry` (`trogonai_harness_tools::builtin_tools`)
/// and `register_native_web_tools_fetching` (`entry/native_web.rs`)
/// calls `entry/mod.rs` uses to build the one `Registry` object shared
/// by the native TUI and headless `trogonai-agent ask` (`cfg.launch.tool_registry`,
/// cloned into both `surface/run.rs`'s `run_ask` call and the TUI
/// launch path), plus `register_native_subagent_tool`
/// (`ask/subagent_registry.rs`) alongside them the same way production
/// does. If either meta-tool were registered anywhere along that real
/// chain, it would show up here.
#[test]
fn the_shipped_registry_never_carries_the_mcp_selection_meta_tools() {
    struct NeverResolves;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::AddressResolver for NeverResolves {
        async fn resolve(
            &self,
            _host: &str,
            _port: u16,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<Vec<std::net::IpAddr>, trogonai_harness_tools::http_fetch::TransportFailureError> {
            panic!("this test never calls a tool, so no connector should ever run");
        }
    }

    struct NeverConnects;

    #[async_trait::async_trait]
    impl trogonai_harness_tools::http_fetch::PinnedConnector for NeverConnects {
        async fn get(
            &self,
            _target: &trogonai_harness_tools::http_fetch::PinnedTarget<'_>,
            _options: &trogonai_harness_tools::http_fetch::FetchOptions,
        ) -> Result<
            trogonai_harness_tools::http_fetch::ConnectorResponse,
            trogonai_harness_tools::http_fetch::TransportFailureError,
        > {
            panic!("this test never calls a tool, so no connector should ever run");
        }
    }

    let mut registry = trogonai_harness_tools::builtin_tools::builtin_registry("/managed/skills");
    crate::entry::native_web::register_native_web_tools_fetching(
        &mut registry,
        Arc::new(crate::entry::UnavailableSearchProvider::default()),
        Arc::new(trogonai_harness_host::Tracer::disabled()),
        trogonai_harness_tools::web_fetch::FetchTransport::new(Arc::new(NeverResolves), Arc::new(NeverConnects)),
    );
    crate::ask::subagent_registry::register_native_subagent_tool(
        &mut registry,
        crate::ask::subagent_provider::AskSubagentProvider::<trogonai_harness_host::memory::OfflineTransport>::new(),
        false,
    );

    assert!(
        registry
            .get(&trogonai_harness_types::ToolName::new("mcp_search_tools").expect("a tool name"))
            .is_none(),
        "mcp_search_tools is implemented (trogonai_harness_tools::mcp_meta::McpSearchToolsTool) but \
             must not be reachable from the registry a shipped binary actually builds"
    );
    assert!(
        registry
            .get(&trogonai_harness_types::ToolName::new("mcp_select_tool").expect("a tool name"))
            .is_none(),
        "mcp_select_tool is implemented (trogonai_harness_tools::mcp_meta::McpSelectToolTool) but \
             must not be reachable from the registry a shipped binary actually builds"
    );
}

/// The registered `SkillTool` is backed by a `FileSystem` whose `read` panics: unlike
/// `web_fetch`'s resolver/connector stand-ins, an empty `MemoryFileSystem` alone would not
/// prove non-dispatch, since a wrongly-admitted call would just fail to find the file and
/// still land on `status: "error"` with no `error` object either, the same shape a
/// correctly-denied call produces. A panic is the unambiguous proof the sibling tests
/// use; the shipped tool never runs at all if the gate held.
///
/// Counterfactual: the assertion below is exact-equality on the whole `tool_calls` array,
/// anchored on `name: "skill"` and `status: "error"` before it demands the array has no
/// `error` key. An absence-only assertion would pass just as happily if the call never
/// reached `tool_calls` at all (a regression indistinguishable from "correctly denied and
/// correctly rendered" without the positive anchor); pinning `name`/`status` first rules
/// that out. Sabotage-verified 2026-09-20: reintroducing an unconditional (non-gated)
/// `error_category` at `tool_records.rs:283` makes this test fail with an `error` object
/// in the panic message, confirming the assertion actually distinguishes gated from
/// ungated behavior rather than passing regardless.
#[test]
fn a_skill_call_a_permission_rule_denies_never_reaches_the_shipped_tool() {
    struct NeverReadsSkillFiles;

    #[async_trait::async_trait]
    impl trogonai_harness_host::fs::FileSystem for NeverReadsSkillFiles {
        async fn read(&self, _path: &std::path::Path) -> Result<Vec<u8>, trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn write(
            &self,
            _path: &std::path::Path,
            _contents: &[u8],
        ) -> Result<(), trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn metadata(
            &self,
            _path: &std::path::Path,
        ) -> Result<trogonai_harness_host::fs::Metadata, trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn read_dir(
            &self,
            _path: &std::path::Path,
        ) -> Result<Vec<std::path::PathBuf>, trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn remove(&self, _path: &std::path::Path) -> Result<(), trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn remove_dir(&self, _path: &std::path::Path) -> Result<(), trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn create_dir_all(&self, _path: &std::path::Path) -> Result<(), trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn rename(
            &self,
            _from: &std::path::Path,
            _to: &std::path::Path,
        ) -> Result<(), trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn canonicalize(
            &self,
            _path: &std::path::Path,
        ) -> Result<std::path::PathBuf, trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn read_link(
            &self,
            _path: &std::path::Path,
        ) -> Result<Option<std::path::PathBuf>, trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
        async fn entry_identity(
            &self,
            _path: &std::path::Path,
        ) -> Result<trogonai_harness_types::FileIdentity, trogonai_harness_host::fs::FsError> {
            panic!("a denied skill call must never reach the file system");
        }
    }

    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"skill\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"name\\\":\\\"reviewer\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"skill\",\"input\":{\"name\":\"reviewer\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a denial was reported back\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(Arc::new(trogonai_harness_tools::SkillTool::new(
            "/tmp/trogonai-test/.trogonai-agent/skills",
            trogonai_harness_skills::ROOT_POLICY,
        )))
        .expect("an empty registry has no name to collide with");
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::new(trogonai_harness_host::memory::FixedClock::new()) as Arc<dyn Clock>,
        Arc::new(NeverReadsSkillFiles) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        Arc::new(transport.clone()) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
    )
    .build();
    // See `a_web_fetch_call_a_permission_rule_denies_never_reaches_the_shipped_tool`'s
    // matching comment: the real dispatcher builds its `ToolMachine` through
    // `AskContext::tool_machine`, which needs `tool_session_id()` to resolve from a real
    // open session, so a real in-memory writable session is opened here too.
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });
    // A rule denying `skill` outright, under `PermissionMode::Ask`: the strictest mode
    // where a decision is genuinely asked for, not `Yolo`, which `RuleGate::evaluate`
    // short-circuits before any rule is even read.
    //
    // `skill`'s target resolves to the call's own `name` argument, not a path or a domain
    // (`trogonai_harness_permissions/src/target.rs`'s `"skill"` match arm), so the pattern below names
    // the skill itself (`reviewer`) rather than a glob or a `domain:` pattern.
    let load_startup_state: LoadStartupStateFn = Rc::new(|model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_startup(model, steps);
        state.permission_mode = PermissionMode::Ask;
        state.permission_rules = PermissionRuleSet::new(vec![trogonai_harness_permissions::PermissionRule::new(
            "skill",
            "reviewer",
            trogonai_harness_contracts::PermissionAction::Deny,
        )]);
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "review this".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    assert!(
        document["output"]
            .as_str()
            .unwrap_or_default()
            .contains("a denial was reported back"),
        "the model's follow-up after the denial should reach the final JSON, got: {document}"
    );
    assert_eq!(
        transport.sent().len(),
        2,
        "exactly the scripted round trip should run: the tool call, then the denial fed back"
    );
    assert_eq!(
        document["tool_calls"],
        serde_json::json!([{
            "name": "skill",
            "status": "error",
        }]),
        "a denied skill call must be recorded with status error and no error object, \
             since skill is not shell; got: {document}"
    );
}

/// Drives a `skill` call denied by [`trogonai_harness_tooling::dispatch::Dispatcher`]'s
/// own gate -- reached through
/// [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`] the same way
/// [`a_skill_call_is_dispatched_loaded_and_reported_in_the_final_json`]
/// reaches an admitted one -- to the JSON this process writes to stdout.
///
/// This drives producer A of `ToolCallOutcome::Rejected`, not producer B:
/// the call reaches `Dispatcher::admit`'s own `RuleGate::evaluate`
/// (`trogonai_harness_tooling/src/dispatch.rs:189`) by way of `execute_authorized`, sets
/// `ToolStatus::Denied`, which `execution_result_from_dispatch`
/// (`trogonai_harness_agent/src/tool_runtime.rs:267`) turns into
/// `ToolExecutionResult.denied`, which `capture_tool_execution_result`
/// (`trogonai_harness_cli/src/ask/tool_records.rs:415-424`) turns into
/// `ToolCallOutcome::Rejected`. It never reaches `step_dispatch.rs`'s
/// serial-call driver or `record_tool_call_rejected` (producer B),
/// because the `process` closure below calls `ToolExecutor::execute`
/// directly instead of running the model loop that owns that driver.
/// `tool_calls.len() == 1` is asserted below, not only the record's
/// shape, so a regression that made both producers fire on the same
/// call would still fail this test.
///
/// What this test can still prove from stdout is that producer A recorded exactly one entry with no `error` object, not the category the two producers agree on internally; proving that agreement now needs a call inside `capture_tool_execution_result` directly, or a `shell`-named call, neither of which this test drives -- [`a_shell_call_denied_by_the_dispatch_gate_carries_error_category_rejected`] below does that instead.
///
/// Counterfactual: this test would pass even if
/// `capture_tool_execution_result` never computed a category for a
/// denied call at all -- for instance if a regression made `result.denied`
/// always read as `false` for producer A, so every denial silently
/// recorded as `ToolFailed` instead of `Rejected` -- because this test
/// only checks that no `error` key is present, never what category was
/// suppressed. It cannot tell a correctly-gated `skill` denial apart from
/// one whose category was simply never computed right; only a
/// `shell`-named call, whose category survives the gate, can prove that.
#[test]
fn a_skill_call_denied_by_the_dispatch_gate_carries_no_error_key_since_skill_is_not_shell() {
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let tool_name = trogonai_harness_types::ToolName::new("skill").expect("a tool name");
                // No grant covers a deny rule; the gate refuses on the
                // rule alone, the same way the sibling denial test does
                // through the full model loop.
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    tool_name,
                    serde_json::json!({"name": "reviewer"}).to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a denied call is still a result, not a run error");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Failure,
                    "a rule-denied call collapses to Failure, same as any other refusal: {}",
                    outcome.model_output
                );
                assert!(
                    outcome.denied,
                    "the dispatch gate's own denial must set ToolExecutionResult.denied"
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(Arc::new(trogonai_harness_tools::SkillTool::new(
            "/tmp/trogonai-test/.trogonai-agent/skills",
            trogonai_harness_skills::ROOT_POLICY,
        )))
        .expect("an empty registry has no name to collide with");
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::new(trogonai_harness_host::memory::FixedClock::new()) as Arc<dyn Clock>,
        Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new())
            as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        Arc::new(trogonai_harness_host::memory::OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
    )
    .build();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let load_startup_state: LoadStartupStateFn = Rc::new(|model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_startup(model, steps);
        // Auto, not Ask: under Ask an unanswered decision is denied with
        // or without a rule, which would leave this test unable to tell
        // a rule-driven denial apart from that fallback. Under Auto, a
        // skill call with no grant and no rule is admitted --
        // `a_skill_call_is_dispatched_loaded_and_reported_in_the_final_json`
        // already proves that -- so the Deny rule below is demonstrably
        // what causes this denial, not the mode.
        state.permission_mode = PermissionMode::Auto;
        state.permission_rules = PermissionRuleSet::new(vec![trogonai_harness_permissions::PermissionRule::new(
            "skill",
            "reviewer",
            trogonai_harness_contracts::PermissionAction::Deny,
        )]);
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "review this".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(
        tool_calls.len(),
        1,
        "exactly one entry, proving neither producer double-counted and producer B did not \
             also fire: got {document}"
    );
    assert_eq!(tool_calls[0]["name"], "skill");
    assert_eq!(tool_calls[0]["status"], "error");
    assert!(
        tool_calls[0].get("error").is_none(),
        "a call denied by the dispatch gate itself must carry no error object, since \
             skill is not shell and error_category is omitted for every non-shell \
             tool; got: {document}"
    );
}

/// The shell-routed twin of [`a_skill_call_denied_by_the_dispatch_gate_carries_no_error_key_since_skill_is_not_shell`] above: same seam, same producer A of `ToolCallOutcome::Rejected` (`Dispatcher::admit`'s `RuleGate::evaluate`, `trogonai_harness_tooling/src/dispatch.rs:189`, by way of `execute_authorized` -> `execution_result_from_dispatch` -> `ToolExecutionResult.denied` -> `capture_tool_execution_result`), but with `shell` as the denied tool's name instead of `skill`.
///
/// Counterfactual: this test would pass wrongly if the `is_shell` gate
/// in `tool_records.rs::append_tool_call_record` were deleted outright
/// (leaving `error_category` unconditional for every tool), because a
/// `shell` call keeps its category either way; only pairing this test
/// with the `skill` test above, which would then start failing, makes
/// the gate itself observable.
#[test]
fn a_shell_call_denied_by_the_dispatch_gate_carries_error_category_rejected() {
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let tool_name = trogonai_harness_types::ToolName::new("shell").expect("a tool name");
                // No grant covers a deny rule; the gate refuses on the
                // rule alone, the same way the `skill` denial test does.
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    tool_name,
                    serde_json::json!({"action": "run", "command": "true"}).to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a denied call is still a result, not a run error");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Failure,
                    "a rule-denied call collapses to Failure, same as any other refusal: {}",
                    outcome.model_output
                );
                assert!(
                    outcome.denied,
                    "the dispatch gate's own denial must set ToolExecutionResult.denied"
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    let spawn = Arc::new(trogonai_harness_host::memory::ScriptedPipeline::answering(vec![
        trogonai_harness_host::PipelineEvent::Ended {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::ExitStatus::Code(0),
        },
    ]));
    let runtime = new_managed_executions(Some(spawn.clone()), Arc::clone(&deps.clock), Arc::clone(&deps.timer));
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
    )]
    let shell = Arc::new(trogonai_harness_tools::shell::ShellTool::new().served_by(runtime));
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(shell)
        .expect("an empty registry has no name to collide with");
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::new(trogonai_harness_host::memory::FixedClock::new()) as Arc<dyn Clock>,
        Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new())
            as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        Arc::new(trogonai_harness_host::memory::OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
    )
    .build();
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let load_startup_state: LoadStartupStateFn = Rc::new(|model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_startup(model, steps);
        // Auto, not Ask: under Ask an unanswered decision is denied with
        // or without a rule, which would leave this test unable to tell
        // a rule-driven denial apart from that fallback.
        state.permission_mode = PermissionMode::Auto;
        state.permission_rules = PermissionRuleSet::new(vec![trogonai_harness_permissions::PermissionRule::new(
            "shell",
            "*",
            trogonai_harness_contracts::PermissionAction::Deny,
        )]);
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "review this".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    assert!(
        spawn.started().is_empty(),
        "the dispatch denial must precede the available backend's command execution"
    );
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(
        tool_calls.len(),
        1,
        "exactly one entry, proving neither producer double-counted and producer B did not \
             also fire: got {document}"
    );
    assert_eq!(tool_calls[0]["name"], "shell");
    assert_eq!(tool_calls[0]["status"], "error");
    let error = tool_calls[0].get("error").expect(
        "a shell call denied by the dispatch gate keeps its error object, since \
                     error_category is omitted only for non-shell tools",
    );
    assert_eq!(
        error.get("category"),
        Some(&serde_json::Value::String("rejected".to_owned())),
        "a dispatch-gate denial is Rejected, not ToolFailed or RuntimeFailed; got: {document}"
    );
}

/// The closing half of the permission-denial pair above and in
/// [`a_web_search_call_a_settings_sourced_permission_rule_denies_never_reaches_the_shipped_tool`]:
/// neither of those two tests combines the real model-turn loop with a
/// denial signal read directly out of the shipped `--json` stdout.
/// `a_web_search_call_...` drives
/// [`crate::ask::agent_deps::process_queued_prompt_default`] (the real
/// loop) but its permission-specific assertions read `second_request`,
/// the outgoing follow-up request body off the scripted transport, not
/// `raw_stdout`; `error_category` is nulled for `web_search`
/// (`ask/tool_records.rs:265`'s `is_shell` gate), so no assertion on
/// that run's `document` could have recovered a permission signal
/// either way.
/// [`a_shell_call_denied_by_the_dispatch_gate_carries_error_category_rejected`]
/// above reads `document["tool_calls"][0]["error"]["category"]`
/// directly, the right layer, but hand-builds the `ToolCall` and passes
/// it straight to [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`],
/// not through the shipped loop.
///
/// This test is the combination: a `shell` call reaches
/// [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`] by way of a
/// scripted model turn parsed and dispatched by the real
/// `process_queued_prompt_default`, denied by a real
/// [`trogonai_harness_permissions::PermissionRule`], and the denial is read out of
/// `raw_stdout`, the actual bytes the shipped `--json` surface writes.
/// `shell` is the only tool for which this is even possible:
/// `append_tool_call_record`'s `is_shell` gate (`ask/tool_records.rs:265`)
/// nulls `error_category` for every other tool name.
///
/// `PermissionMode::Auto`, not `Ask`, for the same reason
/// [`a_shell_call_denied_by_the_dispatch_gate_carries_error_category_rejected`]
/// above uses it: under `Ask` an unanswered decision is denied with or
/// without a rule, which would leave this test unable to tell a
/// rule-driven denial apart from that fallback.
#[test]
fn a_shell_call_denied_by_a_real_rule_through_the_scripted_model_loop_carries_error_category_rejected_in_raw_stdout() {
    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"shell\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"action\\\":\\\"run\\\",\\\"command\\\":\\\"true\\\",\\\"tty\\\":true,\\\"shell\\\":{\\\"kind\\\":\\\"executable\\\",\\\"path\\\":\\\"/bin/bash\\\"}}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"shell\",\"input\":{\"action\":\"run\",\"command\":\"true\",\"tty\":true,\"shell\":{\"kind\":\"executable\",\"path\":\"/bin/bash\"}}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a denial was reported back\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
    )]
    let shell = Arc::new(trogonai_harness_tools::shell::ShellTool::new());
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(shell)
        .expect("an empty registry has no name to collide with");

    // Same reason as the `web_search` denial test above: the real
    // dispatcher builds its `ToolMachine` off a real open session.
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });

    let load_startup_state: LoadStartupStateFn = Rc::new(move |model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_startup(model, steps);
        // Auto, not Ask: see the doc comment above.
        state.permission_mode = PermissionMode::Auto;
        state.permission_rules = PermissionRuleSet::new(vec![trogonai_harness_permissions::PermissionRule::new(
            "shell",
            "*",
            trogonai_harness_contracts::PermissionAction::Deny,
        )]);
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "run it".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1, "got: {document}");
    assert_eq!(tool_calls[0]["name"], "shell");
    assert_eq!(tool_calls[0]["status"], "error");
    let error = tool_calls[0].get("error").expect(
        "a shell call denied by a real rule through the real model-turn loop must keep \
             its error object in raw stdout, since error_category is omitted only for \
             non-shell tools",
    );
    assert_eq!(
        error.get("category"),
        Some(&serde_json::Value::String("rejected".to_owned())),
        "a dispatch-gate denial reached through the real model-turn loop is Rejected, \
             not ToolFailed or RuntimeFailed, and this must be readable straight out of \
             raw_stdout; got: {document}"
    );
    assert_eq!(
        transport.sent().len(),
        2,
        "exactly the scripted round trip should run: the tool call, then the denial fed \
             back to the model"
    );
}

/// A `shell` call that names no shell of its own still reaches the
/// permission ladder, because the host is asked which login shell this
/// account is recorded as using.
///
/// The sibling test above has its scripted model hand every call an explicit `shell: {kind: executable, path: /bin/bash}`. Until that wire existed here, `assemble_ask_tool_world!` handed `trogonai_harness_tooling::run_command::CommandHost` a `login_shell` of `None`, and `trogonai_harness_permissions::supported_login_shell` then refused every call that named no shell with `MissingLoginShell` -- before any rule was read, so an allowed command and a denied one failed identically and the run reported a top-level `error` with no `tool_calls` at all.
///
/// The deny rule here is the same as the sibling's, and so is the assertion, which is the
/// point: the call has to get far enough to be refused *by the rule* rather than by the
/// missing shell.
#[test]
fn a_shell_call_naming_no_shell_is_given_the_accounts_login_shell_and_reaches_the_rule() {
    /// The password database as each platform's front end prints it.
    struct RecordedAccount;

    #[async_trait::async_trait]
    impl ProcessSpawn for RecordedAccount {
        async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
            let stdout = match command.program.as_str() {
                "/usr/bin/id" => "501\n",
                "/usr/bin/dscacheutil" => "name: ada\nuid: 501\nshell: /bin/bash\n",
                "/usr/bin/getent" => "ada:x:501:501:Ada:/home/ada:/bin/bash\n",
                other => return Err(ProcessError::NotFound(other.to_owned())),
            };
            Ok(ProcessOutput {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: ExitStatus::Code(0),
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
            })
        }
    }

    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"shell\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"action\\\":\\\"run\\\",\\\"command\\\":\\\"true\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"shell\",\"input\":{\"action\":\"run\",\"command\":\"true\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a denial was reported back\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
    )]
    let shell = Arc::new(trogonai_harness_tools::shell::ShellTool::new());
    deps.tool_registry = trogonai_harness_tooling::Registry::new()
        .with(shell)
        .expect("an empty registry has no name to collide with");

    let files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new());
    deps.files = files.clone();
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::new(trogonai_harness_host::memory::FixedClock::new()) as Arc<dyn Clock>,
        files.clone() as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        Arc::new(trogonai_harness_host::memory::OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
    )
    .with_directories(files as Arc<dyn trogonai_harness_host::DirectoryTree>)
    .with_process(Arc::new(RecordedAccount) as Arc<dyn ProcessSpawn>)
    .build();

    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });

    let load_startup_state: LoadStartupStateFn = Rc::new(move |model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_startup(model, steps);
        state.permission_mode = PermissionMode::Auto;
        state.permission_rules = PermissionRuleSet::new(vec![trogonai_harness_permissions::PermissionRule::new(
            "shell",
            "*",
            trogonai_harness_contracts::PermissionAction::Deny,
        )]);
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();
    let mut config = config_deps.config(&resolver);
    config.command_shell = Arc::new(crate::command_shell::NativeCommandShell::for_environment(
        &trogonai_harness_host::MapEnvironment::new(),
        Arc::new(RecordedAccount),
    ));

    let code = run_with_deps(&["--json".to_owned(), "run it".to_owned()], config, deps).unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    assert_eq!(
        document.get("error"),
        None,
        "a call naming no shell must not fail the whole run the way an unresolved \
             login shell does; got: {document}"
    );
    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1, "got: {document}");
    assert_eq!(tool_calls[0]["name"], "shell");
    assert_eq!(tool_calls[0]["status"], "error");
    assert_eq!(
        tool_calls[0].get("error").and_then(|error| error.get("category")),
        Some(&serde_json::Value::String("rejected".to_owned())),
        "the call reached the deny rule, which means the login shell was settled from \
             the account record rather than refused for being absent; got: {document}"
    );
}

/// Closes the seam named against
/// [`a_subagent_call_dispatches_a_real_child_turn_whose_text_reaches_the_final_json`]
/// below: that test's own doc comment discloses that its `process`
/// closure builds the `ToolCall` by hand and reaches it through
/// [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`] directly, one layer
/// past the step where a real model turn's tool-call deltas would have
/// to be parsed into that `ToolCall` in the first place. This test does
/// not take that shortcut: `process` here is the real, unwrapped
/// [`crate::ask::agent_deps::process_queued_prompt_default`], the same
/// function `trogonai-agent ask` runs in production, and the scripted model reply it
/// reads is a `tool-call` SSE event the loop itself has to decode into a
/// `subagent` `ToolCall` before any admission or dispatch can happen.
///
/// Three scripted replies run against the one shared transport, in the
/// order production actually issues them: the parent's first turn (which
/// emits the `subagent` tool call), the child's own turn (dispatched
/// through the real managed driver once the parent's call is admitted),
/// and the parent's follow-up turn once the tool result is fed back.
/// `subagent`'s risk is `Reversible`, so an explicit `Allow` rule is
/// what admits it under `PermissionMode::Auto`, the same shape
/// [`a_shell_call_denied_by_a_real_rule_through_the_scripted_model_loop_carries_error_category_rejected_in_raw_stdout`]
/// uses for its `Deny` rule.
///
/// `error_category`/`error_code` are nulled for every non-shell tool
/// (`ask/tool_records.rs:265`), so this test asserts a success path
/// straight out of `raw_stdout` (`tool_calls[0]["status"] == "success"`)
/// rather than anything under `"error"`, and backs it with an
/// independent readback of the child session's own persisted history,
/// the same way the hand-built test above does, so the JSON assertion
/// cannot pass for the wrong reason.
#[test]
fn a_subagent_call_constructed_by_the_real_model_loop_is_dispatched_by_the_managed_driver_and_reported_in_the_final_json()
 {
    // The parent turn polls the child's whole turn inside its own tool
    // call, which in a debug build needs more than a test thread's 2 MiB.
    // The interactive worker runs turns on a 16 MiB thread for the same
    // reason; the headless binary has the main thread's 8 MiB.
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(subagent_call_from_the_model_loop_is_reported_in_the_final_json)
        .expect("the test thread starts")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

fn subagent_call_from_the_model_loop_is_reported_in_the_final_json() {
    let parent_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"subagent\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"command\\\":{\\\"create\\\":{\\\"name\\\":\\\"reviewer\\\",\\\"mode\\\":\\\"one_off\\\",\\\"prompt\\\":\\\"say hi\\\"}}}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"subagent\",\"input\":{\"command\":{\"create\":{\"name\":\"reviewer\",\"mode\":\"one_off\",\"prompt\":\"say hi\"}}}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let child_turn = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"child turn reporting in\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t2\",\"delta\":\"the reviewer replied\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(parent_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(child_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    // Two session ids mint in-process: the root session and the managed
    // child `Command::Create` admits. See the identical comment on
    // `a_subagent_call_dispatches_a_real_child_turn_whose_text_reaches_the_final_json`
    // below for why `FixedEntropy::zeroed()` would make the child its
    // own parent here.
    deps.entropy = Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(Arc::clone(&home));
    let load_startup_state: LoadStartupStateFn = Rc::new(move |model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_saved_startup(model, steps);
        state.permission_mode = PermissionMode::Auto;
        state.permission_rules = PermissionRuleSet::new(vec![trogonai_harness_permissions::PermissionRule::new(
            "subagent",
            "*",
            trogonai_harness_contracts::PermissionAction::Allow,
        )]);
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));
    let provider = crate::ask::subagent_provider::AskSubagentProvider::<SharedScriptedTransport>::new();
    crate::ask::subagent_registry::register_native_subagent_tool(&mut deps.tool_registry, Arc::clone(&provider), false);
    deps.subagent_provider = Some(provider);

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "--auto".to_owned(),
            "spawn a reviewer".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(tool_calls.len(), 1, "tool_calls: {tool_calls:?}");
    assert_eq!(tool_calls[0]["name"], "subagent");
    assert_eq!(
        tool_calls[0]["status"], "success",
        "a call the real model loop constructed and the managed driver ran to completion \
             must be reported as a success in raw_stdout; got: {document}"
    );

    // Precondition, independent of the JSON above: the child session
    // the managed driver actually opened must hold the exact scripted
    // text, or the success status above could pass for the wrong
    // reason (an envelope reporting `ok: true` with nothing behind it).
    let root_session_id = document["session_id"].as_str().expect("session_id is a string");
    let store = read_back_store(&home);
    let read_back = ReadBackHost::new();
    let sessions = futures_executor::block_on(trogonai_harness_session::listing::list(&store, &read_back.host()));
    let child_session_id = sessions
        .iter()
        .map(|summary| summary.id.as_str().to_owned())
        .find(|id| id != root_session_id)
        .unwrap_or_else(|| {
            panic!("a managed create opens a second, child session distinct from the root\nsessions: {sessions:?}")
        });
    let child = futures_executor::block_on(store.load_read_only(
        &trogonai_harness_types::SessionId::new(&child_session_id).expect("a session id"),
        &trogonai_harness_session::ResumeOptions::default(),
        &read_back.host(),
    ))
    .expect("the child session the run just wrote is still readable");
    assert!(
            child.history.turns().iter().any(|turn| matches!(
                turn,
                trogonai_harness_types::HistoryTurn::Assistant(assistant) if assistant.assistant == "child turn reporting in"
            )),
            "the child's own history must hold the turn the run reported success for\nhistory: {:?}",
            child.history.turns(),
        );

    assert_eq!(
        transport.sent().len(),
        3,
        "exactly the scripted round trip should run: the parent's tool call, the child's \
             own turn, and the parent's follow-up once the tool result is fed back"
    );
}

/// Drives a `subagent` `create`/`one_off` call all the way from the real
/// dispatcher through a real child turn to the JSON this process writes
/// to stdout. Shaped like
/// [`a_web_fetch_call_is_dispatched_fetched_and_reported_in_the_final_json`]:
/// the `process` closure builds the tool call by hand and reaches it
/// through [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`], the same
/// seam the real model-loop dispatcher uses once a call has already been
/// decided on. What is real and unstubbed below that point is the
/// subagent tool itself (registered the way production registers it,
/// `run.rs:1910`'s `AskSubagentProvider::new()` +
/// `register_native_subagent_tool`), `AskChild::run`, and the child's own
/// model turn, which reaches a [`ScriptedTransport`] through
/// `Config::agent_stream_provider` (`subagent_child.rs:282`'s
/// `Arc::new(self.ctx.cfg.gateway_provider.clone())`, unchanged
/// production code). The one scripted reply is asserted against
/// [`ScriptedTransport::sent`] as well as against the final JSON, so a
/// test that never actually dispatched a child cannot pass by
/// coincidence. `web_fetch`'s risk is `ReadOnly`, so its own test never
/// has to reckon with approval; `subagent`'s is `ToolRisk::Reversible`
/// (`subagent.rs:739`), whose `PermissionTarget::ToolName` gate
/// (`RuleGate::evaluate`, `trogonai_harness_permissions/src/gate.rs`) denies outright
/// once no rule or grant covers it, in every mode but `Yolo`; `--auto`
/// alone does not admit it. What admits the call is the `SessionGrant`
/// the `process` closure gives itself before calling `execute`, which
/// stands in for what a real interactive approval leaves behind, not a
/// seam added to force success. `--auto` still runs the surrounding turn
/// unattended, the same way a real headless session would.
///
/// `envelope["result"]` below is asserted flat, not `envelope["requested"]["result"]`.
///
/// [`ScriptedTransport`]: trogonai_harness_host::memory::ScriptedTransport
#[test]
fn a_subagent_call_dispatches_a_real_child_turn_whose_text_reaches_the_final_json() {
    let child_turn = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"child turn reporting in\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new().answering(
            trogonai_harness_host::memory::ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(child_turn.as_bytes()),
        ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> = Rc::new(
        |ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let tool_name = trogonai_harness_types::ToolName::new("subagent").expect("a tool name");
                // `subagent`'s risk is `Reversible`, so `RuleGate::evaluate`
                // (trogonai_harness_permissions/src/gate.rs) never reaches an auto-admit:
                // with no rule at all for the tool, `RuleDecision::None`
                // fails `authorized_by_rule`, and its `fallback` denies any
                // non-read-only risk outright regardless of
                // `PermissionMode`. Only a grant already covering the
                // call's target (its own name, for a `ToolName` target)
                // reaches the `allow` branch. A `SessionGrant` is what a
                // real interactive approval leaves behind, so granting one
                // here stands in for "a person already approved this
                // tool," not for a seam added to force success.
                let mut grants = trogonai_harness_permissions::grant::SessionGrants::new();
                grants.allow_call(&tool_name, tool_name.as_str());
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    tool_name,
                    serde_json::json!({
                        "command": {
                            "create": {
                                "name": "reviewer",
                                "mode": "one_off",
                                "prompt": "say hi"
                            }
                        }
                    })
                    .to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a wired subagent tool runs, not returns a run error");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success,
                    "a scripted, successful child turn is a successful create\nstatus_detail: {:?}\nfailure_kind: {:?}\nmodel_output: {}",
                    outcome.status_detail,
                    outcome.failure_kind,
                    outcome.model_output,
                );
                // `outcome.status` alone cannot tell "reported the
                // child's real answer" apart from "reported success with
                // nothing to say" -- `terminal_result`'s `Completed`
                // branch (trogonai_harness_subagent/src/tool_host/managed.rs:246-259)
                // took the `ok: true` arm on `result.is_some()` alone,
                // regardless of what that text was. Parsing the envelope
                // and pinning `result` to the exact scripted string is
                // what actually distinguishes "loaded the right turn"
                // from "loaded something" -- `child_result_unavailable`
                // is the failure this same envelope reports when the
                // caller never loads the text at all
                // (`tool_host_runtime/managed.rs`'s `observe_managed_state`
                // loop, which is the path a fresh `Command::Create` like
                // this one drives).
                let envelope: serde_json::Value = serde_json::from_str(&outcome.model_output).unwrap_or_else(|error| {
                    panic!("the model-facing envelope is JSON: {error}\n{}", outcome.model_output)
                });
                assert_eq!(envelope["ok"], true, "envelope: {envelope}");
                assert_eq!(
                    envelope["result"], "child turn reporting in",
                    "the success envelope must carry the child's own committed text, \
                         not merely report ok: true\nenvelope: {envelope}"
                );

                // Replay: the same call id, submitted again after the
                // child has already settled, is answered from admission
                // alone rather than by starting a second child --
                // `admit_existing_operation`'s `Completed` arm
                // (trogonai_harness_subagent/src/tool_host/managed.rs:783), reached
                // through `tool_host_runtime/managed.rs`'s *other*
                // `complete_managed_result` call site (`:685`), which
                // takes its work id from the outer `operation_id` rather
                // than the loop's own `work_id` parameter. Proving this
                // arm also carries the text, not just the loop above,
                // is the only way to know both call sites were fixed
                // rather than just the one this test happened to reach
                // first.
                let replay_call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    trogonai_harness_types::ToolName::new("subagent").expect("a tool name"),
                    serde_json::json!({
                        "command": {
                            "create": {
                                "name": "reviewer",
                                "mode": "one_off",
                                "prompt": "say hi"
                            }
                        }
                    })
                    .to_string(),
                );
                let replay_request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    replay_call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let replay_outcome =
                    trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, replay_request).await;
                let replay_outcome = replay_outcome.expect("replaying the same call id runs, not returns a run error");
                assert_eq!(
                    replay_outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success,
                    "a replayed call onto an already-completed child is still a successful create\nstatus_detail: {:?}\nfailure_kind: {:?}\nmodel_output: {}",
                    replay_outcome.status_detail,
                    replay_outcome.failure_kind,
                    replay_outcome.model_output,
                );
                let replay_envelope: serde_json::Value = serde_json::from_str(&replay_outcome.model_output)
                    .unwrap_or_else(|error| {
                        panic!(
                            "the replayed envelope is JSON: {error}\n{}",
                            replay_outcome.model_output
                        )
                    });
                assert_eq!(replay_envelope["ok"], true, "replay envelope: {replay_envelope}");
                assert_eq!(
                    replay_envelope["result"], "child turn reporting in",
                    "the `ManagedAdmission::Completed` replay arm must carry the same \
                         committed text the first, freshly-observed completion did\nreplay envelope: {replay_envelope}"
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        },
    );
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    // This run mints two session ids in-process -- the root session
    // `initialize_session_stores` opens below, and the managed child
    // `Command::Create` admits -- so the fixture default of
    // `FixedEntropy::zeroed()` (same bytes on every draw) would hand
    // both the same id, making the child its own parent. A record like
    // that fails `control_store::parse_record`'s self-parent guard on
    // the very next read (`LoadError::Invalid`), which is a fixture
    // defect indistinguishable from a stuck admission unless the two
    // ids are actually different, as they always are in production
    // under `SystemEntropy`.
    deps.entropy = Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    // A subagent host only installs when the run has an open session
    // store (`subagent_host.rs`'s `try_install_subagent_host`), so this
    // run needs the real `initialize_session_stores`, not a skipped one.
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(Arc::clone(&home));
    // A real `initialize_session_stores` needs `configured_model` set, or
    // it refuses the empty model before it ever opens the store.
    deps.load_startup_state =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));
    let provider = crate::ask::subagent_provider::AskSubagentProvider::<SharedScriptedTransport>::new();
    crate::ask::subagent_registry::register_native_subagent_tool(&mut deps.tool_registry, Arc::clone(&provider), false);
    deps.subagent_provider = Some(provider);
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "--auto".to_owned(),
            "spawn a reviewer".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let raw_stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}\nstderr: {raw_stderr}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    // Two, not one: the `process` closure above drives both
    // `ToolExecutor::execute` calls (the fresh create and the replay) in
    // one invocation, and `AskContext::execute` (`agent_deps.rs`)
    // records every call that returns `Ok`, regardless of which call
    // site inside `execute` answered it.
    assert_eq!(tool_calls.len(), 2, "tool_calls: {tool_calls:?}");
    assert_eq!(tool_calls[0]["name"], "subagent");
    assert_eq!(tool_calls[1]["name"], "subagent");

    // Precondition, checked before trusting anything the envelope
    // claimed above: the child session that ran actually committed a
    // turn with this exact text, independent of whatever
    // `complete_managed_result` did with it. Without this, a run whose
    // child history came back empty and whose envelope carried `None`
    // would still pass the assertions above under the old, unfixed
    // behavior -- this is what makes the assertions observe the fix
    // rather than merely coexist with it.
    let root_session_id = document["session_id"].as_str().expect("session_id is a string");
    let store = read_back_store(&home);
    let read_back = ReadBackHost::new();
    let sessions = futures_executor::block_on(trogonai_harness_session::listing::list(&store, &read_back.host()));
    let child_session_id = sessions
        .iter()
        .map(|summary| summary.id.as_str().to_owned())
        .find(|id| id != root_session_id)
        .unwrap_or_else(|| {
            panic!("a managed create opens a second, child session distinct from the root\nsessions: {sessions:?}")
        });
    let child = futures_executor::block_on(store.load_read_only(
        &trogonai_harness_types::SessionId::new(&child_session_id).expect("a session id"),
        &trogonai_harness_session::ResumeOptions::default(),
        &read_back.host(),
    ))
    .expect("the child session the run just wrote is still readable");
    assert!(
            child.history.turns().iter().any(|turn| matches!(
                turn,
                trogonai_harness_types::HistoryTurn::Assistant(assistant) if assistant.assistant == "child turn reporting in"
            )),
            "the child's own history must actually hold the turn the envelope claims to \
             report, or the envelope assertions above would pass for the wrong reason\n\
             history: {:?}",
            child.history.turns(),
        );

    // Not asserted: that `raw_stdout` contains "child turn reporting
    // in" verbatim. `ToolCallRecord` (`run.rs:235`) carries a completion
    // field per tool that needs its own structured JSON (`web_fetch`'s
    // `web_fetch_completion`, `web_search`'s own field, and so on), and
    // has none for `subagent` -- the model-facing envelope this test
    // already parses out of `outcome.model_output` above is where the
    // child's text is carried; nothing re-embeds it into the CLI's own
    // `tool_calls` JSON. That is also why this test's `process` closure
    // drives `ToolExecutor::execute` directly rather than letting a real
    // model turn read the tool result back: there is no scripted model
    // reply here to echo it into `document["output"]` either.

    let sent = transport.sent();
    assert_eq!(
        sent.len(),
        1,
        "the dispatched child turn should have reached the scripted transport, got: {sent:?}"
    );
}

/// The failure counterpart to
/// [`a_subagent_call_dispatches_a_real_child_turn_whose_text_reaches_the_final_json`]:
/// a real managed child turn whose own provider call fails, driven
/// through the shipped `run_with_deps` entry point exactly the same way,
/// not a hand-built [`ManagedObservation`].
///
/// Before the production fix this test caught, the observed failure was
/// not the generic fallback string but a panic one step earlier:
/// `result is a string: {"ok":false,"result":null,"error_code":
/// "child_result_unavailable"}`. `RunOutcome::Completed` carries no
/// guarantee the turn actually committed anything (its own doc comment
/// on `RunOutcome`, `trogonai_harness_subagent/src/execution/recovery.rs:22`, says as
/// much), and the managed adapter's `ManagedServices::run`
/// (`trogonai_harness_agent/src/subagent_execution/tool_host_runtime/managed.rs`)
/// returned that `Completed` outcome unchanged even when
/// `turn.committed()` was `false` -- unlike the non-managed sibling
/// driver, which grades this itself (`owner/run.rs:441-446`: `if
/// turn.committed() { WorkOutcome::Completed } else {
/// WorkOutcome::Failed }`). So `run_one` took the `Ok(RunOutcome::
/// Completed)` arm, never saw an `Err` at all, and `terminal_result`
/// landed on its `result: None` branch -- `child_result_unavailable`,
/// not a refusal and not the generic fallback either.
///
/// Counterfactual: two production lines each independently turn this
/// test red if deleted.
/// - `managed.rs`'s `Ok(RunOutcome::Completed) if !turn.committed() =>
///   Err(ServiceError::ProviderFailed)` match arm. Delete it and
///   `envelope["result"]` goes back to JSON `null`, failing the
///   `.as_str()` unwrap before either `assert!` below even runs.
/// - The block right after it that reads `turn.failure_diagnostic()`
///   into `self.last_failure_diagnostic` and hands it back from
///   `run_failure_diagnostic`. Delete that (keeping the `committed()`
///   check) and `result` stays a string but falls back to `run_one`'s
///   generic `"the provider failed that turn"` text, failing the first
///   `assert!`.
///
/// The turn itself calls `TurnContext::set_failure_diagnostic`
/// (`subagent_adapter/live.rs:477`, on every non-2xx gateway reply) and
/// records a specific reason, same as the non-managed sibling driver
/// does (`owner/run.rs:456`: `turn.failure_diagnostic().or_else(...)`).
/// The reason-plumbing downstream of `OneOutcome.failure`
/// (`failed_outcome`/`Owner::complete_slot`/`child.last_failure`/
/// `observation_from_child`/`complete_managed_result`) was already
/// correct and is untouched by this fix; what was missing was ever
/// producing an `Err` -- and then a real reason -- out of
/// `ManagedServices::run` in the first place for this failure path.
#[test]
fn a_subagent_call_whose_child_turn_fails_carries_the_real_reason_not_a_generic_one() {
    // 400, not 500: `trogonai_harness_gateway::retry::is_retryable_status` retries
    // 429/500/502/503/504, and this scripted transport carries only one
    // reply, so a retryable status here would not fail cleanly -- it
    // would drive a second request the script has no answer for.
    assert_failed_child_reports(
        trogonai_harness_host::memory::ScriptedReply::new(400),
        &["provider_http_error", "400"],
    );
}

#[test]
fn a_subagent_call_whose_child_provider_fails_mid_stream_carries_what_the_provider_said() {
    assert_failed_child_reports(
        trogonai_harness_host::memory::ScriptedReply::new(200).body(
            b"data: {\"type\":\"error\",\"error\":{\"code\":\"invalid_request_error\",\"message\":\"the prompt names an unknown tool\"}}\n\ndata: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"error\"}}\n\n",
        ),
        &["the prompt names an unknown tool"],
    );
}

#[test]
fn a_subagent_call_whose_child_answer_contradicts_itself_says_so() {
    assert_failed_child_reports(
        trogonai_harness_host::memory::ScriptedReply::new(200)
            .body(b"data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n"),
        &["agent_turn_failed", "InvalidToolFinish"],
    );
}

/// Runs one subagent call whose child gets `reply`, and checks the reason the
/// parent is given names every one of `expected`.
fn assert_failed_child_reports(reply: trogonai_harness_host::memory::ScriptedReply, expected: &'static [&'static str]) {
    let transport =
        SharedScriptedTransport::new(trogonai_harness_host::memory::ScriptedTransport::new().answering(reply));

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(move |ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let tool_name = trogonai_harness_types::ToolName::new("subagent").expect("a tool name");
                let mut grants = trogonai_harness_permissions::grant::SessionGrants::new();
                grants.allow_call(&tool_name, tool_name.as_str());
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    tool_name,
                    serde_json::json!({
                        "command": {
                            "create": {
                                "name": "reviewer",
                                "mode": "one_off",
                                "prompt": "say hi"
                            }
                        }
                    })
                    .to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a wired subagent tool runs, not returns a run error");

                let envelope: serde_json::Value = serde_json::from_str(&outcome.model_output).unwrap_or_else(|error| {
                    panic!("the model-facing envelope is JSON: {error}\n{}", outcome.model_output)
                });
                assert_eq!(envelope["ok"], false, "envelope: {envelope}");
                let result = envelope["result"]
                    .as_str()
                    .unwrap_or_else(|| panic!("result is a string: {envelope}"));
                assert!(
                    expected.iter().all(|expected| result.contains(expected)),
                    "a failed managed child turn must carry the turn's own captured \
                         diagnostic, not the generic `agent_execution: {{ServiceError}}` \
                         fallback text\nresult: {result}\nenvelope: {envelope}"
                );
                assert!(!result.contains("AgentExecutionFailed"), "result: {result}");
                assert!(
                    !result.contains("the provider failed that turn"),
                    "this is exactly the swallowed generic fallback the production fix \
                         removed for this path\nresult: {result}"
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    deps.entropy = Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(Arc::clone(&home));
    deps.load_startup_state =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));
    let provider = crate::ask::subagent_provider::AskSubagentProvider::<SharedScriptedTransport>::new();
    crate::ask::subagent_registry::register_native_subagent_tool(&mut deps.tool_registry, Arc::clone(&provider), false);
    deps.subagent_provider = Some(provider);
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &[
            "--tools".to_owned(),
            "all".to_owned(),
            "--json".to_owned(),
            "--auto".to_owned(),
            "spawn a reviewer".to_owned(),
        ],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let raw_stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}\nstderr: {raw_stderr}");
}

/// The admission half of what [`a_subagent_call_dispatches_a_real_child_turn_whose_text_reaches_the_final_json`] proves end to end: that a `subagent` call with no [`trogonai_harness_permissions::grant::SessionGrants`] entry and no [`trogonai_harness_permissions::PermissionRule`] reaches the shipped tool at all, under `AskContext::tool_machine`'s own gate, not a synthetic one. The sibling test above still seeds a grant because it is proving completion, not admission, and a grant is the cheapest way to hold admission fixed while the child turn is what is actually under test; this test holds the opposite fixed, seeding no grant so a still-broken gate would show up here first.
///
/// `outcome.status` alone cannot tell a permission refusal apart from a
/// downstream failure (`execution_result_from_dispatch`,
/// `trogonai_harness_agent/src/tool_runtime.rs`, collapses every non-`Success`
/// `ToolStatus` into one `Failure`), so this reads
/// `trogonai_harness_contracts::failure::is_permission_denied` on the call's own
/// `model_output` instead of trusting the status code. A call that is
/// admitted and then fails or hangs further into child-turn dispatch is
/// a different, already-known gap and is not what this test is for.
#[test]
fn a_subagent_call_with_no_grant_is_admitted_by_the_shipped_gate() {
    let child_turn = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"child turn reporting in\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new().answering(
            trogonai_harness_host::memory::ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(child_turn.as_bytes()),
        ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let tool_name = trogonai_harness_types::ToolName::new("subagent").expect("a tool name");
                // No `SessionGrant` seeded here: this is the direct
                // proof that the fallback fix, not a grant standing in
                // for a real approval, is what admits the call.
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised: Vec<String> = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("q-call").expect("a call id"),
                    tool_name,
                    serde_json::json!({
                        "command": {
                            "create": {
                                "name": "reviewer",
                                "mode": "one_off",
                                "prompt": "say hi"
                            }
                        }
                    })
                    .to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                    &grants,
                    &advertised,
                    1024,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request).await;
                let outcome = outcome.expect("a wired subagent tool runs, not returns a run error");
                assert!(
                    !trogonai_harness_contracts::failure::is_permission_denied(&outcome.model_output),
                    "a subagent call with no rule and no grant should reach the shipped tool, \
                         not be refused at the gate, but was denied for reason {:?}\n\
                         status: {:?}\nstatus_detail: {:?}\nmodel_output: {}",
                    trogonai_harness_contracts::failure::denial_reason(&outcome.model_output),
                    outcome.status,
                    outcome.status_detail,
                    outcome.model_output,
                );
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    // A subagent host only installs when the run has an open session
    // store (`subagent_host.rs`'s `try_install_subagent_host`), the same
    // requirement the sibling completion test documents.
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(Arc::clone(&home));
    deps.load_startup_state =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));
    let provider = crate::ask::subagent_provider::AskSubagentProvider::<SharedScriptedTransport>::new();
    crate::ask::subagent_registry::register_native_subagent_tool(&mut deps.tool_registry, Arc::clone(&provider), false);
    deps.subagent_provider = Some(provider);
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "--auto".to_owned(), "spawn a reviewer".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let raw_stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}\nstderr: {raw_stderr}");
}

/// Drives a `subagent` `create`/`one_off` call the real dispatcher sees
/// denied by a permission rule, all the way from the model's scripted
/// tool call through the real [`trogonai_harness_permissions`] gate to the JSON this
/// process writes to stdout. Shaped like
/// [`a_web_fetch_call_a_permission_rule_denies_never_reaches_the_shipped_tool`]:
/// the model turn is scripted and `process_queued_prompt_default` is the
/// real, unstubbed dispatcher, not
/// [`trogonai_harness_agent::runtime_deps::ToolExecutor::execute`] called by hand with
/// a pre-granted [`trogonai_harness_permissions::grant::SessionGrants`] the way
/// [`a_subagent_call_dispatches_a_real_child_turn_whose_text_reaches_the_final_json`]
/// does above it. The denial has to come from a real
/// [`trogonai_harness_permissions::PermissionRule`] the shipped gate reads, not from a
/// harness that reproduces its shape.
///
/// `subagent` itself is registered the way production registers it
/// (`AskSubagentProvider::new()` + `register_native_subagent_tool`), so
/// there is a real child runner a wrongly-admitted call could reach. It
/// never should: the transport is scripted with exactly the two replies
/// the outer turn needs (the tool call, then the model's follow-up once
/// the denial is fed back), and nothing for a child turn. A call that
/// slipped past the gate would have asked this same transport for a
/// third reply that was never queued; [`ScriptedTransport::sent`] is
/// asserted at the end to show that never happened.
///
/// The "no `error` object" half of that is asserted twice, deliberately
/// by different means. The structural `assert_eq!` below already proves
/// it by exact-matching the whole `tool_calls[0]` object, but a reader
/// skimming for the absence-of-`error` guarantee specifically might
/// reach for `!document.to_string().contains("\"error\"")` instead --
/// and that check would be wrong on this exact document, because
/// `"status":"error"` is present and contains the substring `"error"`
/// too. A `.contains()` check cannot tell "the record's `status` field
/// is the string `error`" apart from "the record carries an `error`
/// key", so it would fail on correct output here. The second assertion
/// below parses instead, and checks the one key that matters.
#[test]
fn a_subagent_call_a_permission_rule_denies_never_reaches_the_shipped_tool() {
    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"subagent\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"command\\\":{\\\"create\\\":{\\\"name\\\":\\\"reviewer\\\",\\\"mode\\\":\\\"one_off\\\",\\\"prompt\\\":\\\"say hi\\\"}}}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"subagent\",\"input\":{\"command\":{\"create\":{\"name\":\"reviewer\",\"mode\":\"one_off\",\"prompt\":\"say hi\"}}}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a denial was reported back\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    // A subagent host only installs when the run has an open session
    // store (`subagent_host.rs`'s `try_install_subagent_host`), the same
    // requirement the dispatched-child-turn test above documents.
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(Arc::clone(&home));

    // A rule denying `subagent` outright, under `PermissionMode::Ask`:
    // the strictest mode where a decision is genuinely asked for, not
    // `Yolo`, which `RuleGate::evaluate` short-circuits before any rule
    // is even read. `subagent`'s target is `PermissionTarget::ToolName`
    // (`subagent.rs:740`), resolved to the tool's own name
    // (`trogonai_harness_permissions/src/target.rs`'s
    // `Plan::Ready(CallTarget::new(name))`), so a plain wildcard pattern
    // covers it the way a `web_fetch` rule needs a `domain:` pattern
    // instead. A real `initialize_session_stores` also needs
    // `configured_model` set, or it refuses the empty model before it
    // ever opens the store, so this starts from
    // `test_present_key_saved_startup` rather than the plainer
    // `test_present_key_startup` the `web_fetch` test uses.
    let load_startup_state: LoadStartupStateFn = Rc::new(|model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_saved_startup(model, steps);
        state.permission_mode = PermissionMode::Ask;
        state.permission_rules = PermissionRuleSet::new(vec![trogonai_harness_permissions::PermissionRule::new(
            "subagent",
            "*",
            trogonai_harness_contracts::PermissionAction::Deny,
        )]);
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));

    let provider = crate::ask::subagent_provider::AskSubagentProvider::<SharedScriptedTransport>::new();
    crate::ask::subagent_registry::register_native_subagent_tool(&mut deps.tool_registry, Arc::clone(&provider), false);
    deps.subagent_provider = Some(provider);

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "spawn a reviewer".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let raw_stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}\nstderr: {raw_stderr}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    // The turn keeps going after a denied call (`dispatch_one_call`
    // returns `SerialCall::Next`, not an error), so the model's
    // follow-up text, scripted only into the second reply, reaching
    // stdout is itself proof the denial was fed back rather than the
    // run aborting or a child turn actually running.
    assert!(
        document["output"]
            .as_str()
            .unwrap_or_default()
            .contains("a denial was reported back"),
        "the model's follow-up after the denial should reach the final JSON, got: {document}"
    );

    // Same gap the generic-tool-call denial test above closes, now asserted here for `subagent` specifically rather than assumed to carry over from the generic case: nothing about `settle_denied_call` (`trogonai_harness_agent::step_run`) reads the tool's name, so there is no reason to expect `subagent` to differ, but this is the test that would catch it if it someday does.
    assert_eq!(
        document["tool_calls"],
        serde_json::json!([{
            "name": "subagent",
            "status": "error",
        }]),
        "a denied subagent call must be recorded with status error and no error object, \
             since subagent is not shell; got: {document}"
    );
    // Parsed, not a substring check on the rendered text: see this
    // test's doc comment for why `.contains("\"error\"")` would be
    // wrong here specifically, since `"status":"error"` is present.
    assert!(
        document["tool_calls"][0].get("error").is_none(),
        "a denied subagent call's record must carry no error key at all, not merely an \
             error field a substring check happened not to match; got: {document}"
    );

    // The strongest proof the call never reached a real child turn: the
    // transport only ever saw the two replies the outer turn scripted
    // for itself, one for the model's `subagent` tool call and one for
    // its follow-up after the denial is fed back, hence exactly 2. A
    // child turn that ran despite the denial would have asked this same
    // transport for a third reply that was never queued, and
    // `ScriptedTransport::send` would have failed that turn with "the
    // script has no answer for this request" instead of reaching this
    // assertion at all.
    let sent = transport.sent();
    assert_eq!(
        sent.len(),
        2,
        "a denied subagent call must never reach a child turn, so only the outer turn's own \
             two requests should have hit the transport, got: {sent:?}"
    );
}

/// Empirical check requested alongside the `skill`/`subagent` fallback
/// finding: does a shipped, unconfigured `trogonai` (no rule, no grant, the
/// default `PermissionMode::Auto`) actually write a file to disk for a
/// `write_file` call the model asks for, the same way it currently
/// refuses `skill`/`subagent`? `write_file` declares a file mutation
/// (`Tool::file_mutation`), so dispatch asks `RuleGate::evaluate_file_mutation`
/// (`trogonai_harness_permissions/src/gate.rs`), which never reaches the generic
/// `ToolSpec.risk`-only `fallback` skill/subagent hit: it takes the
/// `decide_mutation` branch instead, which is a separate decision tree
/// keyed on `FileTargetPolicy` and has no dependence on `ToolRisk` or
/// `Tool::requires_approval()` at all. So a fallback fix threaded through
/// `requires_approval()` cannot silently affect this tool through the
/// same mechanism it fixes for `skill`/`subagent`; this test is here to
/// prove that empirically, not just from reading the gate, matching the
/// standard the `web_fetch` denial test above already sets: reach the
/// real dispatcher through a scripted model turn, not a hand-built call
/// through `ToolExecutor::execute` directly.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_write_file_call_with_no_rule_or_grant_does_not_reach_disk() {
    let model_turn = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"write_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"path\\\":\\\"note.txt\\\",\\\"content\\\":\\\"a headless write, unattended\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"write_file\",\"input\":{\"path\":\"note.txt\",\"content\":\"a headless write, unattended\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"the write call was settled\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(model_turn.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);
    let files = trogonai_harness_host::memory::MemoryFileSystem::new().with_directory("/w");
    deps.tool_registry = file_component_registry(&["write_file"], "/w", &files);
    let files_after = files.clone();
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        Arc::new(trogonai_harness_host::memory::FixedClock::new()) as Arc<dyn Clock>,
        Arc::new(files) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
        Arc::new(trogonai_harness_host::memory::OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
        Arc::new(trogonai_harness_host::secrets::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
        Arc::new(trogonai_harness_host::secrets::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
    )
    .build();

    // No `permission_rules` override and no `SessionGrants` seeded
    // anywhere in this fixture; this is the shipped, unconfigured
    // default: `test_present_key_startup`'s `PermissionMode::default()`
    // is `Auto`, the mode a real headless `trogonai` run ships with.
    deps.load_startup_state =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_startup(model, steps)));
    deps.initialize_session_stores = Rc::new(|ctx| {
        Box::pin(async move {
            let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                );
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                test_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences::new(
                    ModelId::new("r-model").expect("a model name"),
                ),
            );
            let writable = start_in_memory(&root, state, &ctx.log_options, &ctx.session_host()).await;
            *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writable);
            Ok(())
        })
    });

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run_with_deps(
        &["--json".to_owned(), "write a note".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}");

    assert_eq!(
        files_after.snapshot("/w/note.txt"),
        None,
        "a shipped, unconfigured trogonai must not write to disk without a rule or grant; \
             found on disk: {:?}\nfull stdout: {raw_stdout}",
        files_after.snapshot("/w/note.txt"),
    );
}

#[test]
fn a_closing_run_removes_the_snapshot_directory_it_had_to_invent() {
    let snapshots = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let (process, seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.files = Arc::new(
        trogonai_harness_host::memory::MemoryFileSystem::new()
            .with_bytes("/w/shot.png", crate::ask::test_fixtures::TINY_PNG),
    );
    deps.image_snapshot_private_dir = Some(snapshots.clone() as Arc<dyn trogonai_harness_host::PrivateDirHandle>);
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let options = RunOptions {
        offered_tools: offered_tools::OfferedTools::Every,
        provider_override: None,
        run_settings: trogonai_harness_config::settings_registry::RunSettings::default(),
        images: vec![ImageAttachment {
            id: 4,
            path: "/w/shot.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        }],
        ..run_options_for(deps, false, false)
    };

    run_prompt_internal("look at this", None, config_deps.config(&resolver), options, None).expect("the turn runs");

    let queued = seen.borrow_mut().take().expect("a prompt was queued");
    assert!(
        queued.images[0].snapshot_path.is_some(),
        "the image was snapshotted, so a directory was there to snapshot it into"
    );
    assert!(
        snapshots.names().is_empty(),
        "the closing run removed the directory it invented, leaving {:?}",
        snapshots.names()
    );
}

#[test]
fn a_closing_run_that_owes_no_replacement_leaves_the_session_as_it_opened() {
    let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    let (process, _seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_over(Arc::clone(&sessions), None);
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    run_prompt_internal(
        "what did that cost",
        None,
        config_deps.config(&resolver),
        run_options_for(deps, false, true),
        None,
    )
    .expect("the turn runs");

    assert_eq!(
        read_back_state(&sessions).updated_at,
        trogonai_harness_types::UnixMillis::new(0)
    );
}

#[test]
fn continue_recovery_without_a_writable_session_reports_recovery_session_unavailable() {
    let (process, _seen) = recording_process_queued_prompt();
    let deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let outcome = run_prompt_internal(
        "",
        None,
        config_deps.config(&resolver),
        run_options_for(deps, true, false),
        None,
    );

    let Err(error) = outcome else {
        panic!("no session is open for writing, so there is nothing to recover")
    };

    assert_eq!(error.to_string(), "RecoverySessionUnavailable");
}

#[test]
fn a_new_prompt_keeps_the_turn_a_crash_left_behind_in_history_and_in_the_log() {
    let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    let call_id = trogonai_harness_types::ToolCallId::new("call-crashed").expect("a call id");
    let mut left_behind = recovery_checkpoint_with("what was interrupted", Vec::new());
    left_behind.assistant_source = trogonai_harness_session::DurableBytes::new("half an ans");
    left_behind
        .execution
        .tool_steps
        .push(trogonai_harness_types::ToolExecutionStep::new(
            vec![trogonai_harness_types::ToolCall::local(
                call_id.clone(),
                trogonai_harness_types::ToolName::new("shell").expect("a tool name"),
                "{}".to_owned(),
            )],
            vec![trogonai_harness_types::PersistedToolResult::new(
                call_id.clone(),
                trogonai_harness_types::ToolName::new("shell").expect("a tool name"),
                trogonai_harness_types::PersistedToolStatus::Failure,
                trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT,
            )],
        ));
    let (process, seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_over(Arc::clone(&sessions), Some(left_behind));
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    run_prompt_internal(
        "are you done",
        None,
        config_deps.config(&resolver),
        run_options_for(deps, false, true),
        None,
    )
    .expect("the new prompt runs");

    let queued = seen.borrow_mut().take().expect("a prompt was queued");
    assert_eq!(queued.prompt, "are you done");
    assert!(queued.recovery.is_none());
    let [trogonai_harness_types::HistoryTurn::Interrupted(shown)] = queued.history.as_slice() else {
        panic!("the model is shown the interrupted turn: {:?}", queued.history);
    };
    assert_eq!(shown.user.text, "what was interrupted");
    assert!(shown.assistant.is_none(), "partly streamed text is not shown");
    assert_eq!(
        shown.execution.tool_steps[0]
            .result_for(&call_id)
            .expect("the call stays answered")
            .output,
        trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT
    );

    let saved = read_back_state(&sessions);
    assert!(saved.recovery_checkpoint.is_none());
    let [trogonai_harness_types::HistoryTurn::Interrupted(kept)] = saved.history.turns() else {
        panic!("the log keeps the interrupted turn: {:?}", saved.history.turns());
    };
    assert_eq!(kept.user.text, "what was interrupted");
}

struct NoFullDetail;

#[derive(Debug)]
struct LiveNoMigration;

#[async_trait::async_trait]
impl trogonai_harness_session::migration::MigrationSettings for LiveNoMigration {
    async fn for_workspace(
        &self,
        _workspace_root: &trogonai_harness_session::layout::WorkspaceRoot,
    ) -> trogonai_harness_session::DurableSessionPreferences {
        trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").expect("a model name"))
    }
}

impl FullDetailTranscript for NoFullDetail {
    fn append_full_detail_record(&self, _notice: trogonai_harness_types::SemanticNotice, _created_at_ms: i64) {}
}

/// The live turn an interactive worker hands the ask composer for
/// `queued`, over a writable session left holding `checkpoint`.
fn live_turn_holding(
    checkpoint: RecoveryCheckpoint,
    queued: &QueuedPrompt,
) -> (LiveTurnState, Arc<Mutex<SessionRuntime>>) {
    struct Entropic;
    impl Entropy for Entropic {
        fn fill(&self, bytes: &mut [u8]) {
            bytes.fill(5);
        }
    }
    let sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    let root = || {
        trogonai_harness_session::root::SessionsRoot::over(
            trogonai_harness_host::private_state::PrivateStore::new(Arc::clone(&sessions)),
            "/home/ada",
            trogonai_harness_session::log_markers::OpenMode::Writable,
        )
    };
    let mut state = trogonai_harness_session::DurableSessionState::new(
        test_session_id(),
        trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
        trogonai_harness_types::UnixMillis::new(0),
        trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").expect("a model name")),
    );
    state.recovery_checkpoint = Some(checkpoint);
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let timer = trogonai_harness_host::memory::FixedTimer::on(clock.clone());
    let clock_handle: Arc<dyn Clock> = Arc::new(clock.clone());
    let cancel = trogonai_harness_host::CancelToken::new();
    let tracer = Arc::new(trogonai_harness_host::Tracer::disabled());
    let writable = futures_executor::block_on(start_in_memory(
        &root(),
        state,
        &trogonai_harness_session::log::Options::default(),
        &trogonai_harness_session::writable::SessionHost {
            clock: &clock_handle,
            timer: &timer,
            entropy: &Entropic,
            cancel: &cancel,
            tracer: &tracer,
        },
    ));
    let store = trogonai_harness_session::store::SessionStore::new(
        root(),
        trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
        Arc::new(LiveNoMigration),
    );
    let mut worker = WorkerRuntime::new();
    worker
        .enqueue_prompt(queued.clone(), &tracer)
        .expect("the worker admits the prompt");
    let admitted = worker
        .try_take_next_prompt(&tracer)
        .expect("the worker starts the prompt");
    assert_eq!(admitted.turn_id, queued.turn_id);
    let journal = trogonai_harness_agent::compaction_trace::SessionTraceJournal::new(
        trogonai_harness_agent::diagnostics::SessionDiagnostics::new(),
    );
    let session = Arc::new(Mutex::new(SessionRuntime::new(8)));
    let live = LiveTurnState {
        capabilities: None,
        store,
        writable: Arc::new(Mutex::new(Some(writable))),
        session: Arc::clone(&session),
        change_tracker: crate::ask::run::TurnChangeTracker::unbound(Arc::new(futures_util::lock::Mutex::new(
            trogonai_harness_workspace::ChangeTracker::new(),
        ))),
        mcp: Arc::default(),
        mcp_leases: Arc::default(),
        mcp_availability: Arc::default(),
        transcript: Arc::new(NoFullDetail),
        write_output: Arc::new(|_| Ok(())),
        signals: trogonai_harness_agent::worker_runtime::TurnSignals::default(),
        cancel,
        tracer,
        permission_worker: Arc::new(Mutex::new(worker)),
        network_journal: journal.clone(),
        journal: journal.clone(),
        catalog_journal: journal,
        wake_ui: Arc::new(|| {}),
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            clock_handle,
            Arc::new(timer),
            trogonai_harness_permissions::command_effect::TargetOs::Linux,
        )),
        restore_composer_if_empty: None,
        publish_finished_prompt: Arc::new(|_| Ok(())),
    };
    (live, session)
}

fn queued_live(prompt: &str, turn: u64) -> QueuedPrompt {
    let mut queued = QueuedPrompt::new(
        prompt,
        PromptRoute {
            model: ModelId::new("r-model").expect("a model name"),
            authorization: trogonai_harness_types::Credential::new("key")
                .expect("a static credential")
                .into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: PermissionMode::Auto,
        },
    );
    queued.turn_id = trogonai_harness_types::TurnId::new(turn);
    queued
}

fn run_live(queued: &QueuedPrompt, checkpoint: RecoveryCheckpoint) -> QueuedPrompt {
    let (live, _session) = live_turn_holding(checkpoint, queued);
    let (process, seen) = recording_process_queued_prompt();
    let deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let mut options = live_run_options(queued, deps);
    options.output_mode = OutputMode::Quiet;
    run_prompt_internal_with_live_state(
        &queued.prompt,
        Some(queued.permission.mode),
        config_deps.config(&resolver),
        options,
        None,
        Some(live),
    )
    .expect("the live turn runs");
    seen.borrow_mut().take().expect("a prompt was queued")
}

#[test]
fn a_new_interactive_prompt_keeps_the_interrupted_turn_its_checkpoint_left_behind() {
    let left_behind = recovery_checkpoint_with("what was interrupted", Vec::new());
    let ran = run_live(&queued_live("are you done", 1), left_behind);

    assert_eq!(ran.prompt, "are you done");
    assert!(ran.recovery.is_none());
    let [trogonai_harness_types::HistoryTurn::Interrupted(kept)] = ran.history.as_slice() else {
        panic!("the model is shown the interrupted turn: {:?}", ran.history);
    };
    assert_eq!(kept.user.text, "what was interrupted");
}

#[test]
fn an_interactive_recovery_continues_its_checkpoint_instead_of_superseding_it() {
    let checkpoint = recovery_checkpoint_with("what was interrupted", Vec::new());
    let mut queued = queued_live("what was interrupted", checkpoint.turn_id.get());
    queued.recovery = Some(QueuedRecovery {
        checkpoint: checkpoint.clone(),
        source_already_presented: true,
    });

    let ran = run_live(&queued, checkpoint);

    assert!(
        ran.recovery.is_some(),
        "the turn resumes the checkpoint it was queued for"
    );
    assert!(
        ran.history.is_empty(),
        "the turn being continued is not also recorded as superseded: {:?}",
        ran.history
    );
}

#[test]
fn an_interactive_recovery_does_not_show_again_the_reply_its_resume_already_drew() {
    let checkpoint = recovery_checkpoint_with("what was interrupted", Vec::new());
    let mut queued = queued_live("what was interrupted", checkpoint.turn_id.get());
    queued.recovery = Some(QueuedRecovery {
        checkpoint: checkpoint.clone(),
        source_already_presented: true,
    });

    let ran = run_live(&queued, checkpoint);

    assert!(
        ran.recovery
            .expect("the turn resumes the checkpoint it was queued for")
            .source_already_presented,
        "the resumed session already drew the partial reply"
    );
}

#[test]
fn continue_recovery_without_a_pending_checkpoint_reports_no_pending_recovery() {
    let (process, _seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    let outcome = run_prompt_internal(
        "",
        None,
        config_deps.config(&resolver),
        run_options_for(deps, true, true),
        None,
    );

    let Err(error) = outcome else {
        panic!("the open session kept no checkpoint")
    };

    assert_eq!(error.to_string(), "NoPendingRecovery");
}

#[test]
fn continue_recovery_queues_the_checkpoints_own_prompt_images_and_turn_id() {
    let (process, seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.files = Arc::new(
        trogonai_harness_host::memory::MemoryFileSystem::new()
            .with_bytes("/w/shot.png", crate::ask::test_fixtures::TINY_PNG),
    );
    deps.image_snapshot_private_dir = Some(
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        ),
    );
    let image = ImageAttachment {
        id: 4,
        path: "/w/shot.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    };
    deps.initialize_session_stores =
        test_session_stores_holding(Some(recovery_checkpoint_with("what was interrupted", vec![image])));
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    run_prompt_internal(
        "",
        None,
        config_deps.config(&resolver),
        run_options_for(deps, true, true),
        None,
    )
    .expect("the checkpoint is resumed");

    let queued = seen.borrow_mut().take().expect("a prompt was queued");
    assert_eq!(queued.prompt, "what was interrupted");
    assert_eq!(queued.images.len(), 1);
    assert_eq!(queued.images[0].id, 4);
    assert_eq!(queued.turn_id.get(), 7);
    assert!(queued.recovery.is_some());
    assert!(!queued.recovery.expect("checked above").source_already_presented);
}

#[test]
fn a_process_override_model_outlives_the_model_a_restored_session_carried() {
    let (process, seen) = recording_process_queued_prompt();
    let load_startup_state: LoadStartupStateFn = Rc::new(|_default_model, step_limit, _run| {
        let mut startup = crate::ask::test_fixtures::test_present_key_startup("override-model", step_limit);
        startup.model_source = ConfigSource::ProcessOverride;
        Ok(startup)
    });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps(load_startup_state, process);
    deps.initialize_session_stores = Rc::new(|ctx| {
        ctx.model = "model-the-session-remembered".to_owned();
        Box::pin(std::future::ready(Ok(())))
    });
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    run_prompt_internal(
        "carry on",
        None,
        config_deps.config(&resolver),
        run_options_for(deps, false, true),
        None,
    )
    .expect("an ordinary saved headless turn");

    let queued = seen.borrow_mut().take().expect("a prompt was queued");
    assert_eq!(queued.route.model.as_str(), "override-model");
}

#[test]
fn a_queued_prompt_carries_the_root_user_context_for_its_own_text() {
    let (process, seen) = recording_process_queued_prompt();
    let deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    run_prompt_internal(
        "find the leak",
        None,
        config_deps.config(&resolver),
        run_options_for(deps, false, false),
        None,
    )
    .expect("an ordinary headless turn");

    let queued = seen.borrow_mut().take().expect("a prompt was queued");
    let context = queued
        .root_user_intent_context
        .expect("the classifier is given what the person asked for");
    assert_eq!(context.current_request(), "find the leak");
}

#[test]
fn output_mode_selection_preserves_machine_output_precedence() {
    assert_eq!(OutputMode::Json, select_output_mode(true, true, true, true));
    assert_eq!(OutputMode::Quiet, select_output_mode(true, false, true, false));
    assert_eq!(OutputMode::Raw, select_output_mode(false, false, false, true));
    assert_eq!(OutputMode::Terminal, select_output_mode(false, false, true, false));
    assert_eq!(
        OutputMode::TerminalNoColor,
        select_output_mode(false, false, true, true)
    );
}

#[test]
fn elicitation_capabilities_require_a_full_terminal_pair() {
    assert_eq!(
        McpElicitationCapabilities::default(),
        ask_elicitation_capabilities(OutputMode::Terminal, false, true)
    );
    assert_eq!(
        McpElicitationCapabilities::default(),
        ask_elicitation_capabilities(OutputMode::Terminal, true, false)
    );
    assert_eq!(
        McpElicitationCapabilities::default(),
        ask_elicitation_capabilities(OutputMode::Raw, true, true)
    );
    assert_eq!(
        McpElicitationCapabilities { form: true, url: true },
        ask_elicitation_capabilities(OutputMode::Terminal, true, true)
    );
}

#[test]
fn resolved_cancellation_reads_the_worker_flag_when_the_process_poll_is_not_installed() {
    let _serialized = headless_interrupt::lock_process_signal_state();
    assert!(resolve_cancel_requested(false, true));
    assert!(!resolve_cancel_requested(false, false));
}

#[test]
fn resolved_cancellation_ignores_the_worker_flag_when_the_process_poll_is_installed() {
    let _serialized = headless_interrupt::lock_process_signal_state();
    assert!(!resolve_cancel_requested(true, true));
}

#[test]
fn headless_cancellation_is_ok_when_the_poll_was_not_installed() {
    assert!(check_headless_cancellation(false).is_ok());
}

#[test]
fn headless_cancellation_is_ok_absent_a_caught_signal() {
    let _serialized = headless_interrupt::lock_process_signal_state();
    assert!(check_headless_cancellation(true).is_ok());
}

#[test]
fn ask_usage_writes_the_usage_line_to_stderr() {
    let captured: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&captured);
    let write_stderr: WriteFn = Arc::new(move |text: &str| {
        sink.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_str(text);
        Ok(())
    });

    write_ask_usage(&write_stderr, "ask [options] <prompt>").expect("write_stderr never fails here");

    assert_eq!(
        "usage: trogonai-agent ask [options] <prompt>\n",
        captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str()
    );
}

#[test]
fn yolo_warning_wraps_the_text_in_color_only_on_a_color_capable_terminal() {
    let captured: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&captured);
    let write_stderr: WriteFn = Arc::new(move |text: &str| {
        sink.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_str(text);
        Ok(())
    });
    let persist: PersistYoloAcknowledgmentFn = Rc::new(|| {
        Box::pin(async { CommitAttempt::Answered(trogonai_harness_config::settings_store::CommitOutcome::Unchanged) })
    });

    futures_executor::block_on(emit_headless_yolo_warning(true, true, &write_stderr, &persist))
        .expect("write_stderr never fails here");

    assert_eq!(
        format!("\x1b[38;5;252m{YOLO_WARNING}\x1b[0m\n"),
        captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str()
    );
}

#[test]
fn yolo_warning_omits_color_codes_off_a_terminal_or_without_color() {
    for (color_enabled, stderr_is_tty) in [(false, true), (true, false)] {
        let captured: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&captured);
        let write_stderr: WriteFn = Arc::new(move |text: &str| {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_str(text);
            Ok(())
        });
        let persist: PersistYoloAcknowledgmentFn = Rc::new(|| {
            Box::pin(async {
                CommitAttempt::Answered(trogonai_harness_config::settings_store::CommitOutcome::Unchanged)
            })
        });

        futures_executor::block_on(emit_headless_yolo_warning(
            color_enabled,
            stderr_is_tty,
            &write_stderr,
            &persist,
        ))
        .expect("write_stderr never fails here");

        assert_eq!(
            format!("{YOLO_WARNING}\n"),
            captured
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        );
    }
}

#[test]
fn a_failed_acknowledgment_reports_the_store_error_after_the_warning() {
    let captured: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&captured);
    let write_stderr: WriteFn = Arc::new(move |text: &str| {
        sink.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_str(text);
        Ok(())
    });
    let persist: PersistYoloAcknowledgmentFn = Rc::new(|| {
        Box::pin(async {
            CommitAttempt::Failed(CommitFailure {
                error: StoreError::LockBusy,
                cleanup: LegacyCleanup::default(),
            })
        })
    });

    futures_executor::block_on(emit_headless_yolo_warning(false, false, &write_stderr, &persist))
        .expect("write_stderr never fails here");

    assert_eq!(
        format!(
            "{YOLO_WARNING}\ntrogonai-agent ask: failed to save YOLO acknowledgment: {}\n",
            StoreError::LockBusy
        ),
        captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_str()
    );
}

#[test]
fn ask_error_notice_maps_image_and_credential_failures() {
    assert_eq!(
        ask_error_notice("ImagePreparationFailed"),
        Some(IMAGE_PREPARATION_FAILED_NOTICE)
    );
    assert_eq!(
        ask_error_notice("ModelImageCapabilityUnavailable"),
        Some(MODEL_IMAGE_CAPABILITY_UNAVAILABLE_NOTICE)
    );
    assert_eq!(ask_error_notice("Cancelled"), None);
    assert_eq!(ask_error_notice("TimedOut"), None);
}

#[test]
fn cli_permission_prompt_allowed_respects_interactive_input_policy() {
    struct Case {
        output_mode: OutputMode,
        prompt_permissions: bool,
        stdin_is_tty: bool,
        expected: bool,
    }

    let cases = [
        Case {
            output_mode: OutputMode::Raw,
            prompt_permissions: false,
            stdin_is_tty: false,
            expected: true,
        },
        Case {
            output_mode: OutputMode::Terminal,
            prompt_permissions: false,
            stdin_is_tty: false,
            expected: true,
        },
        Case {
            output_mode: OutputMode::TerminalNoColor,
            prompt_permissions: false,
            stdin_is_tty: false,
            expected: true,
        },
        Case {
            output_mode: OutputMode::Json,
            prompt_permissions: false,
            stdin_is_tty: true,
            expected: false,
        },
        Case {
            output_mode: OutputMode::Quiet,
            prompt_permissions: false,
            stdin_is_tty: true,
            expected: false,
        },
        Case {
            output_mode: OutputMode::Json,
            prompt_permissions: true,
            stdin_is_tty: false,
            expected: false,
        },
        Case {
            output_mode: OutputMode::Quiet,
            prompt_permissions: true,
            stdin_is_tty: false,
            expected: false,
        },
        Case {
            output_mode: OutputMode::Json,
            prompt_permissions: true,
            stdin_is_tty: true,
            expected: true,
        },
        Case {
            output_mode: OutputMode::Quiet,
            prompt_permissions: true,
            stdin_is_tty: true,
            expected: true,
        },
    ];

    for case in cases {
        assert_eq!(
            cli_permission_prompt_allowed(case.output_mode, case.prompt_permissions, case.stdin_is_tty),
            case.expected
        );
    }
}

#[test]
fn optional_credential_field_equal_treats_absent_fields_as_equal() {
    assert!(optional_credential_field_equal(None, None));
    assert!(optional_credential_field_equal(Some("same"), Some("same")));
    assert!(!optional_credential_field_equal(Some("left"), Some("right")));
    assert!(!optional_credential_field_equal(Some("only-left"), None));
}
mod cancellation_acceptance_tests;

fn run_refused(arguments: &[&str]) -> (u8, String, String) {
    run_refused_with_stdin(arguments, StdinSource::default())
}

fn run_refused_with_stdin(arguments: &[&str], stdin_source: StdinSource) -> (u8, String, String) {
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    deps.stdin_source = stdin_source;
    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let arguments: Vec<String> = arguments.iter().map(|argument| (*argument).to_owned()).collect();

    let code =
        run_with_deps(&arguments, config_deps.config(&resolver), deps).expect("the arguments are refused, not the run");

    let stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    (code, stdout, stderr)
}

#[test]
fn a_usage_error_names_the_flag_before_the_usage_line() {
    let (code, _stdout, stderr) = run_refused(&["--max-duration", "abc", "hi"]);

    assert_eq!(code, AskExit::Usage.code());
    assert!(
        stderr.starts_with(
            "trogonai-agent ask: --max-duration: expected a whole number of seconds above 0, got \"abc\"\nusage: "
        ),
        "{stderr}"
    );
}

#[test]
fn an_image_flag_with_no_path_says_so_instead_of_missing_prompt() {
    let (code, _stdout, stderr) = run_refused(&["--image"]);

    assert_eq!(code, AskExit::Usage.code());
    assert!(
        stderr.starts_with("trogonai-agent ask: --image needs a path\nusage: "),
        "{stderr}"
    );
}

#[test]
fn a_json_run_keeps_the_error_names_it_reported_before() {
    for (arguments, error) in [
        (&["--json", "--image"][..], "MissingPrompt"),
        (&["--json", "--timeout"][..], "MissingPrompt"),
        (&["--json", "--bogus", "hi"][..], "InvalidAskArgs"),
        (&["--json", "--auto", "--yolo", "hi"][..], "InvalidAskArgs"),
    ] {
        let (code, stdout, _stderr) = run_refused(arguments);

        assert_eq!(code, AskExit::Usage.code(), "{arguments:?}");
        let document: serde_json::Value = serde_json::from_str(stdout.trim()).expect("the run wrote one JSON object");
        assert_eq!(document["error"], error, "{arguments:?}");
    }
}

/// The JSON error document a run with empty stdin wrote to stdout when its arguments were
/// refused, checking nothing went to stderr.
fn refused_json_error(arguments: &[&str]) -> serde_json::Value {
    let (code, stdout, stderr) = run_refused_with_stdin(arguments, StdinSource::Bytes(Vec::new()));

    assert_eq!(code, AskExit::Usage.code(), "{arguments:?}");
    assert_eq!(stderr, "", "{arguments:?}");
    let document: serde_json::Value = serde_json::from_str(stdout.trim()).expect("the run wrote one JSON object");
    document
}

#[test]
fn a_json_run_reports_a_missing_prompt_as_json_when_a_flag_value_is_dashdash() {
    let document = refused_json_error(&["--system", "--", "--json"]);

    assert_eq!(document["error"], "MissingPrompt");
}

#[test]
fn a_json_run_reports_no_save_with_resume_as_json_when_a_flag_value_is_dashdash() {
    let document = refused_json_error(&["--system", "--", "--json", "--no-save", "--resume", "last", "x"]);

    assert_eq!(document["error"], "InvalidAskArgs");
}

#[test]
fn a_json_run_reports_a_refused_flag_as_json_when_a_flag_value_is_dashdash() {
    let document = refused_json_error(&["--system", "--", "--json", "--bogus"]);

    assert_eq!(document["error"], "InvalidAskArgs");
}

/// What one run writes to stderr when its only tool call opens a "Reading note.txt" row,
/// drawn by the same provisional-row code a streamed `read_file` call goes through.
fn stderr_of_a_reading_row(output_mode: OutputMode, stderr_is_tty: bool, color_enabled: bool) -> String {
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(|ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async move {
                let tool_name = trogonai_harness_types::ToolName::new("read_file").expect("a tool name");
                trogonai_harness_agent::tool_presentation::ProvisionalToolStatuses::new()
                    .publish(
                        ctx,
                        &trogonai_harness_host::Tracer::disabled(),
                        trogonai_harness_types::TurnId::new(1),
                        trogonai_harness_agent::tool_presentation::ProvisionalRow {
                            tool_id: "q-call",
                            tool_name: &tool_name,
                            activity_kind: trogonai_harness_types::lifecycle::ToolActivityKind::Read,
                            action_label: "Reading",
                            label_value: Some("note.txt"),
                        },
                    )
                    .expect("the row is published");
                Ok(())
            }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = test_session_stores_holding(None);
    let (write_stderr, stderr) = capturing_write();
    deps.write_stderr = write_stderr;
    deps.stderr_is_tty = Rc::new(move || stderr_is_tty);
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let options = RunOptions {
        output_mode,
        color_enabled,
        ..run_options_for(deps, false, false)
    };

    run_prompt_internal("read note.txt", None, config_deps.config(&resolver), options, None).expect("the turn runs");

    stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

#[test]
fn tool_progress_on_a_redirected_stderr_carries_no_ansi_sequences() {
    for output_mode in [OutputMode::Raw, OutputMode::Terminal] {
        let stderr = stderr_of_a_reading_row(output_mode, false, true);

        assert!(
            stderr.contains("● Reading note.txt"),
            "{output_mode:?} stderr: {stderr:?}"
        );
        assert!(!stderr.contains('\x1b'), "{output_mode:?} stderr: {stderr:?}");
    }
}

#[test]
fn tool_progress_with_no_color_on_a_terminal_stderr_carries_no_ansi_sequences() {
    for output_mode in [OutputMode::Raw, OutputMode::TerminalNoColor] {
        let stderr = stderr_of_a_reading_row(output_mode, true, false);

        assert!(
            stderr.contains("● Reading note.txt"),
            "{output_mode:?} stderr: {stderr:?}"
        );
        assert!(!stderr.contains('\x1b'), "{output_mode:?} stderr: {stderr:?}");
    }
}

#[test]
fn tool_progress_on_a_colour_terminal_stderr_keeps_its_styling() {
    let stderr = stderr_of_a_reading_row(OutputMode::Terminal, true, true);

    assert!(stderr.contains("● Reading\x1b[0m"), "stderr: {stderr:?}");
}

#[test]
fn a_turn_the_tracer_numbers_is_the_process_s_alone() {
    let tracer = trogonai_harness_host::trace::Tracer::disabled();

    let first = super::turn_of_ask(None, None, &tracer).expect("a turn");
    let second = super::turn_of_ask(None, None, &tracer).expect("a turn");

    assert_eq!(first.source(), trogonai_harness_types::TurnSource::Process);
    assert_eq!(second.source(), trogonai_harness_types::TurnSource::Process);
    assert_ne!(first.id(), second.id(), "the counter moves within a run");
}

#[test]
fn a_recovery_checkpoint_s_turn_is_durable_and_keeps_its_number() {
    let tracer = trogonai_harness_host::trace::Tracer::disabled();

    let turn = super::turn_of_ask(None, Some(trogonai_harness_types::TurnId::new(7)), &tracer).expect("a turn");

    assert_eq!(
        (turn.id(), turn.source()),
        (
            trogonai_harness_types::TurnId::new(7),
            trogonai_harness_types::TurnSource::Durable
        )
    );
    assert_eq!(
        tracer.next_turn().get(),
        1,
        "a recovery turn does not spend a number from the counter"
    );
}

#[test]
fn an_admitted_worker_turn_is_durable_and_wins_over_a_matching_checkpoint() {
    let tracer = trogonai_harness_host::trace::Tracer::disabled();

    let turn = super::turn_of_ask(
        Some(trogonai_harness_types::TurnId::new(3)),
        Some(trogonai_harness_types::TurnId::new(3)),
        &tracer,
    )
    .expect("a turn");
    let alone = super::turn_of_ask(Some(trogonai_harness_types::TurnId::new(3)), None, &tracer).expect("a turn");

    assert_eq!(
        (turn.id(), turn.source()),
        (
            trogonai_harness_types::TurnId::new(3),
            trogonai_harness_types::TurnSource::Durable
        )
    );
    assert_eq!(
        (alone.id(), alone.source()),
        (
            trogonai_harness_types::TurnId::new(3),
            trogonai_harness_types::TurnSource::Durable
        )
    );
}

#[test]
fn a_checkpoint_that_names_another_turn_than_the_admitted_one_is_refused() {
    let tracer = trogonai_harness_host::trace::Tracer::disabled();

    let refused = super::turn_of_ask(
        Some(trogonai_harness_types::TurnId::new(3)),
        Some(trogonai_harness_types::TurnId::new(4)),
        &tracer,
    );

    assert!(refused.is_err());
}

/// What a fresh profile has made and synced by the time its first prompt reaches the provider.
#[derive(Debug, PartialEq, Eq)]
struct StartupFootprint {
    dir_syncs: u32,
    session_entries: Vec<String>,
}

/// Runs `trogonai ask hello` against an empty in-memory profile and reads the profile at the point
/// the turn is handed to the model, which is the first moment a provider request could be sent.
fn startup_footprint_of_a_fresh_profile() -> StartupFootprint {
    let home = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let seen: Rc<RefCell<Option<StartupFootprint>>> = Rc::new(RefCell::new(None));
    let recorder = Rc::clone(&seen);
    let watched = Arc::clone(&home);
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(move |_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            let sessions = watched
                .dir(trogonai_harness_types::Profile::DIR_NAME)
                .and_then(|profile| profile.dir(trogonai_harness_types::Profile::SESSIONS_DIR))
                .expect("the profile's sessions directory");
            let session = sessions
                .names()
                .into_iter()
                .filter_map(|name| sessions.dir(&name))
                .find(|dir| dir.names().iter().any(|name| name == "session.json"))
                .expect("the session the turn belongs to");
            *recorder.borrow_mut() = Some(StartupFootprint {
                dir_syncs: watched.faults().dir_syncs(),
                session_entries: session.names(),
            });
            Box::pin(std::future::ready(Ok(())))
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.load_startup_state =
        Rc::new(|model, steps, _run| Ok(crate::ask::test_fixtures::test_present_key_saved_startup(model, steps)));
    deps.home_dir = Some(home);
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));
    let (write_stdout, _stdout) = capturing_write();
    let (write_stderr, _stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();

    run_with_deps(&["hello".to_owned()], config_deps.config(&resolver), deps).expect("the run finishes");

    seen.borrow_mut().take().expect("the turn was handed to the model")
}

#[test]
fn a_fresh_profile_makes_no_side_state_before_the_first_provider_request() {
    let footprint = startup_footprint_of_a_fresh_profile();

    assert_eq!(
        footprint.session_entries,
        [
            "component-publication-instance.json",
            "events.jsonl",
            "permissions.json",
            "recovery.json",
            "session.json",
            "session.lock",
        ],
        "no artifacts/ or subagent/ before something writes there"
    );
    assert_eq!(
        footprint.dir_syncs, 9,
        "one sync per directory entry the start has to make durable, none for directories nothing has written to yet"
    );
}
