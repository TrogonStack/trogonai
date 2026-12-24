//! Unit tests for the `ask::bridge` module.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_session::{DurableHistory, DurableSessionPreferences, DurableSessionState};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::recovery::{Attempt, ModelRecoveryCause, PausedRecovery, RetryProgress};
use trogonai_harness_types::{ModelId, SessionId, UnixMillis};

use super::*;

#[test]
fn an_unattended_run_with_only_the_built_in_approver_is_not_offered_task_contract() {
    assert!(!task_contract_offered(false, false, false));
    assert!(task_contract_offered(true, false, false), "a person can approve");
    assert!(
        task_contract_offered(false, true, false),
        "a held contract can be tightened"
    );
    assert!(
        task_contract_offered(false, false, true),
        "the operator chose the policy"
    );
}

fn option(label: &str) -> QuestionOption {
    QuestionOption::new(label)
}

#[test]
fn a_number_in_range_picks_that_option_by_position() {
    let options = vec![option("yes"), option("no")];
    assert_eq!(map_terminal_answer(&options, "2"), "no");
}

#[test]
fn a_number_out_of_range_falls_back_to_a_free_form_answer() {
    let options = vec![option("yes"), option("no")];
    assert_eq!(map_terminal_answer(&options, "9"), "9");
}

#[test]
fn text_matching_a_label_verbatim_selects_that_label() {
    let options = vec![option("yes"), option("no")];
    assert_eq!(map_terminal_answer(&options, "  no  "), "no");
}

#[test]
fn unmatched_text_is_returned_trimmed_as_a_free_form_answer() {
    let options = vec![option("yes"), option("no")];
    assert_eq!(map_terminal_answer(&options, "  maybe  "), "maybe");
}

fn collect_prompt(entry: &QuestionBatchEntry) -> Vec<String> {
    let mut written = Vec::new();
    write_question_prompt(
        &mut |text| {
            written.push(text.to_string());
            Ok(())
        },
        entry,
    )
    .expect("an in-memory writer never fails");
    written
}

#[test]
fn a_question_with_no_options_prompts_for_a_free_form_value() {
    let entry = QuestionBatchEntry::new("What is your name?", Vec::new());
    let written = collect_prompt(&entry);
    assert_eq!(written, vec!["\n", "What is your name?", "\n", "Enter a value: "]);
}

#[test]
fn a_question_with_options_numbers_them_from_one_and_prompts_for_a_choice() {
    let entry = QuestionBatchEntry::new("Continue?", vec![option("yes"), option("no")]);
    let written = collect_prompt(&entry);
    assert_eq!(
        written,
        vec![
            "\n",
            "Continue?",
            "\n",
            "  1. ",
            "yes",
            "\n",
            "  2. ",
            "no",
            "\n",
            "Choose a number or enter a value: ",
        ]
    );
}

#[test]
fn an_option_with_a_description_shows_it_after_an_em_dash() {
    let entry = QuestionBatchEntry::new("Pick one", vec![QuestionOption::new("fast").described("less accurate")]);
    let written = collect_prompt(&entry);
    assert_eq!(
        written,
        vec![
            "\n",
            "Pick one",
            "\n",
            "  1. ",
            "fast",
            " - ",
            "less accurate",
            "\n",
            "Choose a number or enter a value: ",
        ]
    );
}

#[test]
fn a_write_failure_is_reported_as_a_question_failure() {
    let entry = QuestionBatchEntry::new("Anything?", Vec::new());
    let result = write_question_prompt(&mut |_text| Err(std::io::Error::other("broken pipe")), &entry);
    assert_eq!(result, Err(QuestionError::Failed));
}

#[test]
fn a_final_result_with_no_optional_fields_renders_only_the_required_keys() {
    let result = PromptRunResult {
        final_verification: None,
        exit_code: 0,
        assistant_output: "hello".to_string(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: "gpt".to_string(),
        resolved_provider: None,
        session_id: "abc".to_string(),
        tool_calls: Vec::new(),
        step_count: 2,
        error_code: None,
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    };
    let rendered = render_final_json_result(&result);
    assert_eq!(
        rendered,
        "{\"output\":\"hello\",\"final_output\":\"\",\"exit_code\":0,\"model\":\"gpt\",\"resolved_provider\":null,\"session_id\":\"abc\",\"steps\":2,\"tool_calls\":[],\"usage\":{\"input_tokens\":null,\"output_tokens\":null},\"loaded_files\":[]}\n"
    );
}

#[test]
fn a_final_result_names_the_gateway_provider_that_served_it() {
    let result = PromptRunResult {
        final_verification: None,
        exit_code: 0,
        assistant_output: "ok".to_string(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: "anthropic/claude-sonnet-5".to_string(),
        resolved_provider: trogonai_harness_types::ServedProvider::parse("bedrock").ok(),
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
    };
    let rendered: Value = serde_json::from_str(&render_final_json_result(&result)).expect("valid json");
    assert_eq!(rendered["resolved_provider"], "bedrock");
}

#[test]
fn a_tool_calls_command_result_json_is_embedded_raw_not_re_escaped() {
    let result = PromptRunResult {
        final_verification: None,
        exit_code: 0,
        assistant_output: String::new(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: String::new(),
        resolved_provider: None,
        session_id: String::new(),
        tool_calls: vec![ToolCallRecord {
            name: "run_command".to_string(),
            status: "completed".to_string(),
            action: None,
            error_category: None,
            error_code: None,
            command_result_json: Some("{\"exit_code\":0}".to_string()),
            ask_question_text: None,
            web_search_completion: None,
            web_fetch_completion: None,
        }],
        step_count: 1,
        error_code: None,
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    };
    let rendered = render_final_json_result(&result);
    assert!(rendered.contains("\"command_result\":{\"exit_code\":0}"));
}

#[test]
fn a_web_search_completion_is_embedded_in_the_tool_calls_json() {
    let result = PromptRunResult {
        final_verification: None,
        exit_code: 0,
        assistant_output: String::new(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: String::new(),
        resolved_provider: None,
        session_id: String::new(),
        tool_calls: vec![ToolCallRecord {
            name: "web_search".to_string(),
            status: "completed".to_string(),
            action: None,
            error_category: None,
            error_code: None,
            command_result_json: None,
            ask_question_text: None,
            web_search_completion: Some(trogonai_harness_types::web::WebSearchCompletion {
                searches: 3,
                duration: Duration::from_millis(150),
            }),
            web_fetch_completion: None,
        }],
        step_count: 1,
        error_code: None,
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    };
    let rendered = render_final_json_result(&result);
    assert!(rendered.contains("\"web_search\":{\"searches\":3,\"duration_ms\":150}"));
}

#[test]
fn a_web_fetch_completion_is_embedded_in_the_tool_calls_json() {
    let result = PromptRunResult {
        final_verification: None,
        exit_code: 0,
        assistant_output: String::new(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: String::new(),
        resolved_provider: None,
        session_id: String::new(),
        tool_calls: vec![ToolCallRecord {
            name: "web_fetch".to_string(),
            status: "completed".to_string(),
            action: None,
            error_category: None,
            error_code: None,
            command_result_json: None,
            ask_question_text: None,
            web_search_completion: None,
            web_fetch_completion: Some(trogonai_harness_types::web::WebFetchCompletion {
                url: trogonai_harness_types::web::FetchedUrl::new("https://example.test/page"),
                bytes: 4_096,
                status: Some(200),
                duration: Duration::from_millis(320),
                cache_hit: true,
                artifact_state: trogonai_harness_types::web::WebFetchArtifactState::Stored,
            }),
        }],
        step_count: 1,
        error_code: None,
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    };
    let rendered = render_final_json_result(&result);
    assert!(rendered.contains(
            "\"web_fetch\":{\"url\":\"https://example.test/page\",\"bytes\":4096,\"status\":200,\"duration_ms\":320,\"cache_hit\":true,\"artifact\":\"stored\"}"
        ));
}

#[test]
fn a_final_result_reports_the_final_output_and_the_turn_usage() {
    let result = PromptRunResult {
        final_verification: None,
        exit_code: 0,
        assistant_output: "Let me check.Done".to_string(),
        final_source: Some("**Done**".to_string()),
        final_output: "Done".to_string(),
        interrupted: false,
        model: String::new(),
        resolved_provider: None,
        session_id: String::new(),
        tool_calls: Vec::new(),
        step_count: 1,
        error_code: None,
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage {
            input_tokens: Some(17),
            output_tokens: Some(23),
            reasoning_tokens: Some(5),
            ..trogonai_harness_types::ProviderUsage::default()
        },
        model_calls: None,
        loaded_files: Vec::new(),
    };
    let rendered: Value = serde_json::from_str(&render_final_json_result(&result)).expect("valid json");
    assert_eq!(rendered["output"], "Let me check.Done");
    assert_eq!(rendered["final_output"], "Done");
    assert_eq!(
        rendered["usage"],
        serde_json::json!({"input_tokens": 17, "output_tokens": 23})
    );
}

#[test]
fn a_final_result_tells_an_unreported_usage_total_from_a_reported_zero() {
    let result = PromptRunResult {
        final_verification: None,
        exit_code: 0,
        assistant_output: String::new(),
        final_source: None,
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
        usage: trogonai_harness_types::ProviderUsage {
            input_tokens: Some(0),
            ..trogonai_harness_types::ProviderUsage::default()
        },
        model_calls: None,
        loaded_files: Vec::new(),
    };
    let rendered: Value = serde_json::from_str(&render_final_json_result(&result)).expect("valid json");
    assert_eq!(rendered["usage"]["input_tokens"], 0);
    assert!(rendered["usage"]["output_tokens"].is_null());
}

#[test]
fn an_error_result_reports_a_fixed_shell_with_the_error_name() {
    assert_eq!(
        render_error_json_result("provider_unavailable"),
        "{\"output\":\"\",\"final_output\":\"\",\"exit_code\":1,\"model\":\"\",\"resolved_provider\":null,\"session_id\":\"\",\"steps\":0,\"tool_calls\":[],\"usage\":{\"input_tokens\":null,\"output_tokens\":null},\"error\":\"provider_unavailable\"}\n"
    );
}

#[test]
fn an_auto_retry_recovery_reports_its_cause_action_and_delay() {
    let recovery = RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
        attempt: Attempt::new(2, 5),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::RetryingRequest,
        delay: Duration::from_secs(3),
        deadline: None,
        diagnostic: None,
    }));
    let json = recovery_json(&recovery, false);
    assert_eq!(json["state"], "active");
    assert_eq!(json["kind"], "auto_retry");
    assert_eq!(json["cause"], "network_interrupted");
    assert_eq!(json["action"], "retrying_request");
    assert_eq!(json["attempt"], 2);
    assert_eq!(json["attempt_limit"], 5);
    assert_eq!(json["delay_seconds"], 3);
    assert_eq!(json["durable"], false);
}

#[test]
fn a_terminal_provider_error_reports_state_paused_and_action_paused() {
    let recovery = RouteRecoveryStatus::new(RouteRecoveryKind::TerminalProviderError(PausedRecovery {
        attempt: Attempt::new(10, 10),
        cause: ModelRecoveryCause::RateLimited,
        action: Some(ModelRecoveryAction::Paused),
        diagnostic: None,
    }));
    let json = recovery_json(&recovery, true);
    assert_eq!(json["state"], "paused");
    assert_eq!(json["kind"], "terminal_provider_error");
    assert_eq!(json["cause"], "rate_limited");
    assert_eq!(json["action"], "paused");
    assert_eq!(json["durable"], true);
}

#[test]
fn an_unsafe_assistant_output_kind_reports_its_own_tag_and_no_cause_or_action() {
    let recovery = RouteRecoveryStatus::new(RouteRecoveryKind::Unsafe {
        reason: trogonai_harness_types::recovery::RouteRecoveryUnsafeReason::AssistantOutput,
        diagnostic: None,
    });
    let json = recovery_json(&recovery, false);
    assert_eq!(json["kind"], "unsafe_assistant_output");
    assert!(json.get("cause").is_none());
    assert!(json.get("action").is_none());
}

#[test]
fn a_session_directory_permissions_refusal_reports_as_a_host_permissions_failure() {
    let failure = session_open_error_to_snapshot_failure(SessionOpenError::PermissionsUnsupported);
    assert_eq!(
        failure,
        SnapshotFailureError::Host(HostFailureError::PermissionsUnsupported)
    );
}

#[test]
fn a_missing_session_directory_reports_as_not_found() {
    let failure = session_open_error_to_snapshot_failure(SessionOpenError::NotFound);
    assert_eq!(failure, SnapshotFailureError::NotFound);
}

#[test]
fn a_session_directory_host_refusal_carries_its_own_host_failure_through() {
    let failure = session_open_error_to_snapshot_failure(SessionOpenError::Host(HostFailureError::Symlink));
    assert_eq!(failure, SnapshotFailureError::NotRegularFile);
}

#[test]
fn an_unwritable_private_subdirectory_reports_as_access_denied() {
    let failure = durable_error_to_snapshot_failure(DurableError::AccessDenied);
    assert_eq!(failure, SnapshotFailureError::Host(HostFailureError::PermissionDenied));
}

#[test]
fn an_indeterminate_private_write_carries_its_own_host_failure_through() {
    let failure = durable_error_to_snapshot_failure(DurableError::Indeterminate(HostFailureError::TooLarge));
    assert_eq!(failure, SnapshotFailureError::TooLarge);
}

#[test]
fn ask_awake_millis_reads_the_clock_elapsed_time_in_milliseconds() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(250));
    assert_eq!(ask_awake_millis(&clock), 250);
}

struct ScriptedStdin {
    reads: VecDeque<Vec<u8>>,
}

impl ScriptedStdin {
    fn of(reads: Vec<Vec<u8>>) -> Self {
        Self { reads: reads.into() }
    }
}

#[async_trait::async_trait(?Send)]
impl StandardInput for ScriptedStdin {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, trogonai_harness_host::StandardInputError> {
        match self.reads.pop_front() {
            None => Ok(0),
            Some(bytes) => {
                let read = bytes.len().min(buffer.len());
                buffer[..read].copy_from_slice(&bytes[..read]);
                Ok(read)
            }
        }
    }
}

fn stdin_cell(reads: Vec<Vec<u8>>) -> RefCell<Box<dyn StandardInput>> {
    RefCell::new(Box::new(ScriptedStdin::of(reads)))
}

#[test]
fn a_line_split_across_two_reads_is_joined_before_the_newline_is_seen() {
    let stdin = stdin_cell(vec![b"pa".to_vec(), b"rt\n".to_vec()]);
    let line = futures_executor::block_on(read_owned_stdin_line(&stdin));
    assert_eq!(line, Some("part".to_string()));
}

#[test]
fn an_ended_stream_with_no_bytes_at_all_reports_no_line() {
    let stdin = stdin_cell(vec![]);
    let line = futures_executor::block_on(read_owned_stdin_line(&stdin));
    assert_eq!(line, None);
}

#[test]
fn bytes_delivered_past_the_first_newline_in_one_read_are_lost_to_that_call() {
    let stdin = stdin_cell(vec![b"ab\ncd\n".to_vec(), b"ef\n".to_vec()]);
    let first = futures_executor::block_on(read_owned_stdin_line(&stdin));
    assert_eq!(first, Some("ab".to_string()));
    let second = futures_executor::block_on(read_owned_stdin_line(&stdin));
    assert_eq!(second, Some("ef".to_string()));
}

#[test]
fn abandonment_returns_at_once_once_the_deadline_has_already_passed() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    clock.advance(Duration::from_millis(50));
    futures_executor::block_on(wait_for_ask_abandonment(0, None, || false, &clock, &timer));
}

#[test]
fn abandonment_returns_at_once_once_the_lifecycle_flag_is_set() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let flag = AtomicBool::new(true);
    futures_executor::block_on(wait_for_ask_abandonment(
        i64::MAX,
        Some(&flag),
        || false,
        &clock,
        &timer,
    ));
}

#[test]
fn abandonment_returns_at_once_once_cancellation_is_requested() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    futures_executor::block_on(wait_for_ask_abandonment(i64::MAX, None, || true, &clock, &timer));
}

#[test]
fn abandonment_polls_the_clock_until_the_deadline_is_reached() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    futures_executor::block_on(wait_for_ask_abandonment(25, None, || false, &clock, &timer));
    assert!(clock.elapsed() >= Duration::from_millis(25));
}

#[test]
fn a_tool_name_the_rules_could_never_have_described_is_treated_as_revoked() {
    let rules = PermissionRuleSet::default();
    let revocation = RuleRevocation(&rules);
    assert!(revocation.revoked(""));
}

#[test]
fn a_parseable_tool_name_with_no_denying_rule_is_not_revoked() {
    let rules = PermissionRuleSet::default();
    let revocation = RuleRevocation(&rules);
    assert!(!revocation.revoked("bash"));
}

#[test]
fn the_mcp_features_tool_name_matches_the_shipped_constant() {
    assert_eq!(
        mcp_features_tool_name().as_str(),
        trogonai_harness_tooling::mcp_features::MCP_FEATURES
    );
}

/// Pins the swap the row that replaced the standalone `terminal` tool
/// with the `shell` tool's own terminal wiring made, at the one place
/// nothing else checks it: the registry
/// [`AskContext::initialize_session_stores`] actually populates.
///
/// [`register_shell_tool`](AskContext::register_shell_tool) has no seam
/// left that makes it register one tool but not the other. Unlike its
/// predecessor `register_terminal_tool`, which read a process-spawn
/// capability off `Host` at construction time,
/// [`trogonai_harness_tools::shell::ShellTerminalSource::new`] needs only this
/// machine's own profile identity and entropy device, so on any real
/// Unix test box it takes the same branch regardless of what
/// capabilities `deps.host` carries. There is nothing left to withhold
/// to build a second, differing setup from, so this asserts both halves
/// of the shipped composition against one registry instance instead of
/// pairing two setups: `shell` is present, and `terminal` -- the tool
/// this registration used to add -- is not. Checking presence first is
/// what makes the absence check mean something: a registry nothing was
/// ever registered into would pass the second assertion for a reason
/// that has nothing to do with this row.
#[test]
fn a_fresh_session_registers_shell_and_no_standalone_terminal_tool() {
    let config_deps = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config_deps.credential_resolver();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(
        crate::ask::test_fixtures::test_process_queued_prompt(),
    );
    // A real in-memory home, not the fixture's default `None`: without
    // one, `start_writable_session` fails and
    // `initialize_session_stores` takes its unrelated "no home
    // directory" early return (`Err(error) => { ...; return Ok(()); }`,
    // before this function's own `register_shell_tool` call), which
    // would prove nothing about tool registration.
    let home: Arc<dyn trogonai_harness_host::PrivateDirHandle> =
        trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::Mode::PRIVATE_DIR,
        );
    deps.home_dir = Some(home);

    let stderr = Arc::new(Mutex::new(String::new()));
    let stderr_sink = Arc::clone(&stderr);
    deps.write_stderr = Arc::new(move |text| {
        stderr_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_str(text);
        Ok(())
    });

    let mut ctx = AskContext::new(config_deps.config(&resolver), deps, PathBuf::from("/w"));

    futures_executor::block_on(ctx.initialize_session_stores())
        .expect("a fresh run opens its session store even with no home directory handle");

    assert!(
        ctx.deps
            .tool_registry
            .get(&trogonai_harness_types::ToolName::new("shell").expect("a tool name"))
            .is_some(),
        "initialize_session_stores did not register the shell tool; stderr={:?}",
        stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    assert!(
        ctx.deps
            .tool_registry
            .get(&trogonai_harness_types::ToolName::new("terminal").expect("a tool name"))
            .is_none(),
        "initialize_session_stores registered a standalone terminal tool; \
             register_shell_tool folds terminal wiring into shell instead"
    );
}

fn stored_session() -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new("earlier").expect("a session name"),
        WorkspaceRoot::new("/w").expect("an absolute root"),
        UnixMillis::new(1_700_000_000_000),
        DurableSessionPreferences::new(ModelId::new("some/model").expect("a model name")),
    )
}

#[test]
fn only_a_session_with_no_turns_yet_has_its_notes_reviewed() {
    let mut state = stored_session();
    assert!(notes_reviewed(true, Some(&state)));
    assert!(!notes_reviewed(false, Some(&state)));

    let answered = AssistantHistoryTurn::new(UserTurn::new("question"), "answer");
    state.history = DurableHistory::new(vec![HistoryTurn::Assistant(Box::new(answered))]);
    assert!(
        !notes_reviewed(true, Some(&state)),
        "a resumed session is never reviewed"
    );
}
