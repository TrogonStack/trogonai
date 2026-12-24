//! Unit tests for the `surface::run` module.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_config::diagnostics::{ConfigDiagnosticCause, ConfigLayer};
use trogonai_harness_host::memory::MemorySecretStore;
use trogonai_harness_host::secrets::SecretError;
use trogonai_harness_session::resume::WritableResumeError;
use trogonai_harness_session::{
    InvalidSessionListLimitError, ReadError, SessionListPage, SessionMigrationResult, SessionMigrationStatus,
    SessionRecoveryResult,
};
use trogonai_harness_tools::github::{Published, Workflow};
use trogonai_harness_types::{ConversationLanguage, SessionId};

use super::super::parse::SessionRecoveryFailure;
use super::super::support::SessionDetailLookupError;
use super::*;
use trogonai_harness_contracts::PermissionMode;

/// The built-in top-level command catalog, for tests that need one but
/// have no reason to build a custom registry.
fn catalog() -> TopLevelRegistry {
    trogonai_harness_commands::TOP_LEVEL_REGISTRY
}

/// A `SecretStore` whose `store_interactive` always succeeds, and whose
/// every other method panics if reached: on the success path
/// `run_paste_setup` never falls through to `store` or to the masked key
/// reader.
struct StoreInteractiveSucceeds;

#[async_trait]
impl SecretStore for StoreInteractiveSucceeds {
    fn backend_label(&self) -> &str {
        "succeeds"
    }

    async fn load(&self, _key: &str) -> Result<Option<String>, SecretError> {
        unreachable!("not exercised by this test")
    }

    async fn store(&self, _key: &str, _value: &str) -> Result<(), SecretError> {
        unreachable!("not exercised by this test")
    }

    async fn delete(&self, _key: &str) -> Result<(), SecretError> {
        unreachable!("not exercised by this test")
    }

    async fn store_interactive(&self, _key: &str) -> Result<bool, SecretError> {
        Ok(true)
    }
}

/// A `RunDeps` whose `write_stdout` records into `sink`, and whose every
/// other field panics if reached. Good enough for the writers that only
/// touch `write_stdout`/`write_stderr`; a test that needs a loader or the
/// masked key reader replaces that one field.
/// The `process` counterpart of the panicking closures below: the writers
/// [`recording_deps`] serves never reach a subprocess.
struct UnreachableProcess;

#[async_trait]
impl trogonai_harness_host::ProcessSpawn for UnreachableProcess {
    async fn run(
        &self,
        _command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        unreachable!("these writers never spawn a process")
    }
}

/// Answers each command with the next scripted reply, for the
/// `github_workflow_prompt` tests. `trogonai_harness_tools::github::scripted::Scripted`
/// exists already but is `pub(crate)` to `trogonai-harness-tools` and unreachable from
/// here, so this is its own minimal double. `ProcessSpawn` requires
/// `Send + Sync`, so the queue is behind a `Mutex` rather than a
/// `RefCell`.
struct ScriptedProcess {
    replies: std::sync::Mutex<
        std::collections::VecDeque<Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError>>,
    >,
}

impl ScriptedProcess {
    pub fn new(
        replies: Vec<Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError>>,
    ) -> Self {
        Self {
            replies: std::sync::Mutex::new(replies.into()),
        }
    }

    fn wrote(stdout: &str) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        Ok(trogonai_harness_host::ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::ExitStatus::Code(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }
}

#[async_trait]
impl trogonai_harness_host::ProcessSpawn for ScriptedProcess {
    async fn run(
        &self,
        _command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        self.replies
            .lock()
            .expect("a test lock is never poisoned")
            .pop_front()
            .unwrap_or_else(|| {
                Err(trogonai_harness_host::ProcessError::SpawnFailed(
                    "the script ran out".to_owned(),
                ))
            })
    }
}

fn recording_deps(sink: Rc<RefCell<Vec<String>>>) -> RunDeps {
    let stdout_sink = sink;
    let stderr_sink = Rc::clone(&stdout_sink);
    RunDeps {
        process: Arc::new(UnreachableProcess),
        write_stdout: Rc::new(move |text| {
            stdout_sink.borrow_mut().push(text.to_owned());
            Ok(())
        }),
        write_stderr: Rc::new(move |text| {
            stderr_sink.borrow_mut().push(text.to_owned());
            Ok(())
        }),
        load_startup_state: Rc::new(|_, _| unreachable!("not exercised by this test")),
        load_catalog_startup_state: Rc::new(|_, _| unreachable!("not exercised by this test")),
        load_startup_state_without_credentials: Rc::new(|_, _| unreachable!("not exercised by this test")),
        load_startup_status: Rc::new(|_, _| unreachable!("not exercised by this test")),
        getenv: Rc::new(|_| unreachable!("not exercised by this test")),
        read_masked_key: Rc::new(|_| unreachable!("not exercised by this test")),
        setup_terminal_available: Rc::new(|| unreachable!("not exercised by this test")),
        run_login: Rc::new(|_provider| unreachable!("not exercised by this test")),
        run_logout: Rc::new(|_provider| unreachable!("not exercised by this test")),
        run_teams: Rc::new(|| unreachable!("not exercised by this test")),
        run_provider: Rc::new(|_provider, _model| unreachable!("not exercised by this test")),
        run_acp_server: Rc::new(|_, _| unreachable!("not exercised by this test")),
        execute_workspace_command: Rc::new(|_, _| unreachable!("not exercised by this test")),
        collect_doctor: Rc::new(|_, _, _| unreachable!("not exercised by this test")),
        lint_guidance: Rc::new(|_| unreachable!("not exercised by this test")),
        usage_host: Rc::new(|_| unreachable!("not exercised by this test")),
        set_user_preferences: Rc::new(|_| unreachable!("not exercised by this test")),
        run_upgrade: Rc::new(|_| unreachable!("not exercised by this test")),
        run_replay: Rc::new(|_| unreachable!("not exercised by this test")),
        realpath_cwd: Rc::new(|| unreachable!("not exercised by this test")),
        load_latest_session_summary: Rc::new(|_| unreachable!("not exercised by this test")),
        load_session_detail: Rc::new(|_, _| unreachable!("not exercised by this test")),
        recover_session: Rc::new(|_, _| unreachable!("not exercised by this test")),
        migrate_session: Rc::new(|_, _, _| unreachable!("not exercised by this test")),
        list_sessions_page: Rc::new(|_, _, _, _| unreachable!("not exercised by this test")),
        run_ask: Rc::new(|_, _, _, _| unreachable!("not exercised by this test")),
    }
}

#[test]
fn write_stdout_hands_its_text_straight_to_the_run_deps_seam() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    write_stdout(&deps, "hello").expect("the fake sink never fails");

    assert_eq!(*sink.borrow(), vec!["hello".to_owned()]);
}

#[test]
fn write_stderr_hands_its_text_straight_to_the_run_deps_seam() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    write_stderr(&deps, "oh no").expect("the fake sink never fails");

    assert_eq!(*sink.borrow(), vec!["oh no".to_owned()]);
}

#[test]
fn write_json_line_appends_exactly_one_newline_after_the_rendered_json() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    write_json_line(&deps, r#"{"ok":true}"#).expect("the fake sink never fails");

    assert_eq!(sink.borrow().concat(), "{\"ok\":true}\n".to_owned());
}

#[test]
fn writing_real_stdout_and_stderr_does_not_fail_against_a_captured_stream() {
    write_real_stdout("").expect("an empty write to stdout cannot fail");
    write_real_stderr("").expect("an empty write to stderr cannot fail");
}

#[test]
fn a_masked_key_read_under_a_non_terminal_stdin_reports_not_a_terminal() {
    // The test harness's own stdin is never a terminal, so this pins the
    // guard `readMaskedKeyDefault` shares with `setupTerminalAvailableDefault`
    // without needing a real tty.
    let mut written = String::new();
    let mut write_mask = |text: &str| -> io::Result<()> {
        written.push_str(text);
        Ok(())
    };
    let result = read_masked_key_default(&mut write_mask);
    assert_eq!(result, Err(MaskedKeyError::NotATerminal));
    assert!(written.is_empty());
}

fn run_no_config_if_requested(
    args: &[String],
    version: &str,
    command_catalog: TopLevelRegistry,
    deps: &RunDeps,
) -> bool {
    if args.len() != 1 || !command_catalog.matches(&args[0], TopLevelKind::Help) {
        return false;
    }
    write_top_level_help(deps, command_catalog, version, TopLevelHelpDestination::Stdout).is_ok()
}

#[test]
fn run_no_config_if_requested_handles_help_without_config() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    assert!(run_no_config_if_requested(
        &["help".to_owned()],
        "0.0.0",
        catalog(),
        &deps,
    ));
    assert!(sink.borrow().concat().starts_with("TrogonAI Agent v0.0.0\n"));
    assert!(!run_no_config_if_requested(
        &["status".to_owned()],
        "0.0.0",
        catalog(),
        &deps,
    ));
}

#[test]
fn dispatch_help_writes_the_top_level_help_to_stdout_and_reports_success() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = dispatch_help(&deps, catalog(), "1.2.3");

    assert!(matches!(result, RunResult::HandledSuccess));
    assert_eq!(sink.borrow().concat(), render_top_level_help(catalog(), None, "1.2.3"));
}

#[test]
fn dispatch_login_with_arguments_reports_the_usage_line_and_fails() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = dispatch_login(&deps, &["extra".to_owned()]);

    assert!(matches!(result, RunResult::HandledFailure));
    assert_eq!(
        *sink.borrow(),
        vec!["usage: trogonai-agent login [vercel|codex|grok]\n".to_owned()]
    );
}

#[test]
fn dispatch_login_with_no_arguments_delegates_to_run_login() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.run_login = Rc::new(|_provider| RunResult::HandledSuccess);

    let result = dispatch_login(&deps, &[]);

    assert!(matches!(result, RunResult::HandledSuccess));
}

#[test]
fn dispatch_provider_with_wrong_argument_count_reports_usage_and_fails() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = dispatch_provider(&deps, &[]);

    assert!(matches!(result, RunResult::HandledFailure));
    assert_eq!(
        *sink.borrow(),
        vec!["usage: trogonai-agent provider <name> [<model>]\n".to_owned()]
    );
}

#[test]
fn dispatch_provider_rejects_unknown_routes() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = dispatch_provider(&deps, &["local/host".to_owned()]);

    assert!(matches!(result, RunResult::HandledFailure));
    assert_eq!(
        *sink.borrow(),
        vec!["trogonai-agent provider: expected gateway, codex, grok, or a configured name\n".to_owned(),]
    );
}

#[test]
fn dispatch_provider_delegates_to_run_provider() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.run_provider = Rc::new(|provider, model| {
        assert_eq!(provider, ProviderId::Grok);
        assert_eq!(model, None);
        RunResult::HandledSuccess
    });

    let result = dispatch_provider(&deps, &["grok".to_owned()]);

    assert!(matches!(result, RunResult::HandledSuccess));
}

#[test]
fn a_model_named_with_a_configured_provider_is_passed_on() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.run_provider = Rc::new(|provider, model| {
        assert!(matches!(provider, ProviderId::Configured(_)));
        assert_eq!(model.as_deref(), Some("kimi-k3"));
        RunResult::HandledSuccess
    });

    let result = dispatch_provider(&deps, &["opencode-go".to_owned(), "kimi-k3".to_owned()]);

    assert!(matches!(result, RunResult::HandledSuccess));
}

#[test]
fn a_model_named_with_a_sign_in_route_is_refused() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = dispatch_provider(&deps, &["codex".to_owned(), "gpt-5".to_owned()]);

    assert!(matches!(result, RunResult::HandledFailure));
    assert_eq!(
        *sink.borrow(),
        vec!["trogonai-agent provider: a model can be named only for a configured provider\n".to_owned(),]
    );
}

#[test]
fn dispatch_logout_with_arguments_reports_the_usage_line_and_fails() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = dispatch_logout(&deps, &["extra".to_owned()]);

    assert!(matches!(result, RunResult::HandledFailure));
    assert_eq!(
        *sink.borrow(),
        vec!["usage: trogonai-agent logout [vercel|codex|grok]\n".to_owned()]
    );
}

#[test]
fn dispatch_logout_with_no_arguments_delegates_to_run_logout() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.run_logout = Rc::new(|_provider| RunResult::HandledSuccess);

    let result = dispatch_logout(&deps, &[]);

    assert!(matches!(result, RunResult::HandledSuccess));
}

#[test]
fn dispatch_login_and_logout_route_vercel_codex_and_grok() {
    for (command, slug, expected) in [
        ("login", "vercel", Some(ProviderId::Gateway)),
        ("login", "codex", Some(ProviderId::Codex)),
        ("login", "grok", Some(ProviderId::Grok)),
        ("logout", "vercel", Some(ProviderId::Gateway)),
        ("logout", "codex", Some(ProviderId::Codex)),
        ("logout", "grok", Some(ProviderId::Grok)),
    ] {
        let sink = Rc::new(RefCell::new(Vec::new()));
        let mut deps = recording_deps(Rc::clone(&sink));
        let seen = Rc::new(RefCell::new(None::<Option<ProviderId>>));
        let login_capture = Rc::clone(&seen);
        let logout_capture = Rc::clone(&seen);
        deps.run_login = Rc::new(move |provider| {
            *login_capture.borrow_mut() = Some(provider);
            RunResult::HandledSuccess
        });
        deps.run_logout = Rc::new(move |provider| {
            *logout_capture.borrow_mut() = Some(provider);
            RunResult::HandledSuccess
        });
        let rest = vec![slug.to_owned()];
        let result = if command == "login" {
            dispatch_login(&deps, &rest)
        } else {
            dispatch_logout(&deps, &rest)
        };
        assert!(matches!(result, RunResult::HandledSuccess), "{command} {slug}");
        assert_eq!(seen.borrow().expect("provider routed"), expected);
    }
}

#[test]
fn dispatch_teams_with_arguments_reports_the_usage_line_and_fails() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = dispatch_teams(&deps, &["extra".to_owned()]);

    assert!(matches!(result, RunResult::HandledFailure));
    assert_eq!(*sink.borrow(), vec!["usage: trogonai-agent teams\n".to_owned()]);
}

#[test]
fn dispatch_teams_with_no_arguments_delegates_to_run_teams() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.run_teams = Rc::new(|| RunResult::HandledSuccess);

    let result = dispatch_teams(&deps, &[]);

    assert!(matches!(result, RunResult::HandledSuccess));
}

#[test]
fn dispatch_acp_with_malformed_arguments_writes_a_bare_usage_line() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = dispatch_acp(&deps, &["--model".to_owned()], LaunchModifiers::default());

    assert!(matches!(result, RunResult::HandledFailure));
    assert_eq!(
        *sink.borrow(),
        vec!["usage: trogonai-agent acp [--model <id>] [--log-file <path>]\n".to_owned()]
    );
}

#[test]
fn dispatch_acp_with_valid_arguments_calls_run_acp_server_with_the_parsed_options() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    let seen = Rc::new(RefCell::new(None));
    let seen_clone = Rc::clone(&seen);
    deps.run_acp_server = Rc::new(move |options, modifiers| {
        *seen_clone.borrow_mut() = Some((options, modifiers));
        RunResult::HandledSuccess
    });
    let modifiers = LaunchModifiers {
        saved_directories_suppressed: true,
        ..LaunchModifiers::default()
    };

    let result = dispatch_acp(&deps, &["--model".to_owned(), "gpt".to_owned()], modifiers.clone());

    assert!(matches!(result, RunResult::HandledSuccess));
    let (options, seen_modifiers) = seen.borrow_mut().take().expect("run_acp_server was called");
    assert_eq!(options.model.as_deref(), Some("gpt"));
    assert_eq!(seen_modifiers, modifiers);
}

#[test]
fn dispatch_setup_with_arguments_writes_the_setup_usage_line() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let store = MemorySecretStore::new();

    let result = dispatch_setup(
        &deps,
        catalog(),
        &store,
        "default-model",
        MaxAgentSteps::Unbounded,
        &["one".to_owned(), "two".to_owned()],
    );

    assert!(matches!(result, RunResult::HandledFailure));
    assert_eq!(
        sink.borrow().concat(),
        format!(
            "usage: trogonai-agent {}\n",
            catalog().usage(TopLevelKind::Setup).unwrap_or_default()
        )
    );
}

#[test]
fn dispatch_setup_with_no_arguments_reports_success_when_paste_setup_succeeds() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.setup_terminal_available = Rc::new(|| true);
    let store = StoreInteractiveSucceeds;

    let result = dispatch_setup(&deps, catalog(), &store, "default-model", MaxAgentSteps::Unbounded, &[]);

    assert!(matches!(result, RunResult::HandledSuccess));
}

#[test]
fn dispatch_setup_with_no_arguments_reports_failure_when_paste_setup_fails() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let store = MemorySecretStore::new().disabled();

    let result = dispatch_setup(&deps, catalog(), &store, "default-model", MaxAgentSteps::Unbounded, &[]);

    assert!(matches!(result, RunResult::HandledFailure));
}

#[test]
fn dispatch_unknown_writes_the_unknown_command_message_then_help_to_stderr_and_fails() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = dispatch_unknown(&deps, catalog(), "1.2.3", "frobnicate");

    assert!(matches!(result, RunResult::HandledFailure));
    assert_eq!(
        sink.borrow().concat(),
        format!(
            "trogonai-agent: unknown subcommand: frobnicate\n\n{}",
            render_top_level_help(catalog(), None, "1.2.3")
        )
    );
}

#[test]
fn write_config_diagnostics_skips_diagnostics_that_do_not_report_at_startup() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let diagnostics = vec![ConfigDiagnostic::new(
        ConfigLayer::User,
        ConfigDiagnosticCause::LegacyWorkspacePreferences,
    )];

    write_config_diagnostics(&deps, &diagnostics).expect("the fake sink never fails");

    assert!(sink.borrow().is_empty());
}

#[test]
fn write_config_diagnostics_writes_a_line_per_reporting_diagnostic_with_its_metadata() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let diagnostics = vec![
        ConfigDiagnostic::new(ConfigLayer::User, ConfigDiagnosticCause::MalformedSettings),
        ConfigDiagnostic::new(ConfigLayer::Project, ConfigDiagnosticCause::InvalidModelId).about_key("model"),
    ];

    write_config_diagnostics(&deps, &diagnostics).expect("the fake sink never fails");

    assert_eq!(
        sink.borrow().concat(),
        "trogonai-agent: config user: malformed_settings\ntrogonai-agent: config project: invalid_model_id; key=model\n"
    );
}

#[test]
fn run_paste_setup_with_a_disabled_store_reports_failure_without_touching_the_terminal() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let store = MemorySecretStore::new().disabled();

    let saved = run_paste_setup(&deps, &store);

    assert!(!saved);
    assert_eq!(
        *sink.borrow(),
        vec!["trogonai-agent setup: stored API keys are disabled by TROGONAI_AGENT_DISABLE_KEYCHAIN\n".to_owned()]
    );
}

#[test]
fn run_paste_setup_with_no_terminal_available_reports_failure() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.setup_terminal_available = Rc::new(|| false);
    let store = MemorySecretStore::new();

    let saved = run_paste_setup(&deps, &store);

    assert!(!saved);
    assert_eq!(
        *sink.borrow(),
        vec!["trogonai-agent setup: an interactive terminal is required to paste an API key\n".to_owned()]
    );
}

#[test]
fn run_paste_setup_when_store_interactive_succeeds_reports_success_without_the_masked_reader() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.setup_terminal_available = Rc::new(|| true);
    let store = StoreInteractiveSucceeds;

    let saved = run_paste_setup(&deps, &store);

    assert!(saved);
    assert_eq!(
        *sink.borrow(),
        vec![
            "Paste AI Gateway API key (input hidden): ".to_owned(),
            "Saved API key to succeeds.\n".to_owned(),
        ]
    );
}

#[test]
fn run_paste_setup_when_store_interactive_declines_falls_through_to_the_masked_reader() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.setup_terminal_available = Rc::new(|| true);
    deps.read_masked_key = Rc::new(|_| Ok("sk-secret".to_owned()));
    let store = MemorySecretStore::new();

    let saved = run_paste_setup(&deps, &store);

    assert!(saved);
    assert_eq!(store.get(Profile::API_KEY_FILE).as_deref(), Some("sk-secret"));
    assert_eq!(
        *sink.borrow(),
        vec![
            "Paste AI Gateway API key (input hidden): ".to_owned(),
            "\n".to_owned(),
            "Saved API key to memory.\n".to_owned(),
        ]
    );
}

fn provider_setup_deps(sink: &Rc<RefCell<Vec<String>>>) -> RunDeps {
    let mut deps = recording_deps(Rc::clone(sink));
    let errors = Rc::clone(sink);
    deps.write_stderr = Rc::new(move |text| {
        errors.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.setup_terminal_available = Rc::new(|| true);
    deps.read_masked_key = Rc::new(|_| Ok("sk-ant-secret".to_owned()));
    deps.load_startup_state_without_credentials =
        Rc::new(crate::surface::test_config::stub_load_startup_state_without_credentials);
    deps
}

#[test]
fn setup_with_a_provider_name_saves_the_key_under_that_providers_own_name() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = provider_setup_deps(&sink);
    let store = MemorySecretStore::new();

    let result = dispatch_setup(
        &deps,
        catalog(),
        &store,
        "default-model",
        MaxAgentSteps::Unbounded,
        &["anthropic".to_owned()],
    );

    assert_eq!(result, RunResult::HandledSuccess);
    assert_eq!(store.get("api-key-anthropic").as_deref(), Some("sk-ant-secret"));
    assert_eq!(
        store.get(Profile::API_KEY_FILE),
        None,
        "the gateway key is a different key"
    );
    assert!(
        sink.borrow()
            .iter()
            .any(|line| line == "Paste API key for anthropic (input hidden): ")
    );
}

#[test]
fn setup_for_a_provider_that_does_not_exist_saves_nothing_and_says_so() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = provider_setup_deps(&sink);
    let store = MemorySecretStore::new();

    let result = dispatch_setup(
        &deps,
        catalog(),
        &store,
        "default-model",
        MaxAgentSteps::Unbounded,
        &["nowhere".to_owned()],
    );

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(store.get("api-key-nowhere"), None);
    assert!(
        sink.borrow()
            .iter()
            .any(|line| line.contains("nowhere is not a provider that takes a saved key"))
    );
}

/// A minimal `StartupState`, good enough for the dispatch tests that
/// only read a handful of its fields. Mirrors the equivalent private
/// fixture in `trogonai_harness_agent/src/startup_state.rs`, which is not exported.
fn startup_state_stub() -> trogonai_harness_agent::startup_state::StartupState {
    trogonai_harness_agent::startup_state::StartupState {
        saved_models: trogonai_harness_config::ModelPreferences::new(),
        service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
        workspace_root: trogonai_harness_workspace::root::WorkspaceRoot::new("/work").expect("a workspace root"),
        workspace_access: trogonai_harness_workspace::access::WorkspaceAccess::empty(false),
        credential: None,
        credential_onboarding_skipped: false,
        session_titles: true,
        stored_key_status: trogonai_harness_auth::credentials::StoredKeyReadStatus::default(),
        active_provider: trogonai_harness_types::ProviderId::Gateway,
        configured_providers: trogonai_harness_config::Registry::default(),
        selected_model: String::new(),
        configured_model: String::new(),
        model_source: trogonai_harness_config::layers::ConfigSource::default(),
        permission_mode: trogonai_harness_contracts::PermissionMode::default(),
        review_backend: trogonai_harness_config::ReviewBackend::GatewayChat(
            trogonai_harness_types::ModelId::new(trogonai_harness_config::DEFAULT_REVIEW_MODEL).unwrap(),
        ),
        yolo_acknowledged: false,
        permission_rules: trogonai_harness_permissions::rule::PermissionRuleSet::default(),
        permission_rules_unreadable: false,
        agent_step_limit: MaxAgentSteps::Unbounded,
        subagent_step_limit: Default::default(),
        turn_tokens: Default::default(),
        running_subagent_limit: Default::default(),
        session_tokens: Default::default(),
        subagent_worktrees: true,
        project_notes: false,
        session_history: false,
        notes_review: false,
        prompt_cache_keepalive: false,
        max_tool_result_bytes: trogonai_harness_tooling::limits::OutputLimit::DEFAULT,
        context_limits: trogonai_harness_config::context_limits::Limits::default(),
        context_enabled: true,
        fast_mode: false,
        provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
        slash_menu_categories: true,
        collapse_tool_calls: false,
        auto_upgrade: true,
        update_channel: Channel::default(),
        startup_scrollback: true,
        prompt_history_enabled: true,
        prompt_history_store_allowed: true,
        config_diagnostics: Vec::new(),
        effort: trogonai_harness_types::config::ReasoningEffort::default(),
        first_call_tool_choice: trogonai_harness_contracts::provider::ToolChoice::default(),
        statusline_context: false,
        statusline_session: false,
        statusline_workspace: false,
        statusline_plan: false,
        notification_turn_end: false,
        notification_attention_required: false,
        notification_max: false,
        theme: None,
        theme_monitor_enabled: false,
        skill_symlink_authorities: trogonai_harness_skills::SymlinkAuthorities::default(),
        language_servers: None,
        language_server_timings: Default::default(),
    }
}

/// A `RunDeps` whose loader seams answer with `startup_state_stub()`, and
/// whose every other field panics if reached.
fn deps_with_startup(sink: Rc<RefCell<Vec<String>>>, stdout_sink: Rc<RefCell<Vec<String>>>) -> RunDeps {
    let mut deps = recording_deps(stdout_sink);
    deps.write_stderr = Rc::new(move |text| {
        sink.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.load_startup_state = Rc::new(|_, _| Ok(startup_state_stub()));
    deps.load_catalog_startup_state = Rc::new(|_, _| Ok(startup_state_stub()));
    deps
}

/// A minimal `StartupStatus`, good enough for the `dispatch_status`
/// tests that only read a handful of its fields.
fn startup_status_stub() -> StartupStatus {
    StartupStatus {
        workspace_root: trogonai_harness_workspace::root::WorkspaceRoot::new("/work").expect("a workspace root"),
        provider: trogonai_harness_types::provider::ProviderId::Gateway,
        selected_model: String::new(),
        model_origin: trogonai_harness_output::ModelOrigin::Default,
        effort: trogonai_harness_types::ReasoningEffort::Auto,
        auth: trogonai_harness_auth::status::AuthStatus::new(),
        permission_mode: trogonai_harness_contracts::PermissionMode::default(),
        agent_step_limit: MaxAgentSteps::Unbounded,
        update_channel: Channel::default(),
        config_diagnostics: Vec::new(),
    }
}

/// A `RunDeps` whose `load_startup_status` seam answers with
/// `startup_status_stub()`, and whose every other field panics if
/// reached.
fn deps_with_startup_status(sink: Rc<RefCell<Vec<String>>>, stdout_sink: Rc<RefCell<Vec<String>>>) -> RunDeps {
    let mut deps = recording_deps(stdout_sink);
    deps.write_stderr = Rc::new(move |text| {
        sink.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.load_startup_status = Rc::new(|_, _| Ok(startup_status_stub()));
    deps.getenv = Rc::new(|_| None);
    deps
}

/// A `RunDeps` whose `load_startup_state_without_credentials` seam
/// answers with `startup_state_stub()`, and whose every other field
/// panics if reached.
fn deps_with_startup_without_credentials(
    sink: Rc<RefCell<Vec<String>>>,
    stdout_sink: Rc<RefCell<Vec<String>>>,
) -> RunDeps {
    let mut deps = recording_deps(stdout_sink);
    deps.write_stderr = Rc::new(move |text| {
        sink.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.load_startup_state_without_credentials =
        Rc::new(crate::surface::test_config::stub_load_startup_state_without_credentials);
    deps
}

/// A `ProfileConfigInspector` that always answers with `diagnostic`.
struct FixedProfileConfigInspector {
    diagnostic: ProfileConfigDiagnostic,
}

#[async_trait]
impl ProfileConfigInspector for FixedProfileConfigInspector {
    async fn inspect(&self, _home: Option<&str>) -> ProfileConfigDiagnostic {
        self.diagnostic.clone()
    }
}

#[test]
fn dispatch_status_discovers_shipped_modes_locally_before_any_session() {
    let modes = trogonai_harness_tooling::builtin_mode_set(trogonai_harness_tooling::ReadOnlyTools::none());
    for (permission, current) in [
        (PermissionMode::Auto, "auto"),
        (PermissionMode::Ask, "ask"),
        (PermissionMode::Yolo, "full-access"),
    ] {
        for arguments in [vec![], vec!["--json".to_owned()]] {
            let stdout = Rc::new(RefCell::new(Vec::new()));
            let stderr = Rc::new(RefCell::new(Vec::new()));
            let mut deps = deps_with_startup_status(Rc::clone(&stderr), Rc::clone(&stdout));
            deps.load_startup_status = Rc::new(move |_, _| {
                let mut startup = startup_status_stub();
                startup.permission_mode = permission;
                Ok(startup)
            });
            let inspector = FixedProfileConfigInspector {
                diagnostic: ProfileConfigDiagnostic::Clear,
            };
            assert_eq!(
                dispatch_status(
                    &deps,
                    catalog(),
                    "default-model",
                    MaxAgentSteps::Unbounded,
                    Channel::Stable,
                    "revision",
                    &inspector,
                    &modes,
                    &arguments
                ),
                RunResult::HandledSuccess
            );
            assert!(stderr.borrow().is_empty());
            let output = stdout.borrow().concat();
            if arguments.is_empty() {
                assert!(output.contains(&format!("[status] mode={current}\n")));
                assert_eq!(output.matches("[status] mode_option=").count(), 3);
            } else {
                let document: serde_json::Value = serde_json::from_str(&output).unwrap();
                assert_eq!(document["mode"], current);
                assert_eq!(
                    document["modes"],
                    trogonai_harness_acp::wire::v1::modes(&trogonai_harness_acp::sessions::mode_summaries(&modes))
                );
                assert_eq!(document["permission_mode"], permission.label());
                assert_eq!(document["effort"], "auto");
                assert_eq!(output.lines().count(), 1);
            }
        }
    }
}

#[test]
fn dispatch_status_refuses_an_unrepresented_permission_without_claiming_a_mode() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_startup_status(Rc::clone(&stderr), Rc::clone(&stdout));
    let modes = trogonai_harness_tooling::Modes::new(
        trogonai_harness_types::ModeId::new("ask").unwrap(),
        trogonai_harness_tooling::ReadOnlyTools::none(),
        [trogonai_harness_tooling::Mode::new(
            trogonai_harness_types::ModeId::new("ask").unwrap(),
            "Ask",
        )],
    );
    let inspector = FixedProfileConfigInspector {
        diagnostic: ProfileConfigDiagnostic::Clear,
    };
    assert_eq!(
        dispatch_status(
            &deps,
            catalog(),
            "default-model",
            MaxAgentSteps::Unbounded,
            Channel::Stable,
            "revision",
            &inspector,
            &modes,
            &[]
        ),
        RunResult::HandledFailure
    );
    assert!(stdout.borrow().is_empty());
    assert_eq!(
        stderr.borrow().concat(),
        "trogonai-agent: No registered mode matches startup permission Auto\n"
    );
}

#[test]
fn dispatch_status_reports_auto_effort_locally_in_text_and_one_json_line() {
    for arguments in [vec![], vec!["--json".to_owned()]] {
        let stdout = Rc::new(RefCell::new(Vec::new()));
        let stderr = Rc::new(RefCell::new(Vec::new()));
        let deps = deps_with_startup_status(Rc::clone(&stderr), Rc::clone(&stdout));
        let inspector = FixedProfileConfigInspector {
            diagnostic: ProfileConfigDiagnostic::Clear,
        };

        assert_eq!(
            dispatch_status(
                &deps,
                catalog(),
                "default-model",
                MaxAgentSteps::Unbounded,
                Channel::Stable,
                "revision",
                &inspector,
                &trogonai_harness_tooling::Modes::default(),
                &arguments,
            ),
            RunResult::HandledSuccess
        );
        assert!(stderr.borrow().is_empty());
        let output = stdout.borrow().concat();
        assert!(output.ends_with('\n'));
        assert!(!output.ends_with("\n\n"));
        if arguments.is_empty() {
            assert!(output.contains("[status] effort=auto\n"), "{output}");
        } else {
            assert_eq!(output.lines().count(), 1);
            let document: serde_json::Value = serde_json::from_str(&output).unwrap();
            assert_eq!(document["effort"], "auto");
        }
    }
}

#[test]
fn dispatch_status_preserves_named_effort_and_settings_diagnostics() {
    for arguments in [vec![], vec!["--json".to_owned()]] {
        let stdout = Rc::new(RefCell::new(Vec::new()));
        let stderr = Rc::new(RefCell::new(Vec::new()));
        let mut deps = deps_with_startup_status(Rc::clone(&stderr), Rc::clone(&stdout));
        deps.load_startup_status = Rc::new(|_, _| {
            let mut startup = startup_status_stub();
            startup.effort = "xhigh".parse().unwrap();
            startup.config_diagnostics.push(ConfigDiagnostic::new(
                trogonai_harness_config::ConfigLayer::User,
                trogonai_harness_config::ConfigDiagnosticCause::MalformedSettings,
            ));
            Ok(startup)
        });
        let inspector = FixedProfileConfigInspector {
            diagnostic: ProfileConfigDiagnostic::Clear,
        };
        assert_eq!(
            dispatch_status(
                &deps,
                catalog(),
                "default-model",
                MaxAgentSteps::Unbounded,
                Channel::Stable,
                "revision",
                &inspector,
                &trogonai_harness_tooling::Modes::default(),
                &arguments,
            ),
            RunResult::HandledSuccess
        );
        assert_eq!(
            stderr.borrow().concat(),
            "trogonai-agent: config user: malformed_settings\n"
        );
        let output = stdout.borrow().concat();
        if arguments.is_empty() {
            assert!(output.contains("[status] effort=xhigh\n"));
        } else {
            let document: serde_json::Value = serde_json::from_str(&output).unwrap();
            assert_eq!(document["effort"], "xhigh");
            assert_eq!(output.lines().count(), 1);
            assert!(output.ends_with('\n'));
            assert!(!output.ends_with("\n\n"));
        }
    }
}

#[test]
fn dispatch_status_with_no_arguments_renders_the_startup_snapshot() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_startup_status(Rc::clone(&stderr), Rc::clone(&stdout));
    let inspector = FixedProfileConfigInspector {
        diagnostic: ProfileConfigDiagnostic::Clear,
    };

    let result = dispatch_status(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        Channel::default(),
        "revision",
        &inspector,
        &trogonai_harness_tooling::Modes::default(),
        &[],
    );

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_status_when_the_startup_load_fails_reports_the_error_to_stderr() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_startup_status(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.load_startup_status = Rc::new(|_, _| {
        Err(trogonai_harness_agent::startup_state::StartupStateError::Paths(
            trogonai_harness_config::PathsError::InvalidWorkspaceRoot,
        ))
    });
    let inspector = FixedProfileConfigInspector {
        diagnostic: ProfileConfigDiagnostic::Clear,
    };

    let result = dispatch_status(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        Channel::default(),
        "revision",
        &inspector,
        &trogonai_harness_tooling::Modes::default(),
        &[],
    );

    assert_eq!(result, RunResult::HandledFailure);
    assert!(stdout.borrow().is_empty());
    assert_eq!(
        *stderr.borrow(),
        vec!["trogonai-agent: the workspace root is empty\n".to_owned()]
    );
}

#[test]
fn dispatch_permissions_with_no_arguments_renders_the_startup_snapshot() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_startup_without_credentials(Rc::clone(&stderr), Rc::clone(&stdout));

    let result = dispatch_permissions(&deps, catalog(), "default-model", MaxAgentSteps::Unbounded, &[]);

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_permissions_when_the_startup_load_fails_reports_the_error_to_stderr() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_startup_without_credentials(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.load_startup_state_without_credentials = Rc::new(|_, _| {
        Err(trogonai_harness_agent::startup_state::StartupStateError::Paths(
            trogonai_harness_config::PathsError::InvalidWorkspaceRoot,
        ))
    });

    let result = dispatch_permissions(&deps, catalog(), "default-model", MaxAgentSteps::Unbounded, &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert!(stdout.borrow().is_empty());
    assert_eq!(
        *stderr.borrow(),
        vec!["trogonai-agent: the workspace root is empty\n".to_owned()]
    );
}

/// A `CatalogSource` that always answers with `result`.
struct FixedCatalogSource {
    result: Result<Vec<trogonai_harness_gateway::CatalogEntry>, trogonai_harness_gateway::CatalogFailureError>,
}

#[async_trait]
impl CatalogSource for FixedCatalogSource {
    async fn fetch(
        &self,
        _request: &trogonai_harness_gateway::CatalogRequest<'_>,
    ) -> Result<Vec<trogonai_harness_gateway::CatalogEntry>, trogonai_harness_gateway::CatalogFailureError> {
        self.result.clone()
    }
}

/// A `CreditsSource` that always answers with `report`.
struct FixedCreditsSource {
    report: trogonai_harness_gateway::CreditsReport,
}

#[async_trait]
impl CreditsSource for FixedCreditsSource {
    async fn look_up(
        &self,
        _request: &trogonai_harness_gateway::CreditsRequest<'_>,
    ) -> trogonai_harness_gateway::CreditsReport {
        self.report.clone()
    }
}

#[test]
fn dispatch_models_with_no_arguments_renders_the_loaded_catalog() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_startup(Rc::clone(&stderr), Rc::clone(&stdout));
    // `models` reads the selected route to decide whose models to list.
    deps.load_startup_state_without_credentials =
        Rc::new(crate::surface::test_config::stub_load_startup_state_without_credentials);
    let source = FixedCatalogSource { result: Ok(Vec::new()) };
    let clock = trogonai_harness_host::memory::FixedClock::new();

    let result = dispatch_models(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        "https://gateway.example/models",
        &source,
        &|_, _| unreachable!("the gateway route asks its own catalog"),
        &clock,
        &[],
    );

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_models_on_the_gateway_never_resolves_a_provider_credential() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_startup(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.load_startup_state_without_credentials =
        Rc::new(crate::surface::test_config::stub_load_startup_state_without_credentials);
    deps.load_startup_state = Rc::new(|_, _| unreachable!("the gateway catalog reads a stored credential only"));
    let source = FixedCatalogSource { result: Ok(Vec::new()) };
    let clock = trogonai_harness_host::memory::FixedClock::new();

    let result = dispatch_models(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        "https://gateway.example/models",
        &source,
        &|_, _| unreachable!("the gateway route asks its own catalog"),
        &clock,
        &[],
    );

    assert_eq!(result, RunResult::HandledSuccess);
}

#[test]
fn dispatch_models_when_the_catalog_fails_reports_failure_to_stderr() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_startup(Rc::clone(&stderr), Rc::clone(&stdout));
    // `models` reads the selected route to decide whose models to list.
    deps.load_startup_state_without_credentials =
        Rc::new(crate::surface::test_config::stub_load_startup_state_without_credentials);
    let source = FixedCatalogSource {
        result: Err(trogonai_harness_gateway::CatalogFailureError::new(
            trogonai_harness_gateway::FailureCategory::Transport,
        )),
    };
    let clock = trogonai_harness_host::memory::FixedClock::new();

    let result = dispatch_models(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        "https://gateway.example/models",
        &source,
        &|_, _| unreachable!("the gateway route asks its own catalog"),
        &clock,
        &[],
    );

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(stdout.borrow().len(), 0);
    assert!(
        stderr
            .borrow()
            .concat()
            .starts_with("trogonai-agent models: could not list models:")
    );
}

#[test]
fn dispatch_credits_with_no_arguments_renders_the_reported_credits() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_startup(Rc::clone(&stderr), Rc::clone(&stdout));
    let source = FixedCreditsSource {
        report: trogonai_harness_gateway::CreditsReport::Reported {
            balance: Some("10".to_owned()),
            used: Some("2".to_owned()),
            plan: Some("pro".to_owned()),
            raw_json: None,
        },
    };
    let clock = trogonai_harness_host::memory::FixedClock::new();

    let result = dispatch_credits(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        &source,
        &clock,
        &[],
    );

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_credits_when_the_gateway_fails_reports_failure_to_stderr() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_startup(Rc::clone(&stderr), Rc::clone(&stdout));
    let source = FixedCreditsSource {
        report: trogonai_harness_gateway::CreditsReport::Failed("gateway unreachable".to_owned()),
    };
    let clock = trogonai_harness_host::memory::FixedClock::new();

    let result = dispatch_credits(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        &source,
        &clock,
        &[],
    );

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(stdout.borrow().len(), 0);
    assert_eq!(
        stderr.borrow().concat(),
        "[credits] error: gateway unreachable\n".to_owned()
    );
}

/// A minimal `crate::doctor::Snapshot`, good enough for the
/// `dispatch_doctor` tests that only read a handful of its fields.
fn doctor_snapshot_stub() -> crate::doctor::Snapshot {
    crate::doctor::Snapshot {
        workspace_root: std::path::PathBuf::from("/work"),
        model: "default-model".to_owned(),
        auth: trogonai_harness_auth::status::AuthStatus::new(),
        permission_mode: trogonai_harness_contracts::PermissionMode::default(),
        agent_step_limit: 10,
        checks: vec![trogonai_harness_output::doctor::Check::new(
            "workspace",
            trogonai_harness_output::doctor::CheckStatus::Ok,
            "using workspace /work",
        )],
    }
}

/// A `RunDeps` whose `collect_doctor` seam answers with
/// `doctor_snapshot_stub()`, and whose every other field panics if
/// reached.
fn deps_with_collect_doctor(sink: Rc<RefCell<Vec<String>>>, stdout_sink: Rc<RefCell<Vec<String>>>) -> RunDeps {
    let mut deps = recording_deps(stdout_sink);
    deps.write_stderr = Rc::new(move |text| {
        sink.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.getenv = Rc::new(|_| None);
    deps.collect_doctor = Rc::new(|_, _, _| doctor_snapshot_stub());
    deps
}

#[test]
fn dispatch_doctor_with_no_arguments_renders_the_collected_snapshot() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_collect_doctor(Rc::clone(&stderr), Rc::clone(&stdout));
    let inspector = FixedProfileConfigInspector {
        diagnostic: ProfileConfigDiagnostic::Clear,
    };

    let result = dispatch_doctor(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        &inspector,
        &[],
    );

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_doctor_with_invalid_arguments_reports_usage() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_collect_doctor(Rc::clone(&stderr), Rc::clone(&stdout));
    let inspector = FixedProfileConfigInspector {
        diagnostic: ProfileConfigDiagnostic::Clear,
    };

    let result = dispatch_doctor(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        &inspector,
        &["--bogus".to_owned()],
    );

    assert_eq!(result, RunResult::HandledFailure);
    assert!(!stderr.borrow().is_empty());
}

/// A `RunDeps` whose `lint_guidance` seam records the paths it was asked
/// about and answers with `report`.
fn deps_with_lint(
    stdout: Rc<RefCell<Vec<String>>>,
    asked: Rc<RefCell<Vec<String>>>,
    report: trogonai_harness_guidance::Report,
) -> RunDeps {
    let mut deps = recording_deps(stdout);
    deps.lint_guidance = Rc::new(move |paths| {
        asked.borrow_mut().extend(paths.iter().cloned());
        Ok(report.clone())
    });
    deps
}

fn broken_link_report() -> trogonai_harness_guidance::Report {
    let documents = [trogonai_harness_guidance::Document::new(
        "AGENTS.md",
        trogonai_harness_guidance::DocumentKind::Instructions,
        "[gone](gone.md)\n",
    )];
    let mut facts = trogonai_harness_guidance::WorkspaceFacts::default();
    facts.missing.insert("gone.md".into());
    trogonai_harness_guidance::lint(&documents, &facts, trogonai_harness_guidance::Options::default())
}

#[test]
fn lint_with_nothing_to_report_succeeds_and_prints_the_summary() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let asked = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_lint(
        Rc::clone(&stdout),
        Rc::clone(&asked),
        trogonai_harness_guidance::Report::default(),
    );

    assert_eq!(dispatch_lint(&deps, catalog(), &[]), RunResult::HandledSuccess);
    assert!(asked.borrow().is_empty());
    assert!(
        stdout
            .borrow()
            .concat()
            .contains("0 files checked: 0 errors, 0 warnings.")
    );
}

#[test]
fn lint_fails_when_a_finding_is_an_error_and_names_where_it_is() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let asked = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_lint(Rc::clone(&stdout), Rc::clone(&asked), broken_link_report());

    let result = dispatch_lint(&deps, catalog(), &["AGENTS.md".to_owned()]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(*asked.borrow(), ["AGENTS.md"]);
    assert!(
        stdout
            .borrow()
            .concat()
            .starts_with("AGENTS.md:1:8: error[broken-link]:")
    );
}

#[test]
fn lint_json_is_one_line_with_the_findings() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let asked = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_lint(Rc::clone(&stdout), asked, broken_link_report());

    dispatch_lint(&deps, catalog(), &["--json".to_owned()]);

    let out = stdout.borrow().concat();
    let value: serde_json::Value = serde_json::from_str(out.trim_end()).expect("one JSON document");
    assert_eq!(value["errors"], 1);
    assert_eq!(value["findings"][0]["code"], "broken-link");
    assert_eq!(out.matches('\n').count(), 1);
}

#[test]
fn lint_with_an_unknown_flag_reports_usage_and_runs_nothing() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&stdout));
    deps.lint_guidance = Rc::new(|_| unreachable!("a bad flag runs no lint"));

    assert_eq!(
        dispatch_lint(&deps, catalog(), &["--bogus".to_owned()]),
        RunResult::HandledFailure
    );
    assert!(stdout.borrow().concat().contains("usage: trogonai-agent lint"));
}

const GROK_BILLING: &str = concat!(
    r#"{"config":{"creditUsagePercent":42.5,"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":"2026-10-15T00:00:00Z"},"#,
    r#""productUsage":[{"product":"PRODUCT_GROK_BUILD","usagePercent":61.2}],"prepaidBalance":{"val":1250},"onDemandCap":{"val":10000},"onDemandUsed":{}}}"#
);
const GROK_SETTINGS: &str = r#"{"subscription_tier_display":"SuperGrok","on_demand_enabled":true}"#;

pub fn usage_host(transport: Arc<dyn trogonai_harness_host::HttpTransport>) -> trogonai_harness_usage::dashboard::Host {
    let home = trogonai_harness_host::private_state::memory::MemoryPrivateDir::new();
    home.put_dir(
        trogonai_harness_types::profile::Profile::DIR_NAME,
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let clock = trogonai_harness_host::memory::FixedClock::new();
    trogonai_harness_usage::dashboard::Host {
        transport,
        clock: Arc::new(clock.clone()),
        timer: Arc::new(trogonai_harness_host::memory::FixedTimer::on(clock)),
        home: Some(trogonai_harness_host::PrivateStore::new(home)),
        origins: trogonai_harness_usage::fetch::Origins::production(),
        local: None,
    }
}

fn grok_sign_in() -> trogonai_harness_auth::credentials::SelectedCredential {
    let mut selected = trogonai_harness_auth::credentials::SelectedCredential::new(
        trogonai_harness_types::gateway::Credential::new("grok_token").unwrap(),
        trogonai_harness_types::config::CredentialSource::GrokSubscription,
    );
    selected.account_id = Some("acct_9".to_owned());
    selected
}

/// A `RunDeps` for `dispatch_usage`: `HOME` is `home`, the sign-in is
/// `credential`, and usage is read over `transport`.
fn deps_for_usage(
    stdout: &Rc<RefCell<Vec<String>>>,
    stderr: &Rc<RefCell<Vec<String>>>,
    home: &'static str,
    credential: Option<trogonai_harness_auth::credentials::SelectedCredential>,
    transport: Arc<dyn trogonai_harness_host::HttpTransport>,
) -> RunDeps {
    let mut deps = recording_deps(Rc::clone(stdout));
    let stderr = Rc::clone(stderr);
    deps.write_stderr = Rc::new(move |text| {
        stderr.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.getenv = Rc::new(move |name| (name == "HOME").then(|| home.to_owned()));
    deps.load_startup_state = Rc::new(move |_, _| {
        let mut startup = startup_state_stub();
        startup.credential.clone_from(&credential);
        Ok(startup)
    });
    deps.usage_host = Rc::new(move |_| usage_host(Arc::clone(&transport)));
    deps
}

fn dispatch_usage_with(deps: &RunDeps, args: &[&str]) -> RunResult {
    let rest: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    dispatch_usage(deps, catalog(), "", MaxAgentSteps::Unbounded, &rest)
}

#[test]
fn trogonai_usage_prints_a_grok_plans_allowance_and_succeeds_once_it_is_fetched() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let transport = Arc::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(trogonai_harness_host::memory::ScriptedReply::json(GROK_BILLING))
            .answering(trogonai_harness_host::memory::ScriptedReply::json(GROK_SETTINGS)),
    );
    let deps = deps_for_usage(
        &stdout,
        &stderr,
        "/home/trogonai",
        Some(grok_sign_in()),
        transport.clone(),
    );

    let result = dispatch_usage_with(&deps, &[]);

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    let text = stdout.borrow().concat();
    assert!(text.starts_with("Grok usage from xAI, updated "), "{text}");
    assert!(text.contains("Plan          SuperGrok\n"), "{text}");
    assert!(text.contains("By product    grok build 61.2%\n"), "{text}");
    transport.assert_consumed();
}

#[test]
fn trogonai_usage_json_reports_the_period_asked_for() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let transport = Arc::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(trogonai_harness_host::memory::ScriptedReply::json(GROK_BILLING))
            .answering(trogonai_harness_host::memory::ScriptedReply::json(GROK_SETTINGS)),
    );
    let deps = deps_for_usage(&stdout, &stderr, "/home/trogonai", Some(grok_sign_in()), transport);

    let result = dispatch_usage_with(&deps, &["--json", "--period", "today"]);

    assert_eq!(result, RunResult::HandledSuccess);
    let json: serde_json::Value = serde_json::from_str(stdout.borrow().concat().trim()).expect("one JSON document");
    assert_eq!(json["kind"], "usage");
    assert_eq!(json["period"], "today");
    assert_eq!(json["status"], "ready");
    assert_eq!(json["source"], "grok");
}

#[test]
fn trogonai_usage_shows_what_trogonai_recorded_for_a_provider_without_usage_reports() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let transport = Arc::new(trogonai_harness_host::memory::ScriptedTransport::new());
    let source = trogonai_harness_types::config::CredentialSource::Configured;
    let mut deps = deps_for_usage(
        &stdout,
        &stderr,
        "/home/trogonai",
        Some(trogonai_harness_auth::credentials::SelectedCredential::new(
            trogonai_harness_types::gateway::Credential::new("configured_token").unwrap(),
            source,
        )),
        transport.clone(),
    );
    let home = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let ledger = Arc::new(trogonai_harness_usage_ledger::local::SignInLedger::new(
        trogonai_harness_host::PrivateStore::new(home),
        Arc::new(clock.clone()),
        Arc::new(trogonai_harness_host::memory::FixedTimer::on(clock)),
        Arc::new(trogonai_harness_host::memory::SequentialEntropy::new()),
    ));
    let sign_in =
        trogonai_harness_usage::local::LocalSignIn::of(source, trogonai_harness_types::ProviderId::Gateway).unwrap();
    let completion = trogonai_harness_usage::local::Completion::new(
        trogonai_harness_types::ModelId::new("acme/model-1").unwrap(),
        Some(30),
        Some(9),
        None,
    )
    .unwrap();
    futures_executor::block_on(trogonai_harness_usage::local::Ledger::record(
        ledger.as_ref(),
        &sign_in,
        &completion,
        &trogonai_harness_host::CancelToken::new(),
    ))
    .unwrap();
    let usage_transport: Arc<dyn trogonai_harness_host::HttpTransport> = transport.clone();
    deps.usage_host = Rc::new(move |_| trogonai_harness_usage::dashboard::Host {
        local: Some(Arc::clone(&ledger) as Arc<dyn trogonai_harness_usage::local::Ledger>),
        ..usage_host(Arc::clone(&usage_transport))
    });

    let result = dispatch_usage_with(&deps, &[]);

    assert_eq!(result, RunResult::HandledSuccess);
    let text = stdout.borrow().concat();
    assert!(text.contains("recorded locally by trogonai"), "{text}");
    assert!(text.contains("acme/model-1"), "{text}");
    assert!(transport.sent().is_empty());
}

#[test]
fn trogonai_usage_without_a_sign_in_says_how_to_get_one_and_fails() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let transport = Arc::new(trogonai_harness_host::memory::ScriptedTransport::new());
    let deps = deps_for_usage(&stdout, &stderr, "/home/trogonai", None, transport.clone());

    let result = dispatch_usage_with(&deps, &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert!(
        stdout
            .borrow()
            .concat()
            .contains("Usage needs an AI Gateway sign-in: run trogonai-agent login or set an API key.\n")
    );
    assert!(transport.sent().is_empty());
}

#[test]
fn trogonai_usage_prints_what_it_has_and_fails_when_the_provider_is_unreachable() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_for_usage(
        &stdout,
        &stderr,
        "/home/trogonai",
        Some(grok_sign_in()),
        Arc::new(trogonai_harness_host::memory::OfflineTransport),
    );

    let result = dispatch_usage_with(&deps, &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert!(
        stdout
            .borrow()
            .concat()
            .contains("Refresh failed: couldn't reach Grok.\n")
    );
}

#[test]
fn trogonai_usage_treats_a_relative_home_as_unset() {
    for home in ["", "relative/home"] {
        let stdout = Rc::new(RefCell::new(Vec::new()));
        let stderr = Rc::new(RefCell::new(Vec::new()));
        let deps = deps_for_usage(
            &stdout,
            &stderr,
            home,
            None,
            Arc::new(trogonai_harness_host::memory::OfflineTransport),
        );

        let result = dispatch_usage_with(&deps, &[]);

        assert_eq!(result, RunResult::HandledFailure);
        assert!(stdout.borrow().is_empty());
        assert_eq!(stderr.borrow().concat(), "trogonai-agent usage: HOME is not set\n");
    }
}

#[test]
fn trogonai_usage_refuses_the_retired_periods() {
    for period in ["24h", "30d"] {
        let stdout = Rc::new(RefCell::new(Vec::new()));
        let stderr = Rc::new(RefCell::new(Vec::new()));
        let deps = deps_for_usage(
            &stdout,
            &stderr,
            "/home/trogonai",
            None,
            Arc::new(trogonai_harness_host::memory::OfflineTransport),
        );

        let result = dispatch_usage_with(&deps, &["--period", period]);

        assert_eq!(result, RunResult::HandledFailure);
    }
}

/// A `RunDeps` composed for `dispatch_upgrade`'s tests: startup loads
/// through [`startup_state_stub`], and `run_upgrade` answers with an
/// up-to-date result. Every other field panics if reached.
fn deps_with_upgrade(sink: Rc<RefCell<Vec<String>>>, stdout_sink: Rc<RefCell<Vec<String>>>) -> RunDeps {
    let mut deps = deps_with_startup_without_credentials(sink, stdout_sink);
    deps.run_upgrade = Rc::new(|channel| UpgradeRunResult {
        current: "1.0.0".to_owned(),
        latest: "1.0.0".to_owned(),
        channel,
        current_channel: channel,
        current_revision: "abc123".to_owned(),
        latest_revision: "abc123".to_owned(),
        outcome: UpgradeOutcome::UpToDate,
        target: None,
    });
    deps
}

#[test]
fn update_and_upgrade_dispatch_the_same_release_channel_and_arguments() {
    let mut outputs = Vec::new();
    for token in ["upgrade", "update"] {
        let arguments = [token, "--channel", "dev", "--json"].map(str::to_owned);
        let super::super::parse::Command::Upgrade(rest) = super::super::parse::parse(catalog(), &arguments) else {
            panic!("{token} must dispatch upgrade");
        };
        assert_eq!(rest, ["--channel", "dev", "--json"]);
        let stdout = Rc::new(RefCell::new(Vec::new()));
        let stderr = Rc::new(RefCell::new(Vec::new()));
        let mut deps = deps_with_upgrade(Rc::clone(&stderr), Rc::clone(&stdout));
        let channels = Rc::new(RefCell::new(Vec::new()));
        let saved = Rc::clone(&channels);
        deps.set_user_preferences = Rc::new(move |channel| {
            saved.borrow_mut().push(channel);
            Ok(())
        });
        let result = dispatch_upgrade(&deps, catalog(), "default-model", MaxAgentSteps::Unbounded, &rest);
        assert_eq!(result, RunResult::HandledSuccess);
        assert_eq!(*channels.borrow(), [trogonai_harness_types::Channel::Dev]);
        assert!(stderr.borrow().is_empty());
        outputs.push(stdout.borrow().clone());
    }
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn dispatch_upgrade_with_no_arguments_reports_up_to_date() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_upgrade(Rc::clone(&stderr), Rc::clone(&stdout));

    let result = dispatch_upgrade(&deps, catalog(), "default-model", MaxAgentSteps::Unbounded, &[]);

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_upgrade_when_the_startup_load_fails_reports_failure() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_upgrade(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.load_startup_state_without_credentials = Rc::new(|_, _| {
        Err(trogonai_harness_agent::startup_state::StartupStateError::Paths(
            trogonai_harness_config::PathsError::InvalidWorkspaceRoot,
        ))
    });

    let result = dispatch_upgrade(&deps, catalog(), "default-model", MaxAgentSteps::Unbounded, &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        *stderr.borrow(),
        vec!["trogonai-agent upgrade: failed to load update settings\n".to_owned()]
    );
}

#[test]
fn dispatch_upgrade_when_the_run_fails_reports_handled_failure() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_upgrade(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.run_upgrade = Rc::new(|channel| UpgradeRunResult {
        current: "1.0.0".to_owned(),
        latest: String::new(),
        channel,
        current_channel: channel,
        current_revision: "abc123".to_owned(),
        latest_revision: String::new(),
        outcome: UpgradeOutcome::Failed(trogonai_harness_upgrade::UpgradeError::FetchFailed),
        target: None,
    });

    let result = dispatch_upgrade(&deps, catalog(), "default-model", MaxAgentSteps::Unbounded, &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_replay_reports_success_for_exit_code_zero() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&stdout));
    deps.write_stderr = Rc::new(move |text| {
        stderr.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.run_replay = Rc::new(|_| Ok(0));

    let result = dispatch_replay(&deps, &[]);

    assert_eq!(result, RunResult::HandledSuccess);
}

#[test]
fn dispatch_replay_reports_failure_for_a_nonzero_exit_code() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&stdout));
    deps.write_stderr = Rc::new(move |text| {
        stderr.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.run_replay = Rc::new(|_| Ok(1));

    let result = dispatch_replay(&deps, &[]);

    assert_eq!(result, RunResult::HandledFailure);
}

#[test]
fn dispatch_replay_reports_a_propagated_error_through_stderr() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&stderr);
    let mut deps = recording_deps(Rc::clone(&stdout));
    deps.write_stderr = Rc::new(move |text| {
        sink.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.run_replay = Rc::new(|_| Err(std::io::Error::other("boom").into()));

    let result = dispatch_replay(&deps, &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(stderr.borrow().len(), 1);
    assert!(stderr.borrow()[0].starts_with("trogonai-agent: "));
}

#[test]
fn dispatch_workspace_with_no_action_renders_the_current_listing() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_startup_without_credentials(Rc::clone(&stderr), Rc::clone(&stdout));

    let result = dispatch_workspace(&deps, catalog(), "default-model", MaxAgentSteps::Unbounded, &[]);

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_workspace_when_the_startup_load_fails_reports_failure() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_startup_without_credentials(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.load_startup_state_without_credentials = Rc::new(|_, _| {
        Err(trogonai_harness_agent::startup_state::StartupStateError::Paths(
            trogonai_harness_config::PathsError::InvalidWorkspaceRoot,
        ))
    });

    let result = dispatch_workspace(&deps, catalog(), "default-model", MaxAgentSteps::Unbounded, &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert!(!stderr.borrow().is_empty());
}

#[test]
fn dispatch_workspace_with_invalid_arguments_reports_usage() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_startup_without_credentials(Rc::clone(&stderr), Rc::clone(&stdout));

    let result = dispatch_workspace(
        &deps,
        catalog(),
        "default-model",
        MaxAgentSteps::Unbounded,
        &["bogus-action".to_owned()],
    );

    assert_eq!(result, RunResult::HandledFailure);
    assert!(!stderr.borrow().is_empty());
}

/// A `RunDeps` whose `realpath_cwd` always resolves to `/workspace`, and
/// whose every other new seam this module owns panics if reached. Good
/// enough for a test that overrides exactly one of them.
fn deps_with_realpath(sink: Rc<RefCell<Vec<String>>>, stdout_sink: Rc<RefCell<Vec<String>>>) -> RunDeps {
    let mut deps = recording_deps(stdout_sink);
    deps.write_stderr = Rc::new(move |text| {
        sink.borrow_mut().push(text.to_owned());
        Ok(())
    });
    deps.realpath_cwd = Rc::new(|| Ok(std::path::PathBuf::from("/workspace")));
    deps
}

/// A minimal `SessionSummary`, for tests that only care that one round-trips
/// through a snapshot.
fn session_summary_stub(id: &str) -> SessionSummary {
    SessionSummary {
        id: SessionId::new(id).expect("valid session id"),
        workspace_root: None,
        origin_workspace_root: None,
        title: None,
        preview: None,
        display_metadata_present: false,
        created_at_ms: UnixMillis::new(0),
        updated_at_ms: UnixMillis::new(0),
        conversation_language: ConversationLanguage::default(),
        history_len: 0,
        has_checkpoint: false,
        has_managed_children: false,
    }
}

#[test]
fn dispatch_session_with_no_target_reports_usage() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));

    let result = dispatch_session(&deps, catalog(), &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert!(!stderr.borrow().is_empty());
}

#[test]
fn dispatch_session_when_realpath_fails_reports_failure() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.realpath_cwd = Rc::new(|| Err(io::Error::other("boom")));

    let result = dispatch_session(&deps, catalog(), &["last".to_owned()]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(stderr.borrow().len(), 1);
    assert!(stderr.borrow()[0].starts_with("trogonai-agent: "));
}

#[test]
fn dispatch_session_last_renders_the_latest_summary() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.load_latest_session_summary = Rc::new(|_| Ok(session_summary_stub("r-session")));

    let result = dispatch_session(&deps, catalog(), &["last".to_owned()]);

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_session_last_when_none_is_saved_reports_failure() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.load_latest_session_summary = Rc::new(|_| Err(NoLatestSessionError::NoneSaved));

    let result = dispatch_session(&deps, catalog(), &["last".to_owned()]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        stderr.borrow().concat(),
        "trogonai-agent session: no saved sessions for this workspace\n".to_owned()
    );
}

#[test]
fn dispatch_session_by_id_reports_a_known_lookup_failure() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.load_session_detail = Rc::new(|_, _| Err(SessionDetailLookupError::Read(ReadError::TooLarge)));

    let result = dispatch_session(&deps, catalog(), &["r-session".to_owned()]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        stderr.borrow().concat(),
        "trogonai-agent session: legacy session is too large for automatic loading; run \
             `trogonai-agent session migrate <id> --allow-large`\n"
            .to_owned()
    );
}

#[test]
fn dispatch_session_recover_with_invalid_arguments_reports_usage() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));

    let result = dispatch_session(&deps, catalog(), &["recover".to_owned(), "--id".to_owned()]);

    assert_eq!(result, RunResult::HandledFailure);
    assert!(!stderr.borrow().is_empty());
}

#[test]
fn dispatch_session_recover_reports_a_known_lookup_failure() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.recover_session = Rc::new(|_, _| {
        Err(SessionRecoveryFailure {
            name: "SessionBusy",
            message: "boom".to_owned(),
        })
    });

    let result = dispatch_session(&deps, catalog(), &["recover".to_owned(), "r-session".to_owned()]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        stderr.borrow().concat(),
        "trogonai-agent session: session is busy or the filesystem cannot provide the required lock\n".to_owned()
    );
}

#[test]
fn dispatch_session_recover_reports_failure_for_an_indeterminate_outcome() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.recover_session = Rc::new(|_, id| {
        Ok(SessionRecoveryResult {
            source_session_id: SessionId::new(id).expect("valid session id"),
            recovered_session_id: SessionId::new(id).expect("valid session id"),
            history_len: 0,
            status: SessionRecoveryStatus::Indeterminate,
        })
    });

    let result = dispatch_session(&deps, catalog(), &["recover".to_owned(), "r-session".to_owned()]);

    assert_eq!(result, RunResult::HandledFailure);
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_session_migrate_reports_a_propagated_error_through_stderr() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.migrate_session = Rc::new(|_, _, _| Err(WritableResumeError::RebindFailed));

    let result = dispatch_session(&deps, catalog(), &["migrate".to_owned(), "r-session".to_owned()]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(stderr.borrow().len(), 1);
    assert!(stderr.borrow()[0].starts_with("trogonai-agent: "));
}

#[test]
fn dispatch_session_migrate_always_reports_success() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.migrate_session = Rc::new(|_, id, _| {
        Ok(SessionMigrationResult {
            session_id: SessionId::new(id).expect("valid session id"),
            source_schema_version: 2,
            source_bytes: 0,
            status: SessionMigrationStatus::AlreadyCurrent,
        })
    });

    let result = dispatch_session(&deps, catalog(), &["migrate".to_owned(), "r-session".to_owned()]);

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

#[test]
fn dispatch_sessions_with_invalid_arguments_reports_usage() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));

    let result = dispatch_sessions(&deps, catalog(), &["--limit".to_owned()]);

    assert_eq!(result, RunResult::HandledFailure);
    assert!(!stderr.borrow().is_empty());
}

#[test]
fn dispatch_sessions_when_realpath_fails_reports_failure() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.realpath_cwd = Rc::new(|| Err(io::Error::other("boom")));

    let result = dispatch_sessions(&deps, catalog(), &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(stderr.borrow().len(), 1);
    assert!(stderr.borrow()[0].starts_with("trogonai-agent: "));
}

#[test]
fn dispatch_sessions_with_an_empty_page_renders_success() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.list_sessions_page = Rc::new(|_, _, _, _| {
        Ok(SessionListPage {
            summaries: Vec::new(),
            has_more: false,
            skipped_invalid: 0,
        })
    });

    let result = dispatch_sessions(&deps, catalog(), &[]);

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    assert!(!stdout.borrow().is_empty());
}

/// Lists sessions through [`dispatch_sessions`] from a fake page with one
/// session, and returns what it printed.
fn listed_sessions(has_more: bool, arguments: &[String]) -> String {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.list_sessions_page = Rc::new(move |_, _, _, _| {
        Ok(SessionListPage {
            summaries: vec![session_summary_stub("only-session")],
            has_more,
            skipped_invalid: 0,
        })
    });

    let result = dispatch_sessions(&deps, catalog(), arguments);

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(stderr.borrow().is_empty());
    stdout.borrow().concat()
}

#[test]
fn the_last_page_of_sessions_says_nothing_about_more_sessions() {
    let text = listed_sessions(false, &[]);

    assert!(text.contains("[sessions] 1 saved"), "{text}");
    assert!(!text.contains("more saved sessions"), "{text}");
}

#[test]
fn the_last_page_of_sessions_as_json_leaves_out_has_more_and_next_cursor() {
    let json = listed_sessions(false, &["--json".to_owned()]);

    assert!(json.contains("\"count\":1"), "{json}");
    assert!(!json.contains("has_more"), "{json}");
    assert!(!json.contains("next_cursor"), "{json}");
}

#[test]
fn a_page_with_sessions_after_it_hands_back_the_cursor_for_the_next_page() {
    let json = listed_sessions(true, &["--json".to_owned()]);

    assert!(json.contains("\"has_more\":true"), "{json}");
    assert!(json.contains("\"next_cursor\":\"v1:"), "{json}");
}

#[test]
fn dispatch_sessions_reports_a_propagated_error_through_stderr() {
    let stdout = Rc::new(RefCell::new(Vec::new()));
    let stderr = Rc::new(RefCell::new(Vec::new()));
    let mut deps = deps_with_realpath(Rc::clone(&stderr), Rc::clone(&stdout));
    deps.list_sessions_page = Rc::new(|_, _, _, _| Err(InvalidSessionListLimitError));

    let result = dispatch_sessions(&deps, catalog(), &[]);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(stderr.borrow().len(), 1);
    assert!(stderr.borrow()[0].starts_with("trogonai-agent: "));
}

/// A `RunDeps` whose `process` answers from `replies`, otherwise behaving
/// like [`recording_deps`].
fn deps_with_process(
    sink: Rc<RefCell<Vec<String>>>,
    replies: Vec<Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError>>,
) -> RunDeps {
    RunDeps {
        process: Arc::new(ScriptedProcess::new(replies)),
        ..recording_deps(sink)
    }
}

/// Scripted replies saying no trusted git is on the machine, which
/// `git_snapshot` reports as not being inside a work tree.
fn outside_a_repository_replies()
-> Vec<Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError>> {
    vec![
        Err(trogonai_harness_host::ProcessError::NotFound("git".to_owned())),
        Err(trogonai_harness_host::ProcessError::NotFound("git".to_owned())),
        Err(trogonai_harness_host::ProcessError::NotFound("git".to_owned())),
        Err(trogonai_harness_host::ProcessError::NotFound("git".to_owned())),
        Err(trogonai_harness_host::ProcessError::NotFound("git".to_owned())),
        Err(trogonai_harness_host::ProcessError::NotFound("git".to_owned())),
    ]
}

/// A config read that found no repository filters, then six scripted git
/// replies whose first says the working directory is inside a work tree.
fn inside_a_repository_replies()
-> Vec<Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError>> {
    vec![
        Ok(trogonai_harness_host::ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::ExitStatus::Code(1),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
        ScriptedProcess::wrote("true\n"),
        ScriptedProcess::wrote("feature\n"),
        ScriptedProcess::wrote("## feature\n"),
        ScriptedProcess::wrote("abc123 first\n"),
        ScriptedProcess::wrote(""),
        ScriptedProcess::wrote(""),
    ]
}

#[test]
fn github_workflow_prompt_reports_an_actionable_error_outside_a_git_repository() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_process(Rc::clone(&sink), outside_a_repository_replies());

    let result = github_workflow_prompt(&deps, Workflow::PullRequest, "ready for review");

    assert_eq!(result, Err(RunResult::HandledFailure));
    assert_eq!(
        sink.borrow().as_slice(),
        ["trogonai-agent pr: requires running inside a git repository\n"],
    );
}

#[test]
fn github_workflow_prompt_builds_a_pull_request_prompt_inside_a_git_repository() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_process(Rc::clone(&sink), inside_a_repository_replies());

    let result = github_workflow_prompt(&deps, Workflow::PullRequest, "ready for review");

    let prompt = result.expect("a repository was reported as present");
    assert!(prompt.contains("Draft a GitHub pull request"));
    assert!(prompt.contains("Additional context: ready for review."));
    assert!(sink.borrow().is_empty());
}

#[test]
fn github_workflow_prompt_never_fails_for_an_issue_outside_a_git_repository() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = deps_with_process(Rc::clone(&sink), outside_a_repository_replies());

    let result = github_workflow_prompt(&deps, Workflow::Issue, "");

    let prompt = result.expect("issues need no repository");
    assert!(prompt.contains("Draft a GitHub issue"));
    assert!(sink.borrow().is_empty());
}

fn captured_run(assistant_output: &str, final_source: Option<&str>) -> crate::ask::run::PromptRunResult {
    crate::ask::run::PromptRunResult {
        final_verification: None,
        exit_code: 0,
        assistant_output: assistant_output.to_owned(),
        final_source: final_source.map(str::to_owned),
        final_output: String::new(),
        interrupted: false,
        model: String::new(),
        resolved_provider: None,
        session_id: String::new(),
        tool_calls: Vec::new(),
        step_count: 0,
        error_code: None,
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    }
}

#[test]
fn parse_github_draft_reads_a_well_formed_answer() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let draft = parse_github_draft(
        &deps,
        Workflow::PullRequest,
        &captured_run("Title\n\nBody text", Some("Title\n\nBody text")),
    )
    .expect("a well-formed draft");

    assert_eq!(draft.title(), "Title");
    assert_eq!(draft.body(), "Body text");
    assert!(sink.borrow().is_empty());
}

#[test]
fn workflow_drafts_come_only_from_the_completed_final_response() {
    let final_response = "Add greeting constant\n\n## Summary\n\n- Export `greeting` from **greeting.ts**.";
    let narrated = format!("Let me look at the branch first.\n\n{final_response}");

    let draft = draft_from_run(&captured_run(&narrated, Some(final_response))).expect("the final response is a draft");

    assert_eq!(draft.title(), "Add greeting constant");
    assert_eq!(draft.body(), "## Summary\n\n- Export `greeting` from **greeting.ts**.");

    for final_source in [None, Some(""), Some("Done.")] {
        assert!(
            draft_from_run(&captured_run("Let me look at the branch first.", final_source)).is_err(),
            "{final_source:?}"
        );
    }
}

#[test]
fn parse_github_draft_reports_a_malformed_pull_request_draft() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = parse_github_draft(&deps, Workflow::PullRequest, &captured_run("   ", None));

    assert_eq!(result, Err(RunResult::HandledFailure));
    assert_eq!(
        sink.borrow().as_slice(),
        ["trogonai-agent pr: failed to parse drafted PR title/body: the final response is empty\n"],
    );
}

#[test]
fn parse_github_draft_reports_a_malformed_issue_draft() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = parse_github_draft(&deps, Workflow::Issue, &captured_run("", Some("Done.")));

    assert_eq!(result, Err(RunResult::HandledFailure));
    assert_eq!(
        sink.borrow().as_slice(),
        [
            "trogonai-agent issue: failed to parse drafted issue title/body: the final response has a title but no body\n"
        ],
    );
}

#[test]
fn report_github_publish_writes_a_created_detail_to_stdout() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = report_github_publish(
        &deps,
        Workflow::PullRequest,
        Published::Created {
            detail: "https://github.com/example/trogonai/pull/1".to_owned(),
        },
    );

    assert_eq!(result, RunResult::HandledSuccess);
    assert_eq!(
        sink.borrow().as_slice(),
        ["https://github.com/example/trogonai/pull/1", "\n"],
    );
}

#[test]
fn report_github_publish_prefixes_a_refused_pull_request_with_trogonai_pr() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = report_github_publish(
        &deps,
        Workflow::PullRequest,
        Published::Refused {
            reason: "gh CLI not found in PATH".to_owned(),
        },
    );

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        sink.borrow().as_slice(),
        ["trogonai-agent pr: ", "gh CLI not found in PATH", "\n"],
    );
}

#[test]
fn report_github_publish_prefixes_a_refused_issue_with_trogonai_issue() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));

    let result = report_github_publish(
        &deps,
        Workflow::Issue,
        Published::Refused {
            reason: "gh command failed".to_owned(),
        },
    );

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        sink.borrow().as_slice(),
        ["trogonai-agent issue: ", "gh command failed", "\n"],
    );
}
