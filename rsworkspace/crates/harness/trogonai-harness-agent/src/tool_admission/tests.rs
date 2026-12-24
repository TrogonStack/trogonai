use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::failure::FieldConflict;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::tool::{PermissionTarget, Tool, ToolContext, ToolError, ToolRisk, ToolSpec};
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::pattern::DirectoryTreePattern;
use trogonai_harness_tooling::command_admission::{AdmissionFingerprint, CommandContext};
use trogonai_harness_types::chat::{Provenance, ToolStatus};
use trogonai_harness_types::id::ToolCallId;

use super::*;
use crate::tool_contracts::ToolExecutionStatus;

struct Terminal {
    spec: ToolSpec,
}

#[async_trait(?Send)]
impl Tool for Terminal {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
        _context: &ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, ToolError> {
        Ok(trogonai_harness_contracts::ToolOutcome::text(""))
    }

    fn uses_command_authority(&self, arguments: &serde_json::Value) -> bool {
        arguments.get("action").and_then(serde_json::Value::as_str) == Some("exec")
    }
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a static tool name")
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Terminal {
            spec: ToolSpec {
                name: tool("terminal"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
        }))
        .expect("a distinct name");
    registry
}

fn call(id: &str, name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        tool(name),
        arguments_json.to_owned(),
    )
}

fn assistant(calls: &[ToolCall]) -> Message {
    Message::assistant(None, calls.to_vec())
}

fn result(id: &str, name: &str, status: ToolStatus) -> Message {
    Message::ToolResult {
        tool_call_id: ToolCallId::new(id).expect("a static call id"),
        tool_name: tool(name),
        content: String::new(),
        status,
        memory: None,
        created_at: None,
    }
}

fn correction(action: &str, invalid: &[&str]) -> String {
    FieldCorrection {
        action: action.to_owned(),
        invalid_fields: invalid.iter().map(|field| (*field).to_owned()).collect(),
        missing_fields: Vec::new(),
        allowed_fields: vec!["action".to_owned(), "command".to_owned()],
        conflicts: Vec::<FieldConflict>::new(),
    }
    .to_json()
}

fn write(path: &str, content: &str) -> FileMutationActionIdentity {
    FileMutationActionIdentity::of(
        path,
        &MutationInput::Write {
            path: path.to_owned(),
            content: content.to_owned(),
        },
    )
}

fn refused(denial: DenialReason) -> PermissionOutcome<'static> {
    PermissionOutcome::refused(denial)
}

#[test]
fn only_a_tool_reading_its_own_arguments_says_the_model_repeated_itself() {
    assert!(SequentialRejection::ValidationFailure.observes_validation());
    assert!(!SequentialRejection::AvailabilityFailure.observes_validation());
    assert!(!SequentialRejection::RepeatedMcpFailure.observes_validation());
}

#[test]
fn the_same_mistake_made_twice_in_one_batch_is_one_mistake_the_model_has_not_been_told_about() {
    let terminal = call("terminal-call", "terminal", "{}");
    let first = correction("start", &["session_id"]);
    let second = correction("read", &["command"]);

    let mut state = TerminalValidationRetryState::new();
    state.begin_batch();
    state.observe(&terminal, &first);
    state.observe(&terminal, &second);
    state.observe(&terminal, &first);

    assert_eq!(state.finish_batch(), None);
}

#[test]
fn a_correction_repeated_after_the_model_was_told_about_it_ends_the_turn() {
    let terminal = call("terminal-call", "terminal", "{}");
    let first = correction("start", &["session_id"]);
    let second = correction("read", &["command"]);

    let mut state = TerminalValidationRetryState::new();
    state.begin_batch();
    state.observe(&terminal, &first);
    state.observe(&terminal, &second);
    assert_eq!(state.finish_batch(), None);

    state.begin_batch();
    state.observe(&terminal, &second);
    state.observe(&terminal, "ordinary valid result");
    state.observe(&terminal, &first);

    assert_eq!(state.finish_batch(), Some(RepeatedValidation::TerminalCorrection));
}

#[test]
fn a_batch_that_corrects_something_new_leaves_the_turn_running() {
    let terminal = call("terminal-call", "terminal", "{}");

    let mut state = TerminalValidationRetryState::new();
    state.begin_batch();
    state.observe(&terminal, &correction("start", &["session_id"]));
    assert_eq!(state.finish_batch(), None);

    state.begin_batch();
    state.observe(&terminal, &correction("read", &["command"]));

    assert_eq!(state.finish_batch(), None);
}

#[test]
fn only_a_terminal_call_that_actually_produced_a_correction_is_remembered() {
    let elsewhere = call("read-call", "read_file", "{}");
    let terminal = call("terminal-call", "terminal", "{}");
    let body = correction("start", &["session_id"]);

    let mut state = TerminalValidationRetryState::new();
    state.begin_batch();
    state.observe(&elsewhere, &body);
    state.observe(&terminal, "not a correction at all");
    assert_eq!(state.finish_batch(), None);

    state.begin_batch();
    state.observe(&elsewhere, &body);
    state.observe(&terminal, "not a correction at all");

    assert_eq!(state.finish_batch(), None);
}

#[test]
fn a_script_call_refused_the_same_way_after_the_model_was_told_ends_the_turn() {
    let tool = "mcp__docs__get";
    let refused = ScriptRefusal::new(tool, r#"{"name":"a"}"#);

    let mut state = TerminalValidationRetryState::new();
    state.begin_batch();
    state.observe_script_refusal(&refused);
    state.observe_script_refusal(&refused);
    assert_eq!(state.finish_batch(), None);

    state.begin_batch();
    state.observe_script_refusal(&ScriptRefusal::new(tool, r#"{"name":"b"}"#));

    assert_eq!(state.finish_batch(), Some(RepeatedValidation::ScriptCall));
}

#[test]
fn a_script_call_whose_arguments_changed_shape_leaves_the_turn_running() {
    let tool = "mcp__docs__get";

    let mut state = TerminalValidationRetryState::new();
    state.begin_batch();
    state.observe_script_refusal(&ScriptRefusal::new(tool, r#"{"name":"a"}"#));
    assert_eq!(state.finish_batch(), None);

    state.begin_batch();
    state.observe_script_refusal(&ScriptRefusal::new(tool, r#"{"id":"a"}"#));

    assert_eq!(state.finish_batch(), None);
}

#[test]
fn non_object_arguments_use_the_bounded_invalid_argument_retry_budget() {
    let bad = call("bad", "read_file", "[]");
    assert_eq!(bad.argument_integrity(), ArgumentIntegrity::NonObjectJson);

    let mut state = MalformedArgumentsRetryState::new();
    for index in 0..3 {
        state.begin_batch();
        state.observe(&bad);
        assert_eq!(index == 2, state.finish_batch());
    }

    state.begin_batch();
    state.observe(&call("good", "read_file", r#"{"path":"README.md"}"#));
    assert!(!state.finish_batch());
}

#[test]
fn malformed_arguments_retry_state_stops_consecutive_all_malformed_batches() {
    let malformed_read = call("t-read", "read_file", "{");
    let malformed_fetch = call("fetch-1", "web_fetch", "{");
    assert_eq!(malformed_read.argument_integrity(), ArgumentIntegrity::MalformedJson);
    let valid_read = call("read-valid", "read_file", r#"{"path":"README.md"}"#);

    let mut state = MalformedArgumentsRetryState::new();

    state.begin_batch();
    state.observe(&malformed_read);
    assert!(!state.finish_batch());

    state.begin_batch();
    state.observe(&malformed_fetch);
    assert!(!state.finish_batch());

    state.begin_batch();
    state.observe(&malformed_fetch);
    assert!(state.finish_batch());

    state.begin_batch();
    state.observe(&valid_read);
    state.observe(&malformed_fetch);
    assert!(!state.finish_batch());
}

#[test]
fn shell_execution_failures_retain_independent_batch_identities() {
    let first = call("first", "shell", r#"{"action":"run","command":"first"}"#);
    let second = call("second", "shell", r#"{"action":"run","command":"second"}"#);
    let failed = ToolExecutionResult::failure("session lost");
    let succeeded = ToolExecutionResult::success("ok");

    let mut state = ShellExecutionFailureRetryState::new();

    state.begin_batch();
    state.observe(&first, &failed);
    state.observe(&second, &failed);
    assert!(!state.finish_batch());

    state.begin_batch();
    state.observe(&first, &failed);
    state.observe(&second, &failed);
    assert!(state.finish_batch());

    let mut state = ShellExecutionFailureRetryState::new();
    state.begin_batch();
    state.observe(&first, &failed);
    state.observe(&second, &succeeded);
    assert!(!state.finish_batch());

    state.begin_batch();
    state.observe(&first, &failed);
    state.observe(&second, &succeeded);
    assert!(state.finish_batch());
}

#[test]
fn a_shell_call_with_its_fields_in_another_order_repeats_the_same_failure() {
    let failed = ToolExecutionResult::failure("exit 7");
    let mut state = ShellExecutionFailureRetryState::new();

    state.begin_batch();
    state.observe(&call("c1", "shell", r#"{"action":"run","command":"exit 7"}"#), &failed);
    assert!(!state.finish_batch());

    state.begin_batch();
    state.observe(
        &call("c2", "shell", r#"{ "command" : "exit 7", "action" : "run" }"#),
        &failed,
    );
    assert!(state.finish_batch());
}

#[test]
fn a_shell_call_with_another_value_is_a_new_failure() {
    let failed = ToolExecutionResult::failure("exit 7");
    let mut state = ShellExecutionFailureRetryState::new();

    state.begin_batch();
    state.observe(&call("c1", "shell", r#"{"action":"run","command":"exit 7"}"#), &failed);
    assert!(!state.finish_batch());

    state.begin_batch();
    state.observe(&call("c2", "shell", r#"{"command":"exit 8","action":"run"}"#), &failed);
    assert!(!state.finish_batch());
}

#[test]
fn the_identical_failure_count_reads_arguments_as_parsed_json() {
    let mut state = IdenticalFailureEscalationState::default();
    let mut observe = |name: &str, arguments: &str| state.observe(&call("c", name, arguments), true);

    assert_eq!(observe("read_file", r#"{"path":"x","range":{"a":1,"b":[1,2]}}"#), 1);
    assert_eq!(
        observe(
            "read_file",
            r#"{ "range" : { "b" : [1, 2], "a" : 1 }, "path" : "\u0078" }"#
        ),
        2
    );
    assert_eq!(observe("read_file", r#"{"path":"x","range":{"a":1,"b":[2,1]}}"#), 1);
    assert_eq!(observe("read_file", r#"{"path":"y","range":{"a":1,"b":[1,2]}}"#), 1);
    assert_eq!(observe("grep_files", r#"{"path":"x","range":{"a":1,"b":[1,2]}}"#), 1);
    assert_eq!(observe("read_file", r#"{"path":"#), 1);
    assert_eq!(observe("read_file", r#"{"path":"#), 2);
    assert_eq!(observe("read_file", r#"{ "path":"#), 1);
}

#[test]
fn a_command_row_waits_for_the_approval_notice_only_where_one_is_written() {
    let registry = registry();
    let exec = serde_json::json!({"action": "exec", "command": "pwd"});
    let start = serde_json::json!({"action": "start"});

    assert!(defer_captured_command_lifecycle_for_auto_permission_notice(
        &registry,
        &tool("terminal"),
        &exec,
        PermissionMode::Auto,
        ScopeKind::Interactive,
    ));
    assert!(!defer_captured_command_lifecycle_for_auto_permission_notice(
        &registry,
        &tool("terminal"),
        &start,
        PermissionMode::Auto,
        ScopeKind::Interactive,
    ));
    assert!(!defer_captured_command_lifecycle_for_auto_permission_notice(
        &registry,
        &tool("terminal"),
        &exec,
        PermissionMode::Ask,
        ScopeKind::Interactive,
    ));
    assert!(!defer_captured_command_lifecycle_for_auto_permission_notice(
        &registry,
        &tool("terminal"),
        &exec,
        PermissionMode::Auto,
        ScopeKind::Acp,
    ));
}

#[test]
fn the_tools_whose_prompt_is_where_the_call_begins_open_no_row_before_it() {
    let registry = crate::tool_preparation::tests::registry();
    assert!(defer_visible_lifecycle_until_after_permission(
        &registry,
        &tool("web_fetch")
    ));
    assert!(defer_visible_lifecycle_until_after_permission(
        &registry,
        &tool("write_file")
    ));
    assert!(defer_visible_lifecycle_until_after_permission(
        &registry,
        &tool("patch_file")
    ));
    assert!(!defer_visible_lifecycle_until_after_permission(
        &registry,
        &tool("read_file")
    ));
    assert!(!defer_visible_lifecycle_until_after_permission(
        &registry,
        &tool("terminal")
    ));
}

#[test]
fn a_tool_named_like_a_change_to_a_file_without_declaring_one_opens_its_row_first() {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Terminal {
            spec: ToolSpec {
                name: tool("edit_file"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::PathExisting,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
        }))
        .expect("a distinct name");

    assert!(!defer_visible_lifecycle_until_after_permission(
        &registry,
        &tool("edit_file")
    ));
}

#[test]
fn a_refusal_says_who_made_it_where_that_changes_what_a_person_should_do() {
    assert_eq!(permission_denied_status_label(DenialReason::UserDenied), "Denied");
    assert_eq!(permission_denied_status_label(DenialReason::PolicyDenied), "Denied");
    assert_eq!(
        permission_denied_status_label(DenialReason::AutoDenied),
        "Denied by auto agent"
    );
    assert_eq!(
        permission_denied_status_label(DenialReason::PermissionRequired),
        "Permission required"
    );
}

#[test]
fn a_third_equivalent_attempt_at_a_dynamic_tool_is_refused_before_it_runs() {
    let name = "mcp_plain_getThreads";
    let messages = vec![
        assistant(&[call("q-call", name, r#"{"customerId":"","labels":[]}"#)]),
        result("q-call", name, ToolStatus::Error),
        assistant(&[call(
            "z-call",
            name,
            r#"{"customerId":"placeholder","labels":["fake"]}"#,
        )]),
        result("z-call", name, ToolStatus::Error),
    ];
    let current = call("call-3", name, r#"{"labels":["another"],"customerId":"invented"}"#);

    let blocked = repeated_dynamic_mcp_failure(&messages, &current, &[tool(name)]).expect("a refusal");

    assert!(blocked.model_output.contains("two equivalent attempts"));
    assert_eq!(blocked.status, crate::tool_contracts::ToolExecutionStatus::Failure);
}

#[test]
fn a_builtin_that_failed_twice_the_same_way_is_still_allowed_to_try_again() {
    let name = "read_file";
    let messages = vec![
        assistant(&[call("q-call", name, r#"{"path":"a"}"#)]),
        result("q-call", name, ToolStatus::Error),
        assistant(&[call("z-call", name, r#"{"path":"b"}"#)]),
        result("z-call", name, ToolStatus::Error),
    ];
    let current = call("call-3", name, r#"{"path":"c"}"#);

    assert!(repeated_dynamic_mcp_failure(&messages, &current, &[tool("mcp_plain_getThreads")]).is_none());
}

#[test]
fn a_call_that_succeeded_once_is_not_a_call_the_model_keeps_getting_wrong() {
    let name = "mcp_plain_getThreads";
    let messages = vec![
        assistant(&[call("failure-1", name, r#"{"id":"one"}"#)]),
        result("failure-1", name, ToolStatus::Error),
        assistant(&[call("failure-2", name, r#"{"id":"two"}"#)]),
        result("failure-2", name, ToolStatus::Success),
    ];
    let current = call("current", name, r#"{"id":"three"}"#);

    assert!(repeated_dynamic_mcp_failure(&messages, &current, &[tool(name)]).is_none());
}

#[test]
fn a_batch_that_ran_something_else_entirely_ends_the_search() {
    let name = "mcp_plain_getThreads";
    let messages = vec![
        assistant(&[
            call("failure-1", name, r#"{"id":"one"}"#),
            call("failure-2", name, r#"{"id":"two"}"#),
        ]),
        result("failure-1", name, ToolStatus::Error),
        result("failure-2", name, ToolStatus::Error),
        assistant(&[call("other", "read_file", "{}")]),
        result("other", "read_file", ToolStatus::Error),
    ];
    let current = call("current", name, r#"{"id":"three"}"#);

    assert!(repeated_dynamic_mcp_failure(&messages, &current, &[tool(name)]).is_none());
}

#[test]
fn a_model_that_reselected_the_tool_has_already_done_what_the_refusal_asks_for() {
    let name = "mcp_plain_getThreads";
    let messages = vec![
        assistant(&[
            call("failure-1", name, r#"{"id":"one"}"#),
            call("failure-2", name, r#"{"id":"two"}"#),
        ]),
        result("failure-1", name, ToolStatus::Error),
        result("failure-2", name, ToolStatus::Error),
        assistant(&[call("select", "mcp_select_tool", r#"{"name":"mcp_plain_getThreads"}"#)]),
        result("select", "mcp_select_tool", ToolStatus::Success),
    ];
    let current = call("current", name, r#"{"id":"three"}"#);

    assert!(repeated_dynamic_mcp_failure(&messages, &current, &[tool(name)]).is_none());
}

#[test]
fn arguments_of_a_different_shape_are_a_different_attempt() {
    let name = "mcp_plain_getThreads";
    let messages = vec![
        assistant(&[
            call("failure-1", name, r#"{"id":"one"}"#),
            call("failure-2", name, r#"{"id":"two"}"#),
        ]),
        result("failure-1", name, ToolStatus::Error),
        result("failure-2", name, ToolStatus::Error),
    ];
    let changed = call("changed", name, r#"{"id":3}"#);

    assert!(repeated_dynamic_mcp_failure(&messages, &changed, &[tool(name)]).is_none());
}

#[test]
fn an_unrelated_call_finishing_alongside_does_not_clear_what_the_model_repeated() {
    let name = "mcp_plain_getThreads";
    let messages = vec![
        assistant(&[call("target-1", name, "not-json"), call("other-1", "read_file", "{}")]),
        result("other-1", "read_file", ToolStatus::Success),
        result("target-1", name, ToolStatus::Error),
        assistant(&[call("target-2", name, "also-not-json")]),
        result("target-2", name, ToolStatus::Error),
    ];
    let current = call("target-3", name, "still-not-json");

    assert!(repeated_dynamic_mcp_failure(&messages, &current, &[tool(name)]).is_some());
}

#[test]
fn a_person_who_refused_a_change_is_not_asked_about_the_same_change_again() {
    let refusing = write("/w/note.txt", "hello");
    let different = write("/w/note.txt", "goodbye");

    let mut denials = TurnFileMutationDenials::new();
    denials.remember_human_denial(refusing, &refused(DenialReason::UserDenied));

    let preserved = denials.preserved_outcome(refusing).expect("a refusal");
    assert!(matches!(
        preserved,
        PermissionOutcome::Refused {
            denial: DenialReason::UserDenied,
            ..
        }
    ));
    assert!(denials.preserved_outcome(different).is_none());
}

#[test]
fn only_a_person_can_answer_for_the_rest_of_the_turn() {
    let identity = write("/w/note.txt", "hello");

    let mut denials = TurnFileMutationDenials::new();
    denials.remember_human_denial(identity, &refused(DenialReason::PolicyDenied));
    denials.remember_human_denial(identity, &refused(DenialReason::AutoDenied));
    denials.remember_human_denial(identity, &refused(DenialReason::PermissionRequired));
    assert!(denials.preserved_outcome(identity).is_none());

    denials.remember_human_denial(identity, &refused(DenialReason::UserDenied));
    assert!(denials.preserved_outcome(identity).is_some());
}

#[test]
fn one_turns_refusals_say_nothing_about_another_turns() {
    let root_change = write("/w/note.txt", "hello");
    let child_change = write("/w/other.txt", "hello");

    let mut root = TurnFileMutationDenials::new();
    let mut child = TurnFileMutationDenials::new();
    root.remember_human_denial(root_change, &refused(DenialReason::UserDenied));
    child.remember_human_denial(child_change, &refused(DenialReason::UserDenied));

    assert!(root.preserved_outcome(root_change).is_some());
    assert!(root.preserved_outcome(child_change).is_none());
    assert!(child.preserved_outcome(root_change).is_none());
    assert!(child.preserved_outcome(child_change).is_some());
}

fn traced() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("permission")))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn trace<'request>(
    tracer: &'request Tracer,
    call: &'request ToolCall,
    mode: PermissionMode,
) -> PermissionTrace<'request> {
    PermissionTrace {
        tracer,
        trace_context: TraceContext::default(),
        call,
        mode,
        local_grant_count: 0,
        target_class: TargetClass::Inside,
    }
}

fn shell_authority(source: ShellAuthorizationSource) -> ToolExecutionAuthority<'static> {
    let context = CommandContext::new("ls", "/w", false, TargetOs::MacOs);
    ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(&context),
        source,
    })
}

fn direct_authority() -> ToolExecutionAuthority<'static> {
    let context = CommandContext::new("ls", "/w", false, TargetOs::MacOs);
    ToolExecutionAuthority::RunCommand(CommandExecutionAuthority::DirectOnly(AdmissionFingerprint::new(
        &context,
    )))
}

fn source_of(outcome: &PermissionOutcome<'_>, mode: PermissionMode) -> &'static str {
    permission_outcome_source(outcome, mode, 0).label()
}

#[test]
fn a_target_the_workspace_does_not_hold_is_reported_as_being_outside_it() {
    let root = Path::new("/w");
    assert_eq!(
        classify_permission_target(Ok("/w/src/main.rs"), root),
        TargetClass::Inside
    );
    assert_eq!(
        classify_permission_target(Ok("/etc/passwd"), root),
        TargetClass::Outside
    );
}

#[test]
fn a_target_that_is_not_a_path_is_not_answered_for_as_though_it_were() {
    assert_eq!(
        classify_permission_target(Ok("example.com"), Path::new("/w")),
        TargetClass::NotPath
    );
}

#[test]
fn only_the_path_half_of_a_scoped_target_decides_where_it_lies() {
    assert_eq!(
        classify_permission_target(Ok("/w/notes.md::heading"), Path::new("/w")),
        TargetClass::Inside
    );
}

#[test]
fn a_file_mutation_names_more_than_one_path_so_none_of_them_is_reported() {
    let refused = TargetError::TypedMutationRequired(tool("patch_file"));
    assert_eq!(
        classify_permission_target(Err(&refused), Path::new("/w")),
        TargetClass::Unknown
    );
}

#[test]
fn a_target_refused_for_leaving_the_workspace_says_so_without_being_resolved() {
    let outside = TargetError::Resolve(ResolveError::PathOutsideWorkspace("/etc".into()));
    assert_eq!(
        classify_permission_target(Err(&outside), Path::new("/w")),
        TargetClass::Outside
    );
    let empty = TargetError::Resolve(ResolveError::Empty);
    assert_eq!(
        classify_permission_target(Err(&empty), Path::new("/w")),
        TargetClass::Unknown
    );
}

#[test]
fn what_let_a_call_through_is_credited_to_the_authority_that_did() {
    assert_eq!(
        source_of(&PermissionOutcome::admitted(direct_authority()), PermissionMode::Ask),
        "direct_only"
    );
    assert_eq!(
        source_of(
            &PermissionOutcome::admitted(shell_authority(ShellAuthorizationSource::InteractiveAlways)),
            PermissionMode::Ask
        ),
        "interactive_always"
    );
}

#[test]
fn a_call_nothing_in_particular_allowed_is_credited_to_the_mode_it_ran_under() {
    let admitted = PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary);
    assert_eq!(source_of(&admitted, PermissionMode::Ask), "interactive_or_rule");
    assert_eq!(source_of(&admitted, PermissionMode::Auto), "auto_or_rule");
    assert_eq!(source_of(&admitted, PermissionMode::Yolo), "yolo");
    assert_eq!(
        permission_outcome_source(&admitted, PermissionMode::Ask, 1).label(),
        "session_grant_or_rule"
    );
}

#[test]
fn a_refusal_the_tool_itself_caused_is_told_apart_from_one_a_person_gave() {
    assert_eq!(
        source_of(&PermissionOutcome::tool_failure("no"), PermissionMode::Ask),
        "tool_failure"
    );
    assert_eq!(
        source_of(
            &PermissionOutcome::refused(DenialReason::UserDenied),
            PermissionMode::Ask
        ),
        "denied"
    );
}

#[test]
fn how_durably_a_person_answered_is_what_the_decision_is_called() {
    let asked = |approval| PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::Ordinary,
        human_approval: approval,
        feedback: None,
        auto_review: None,
    };
    assert_eq!(
        permission_decision_name(&asked(HumanApprovalProvenance::Always)),
        "always"
    );
    assert_eq!(permission_decision_name(&asked(HumanApprovalProvenance::Once)), "once");
    assert_eq!(
        permission_decision_name(&PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary)),
        "once"
    );
    assert_eq!(
        permission_decision_name(&PermissionOutcome::refused(DenialReason::AutoDenied)),
        "deny"
    );
    assert_eq!(
        permission_decision_name(&PermissionOutcome::refused(DenialReason::PolicyDenied)),
        "policy_denied"
    );
    assert_eq!(
        permission_decision_name(&PermissionOutcome::refused(DenialReason::PermissionRequired)),
        "permission_required"
    );
}

#[test]
fn asking_about_a_call_and_hearing_back_are_both_written_down() {
    let (tracer, sink) = traced();
    let call = call("r-call", "read_file", "{}");
    let outcome = block_on(request_tool_permission_traced(
        &trace(&tracer, &call, PermissionMode::Ask),
        async { Ok(PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary)) },
    ))
    .expect("a decision nothing failed to make");
    assert!(!outcome.is_denied());
    let written = sink.written();
    assert!(written.contains("permission_requested"));
    assert!(written.contains("outside_workspace=false"));
    assert!(written.contains("decision=once approval_source=interactive_or_rule"));
}

#[test]
fn a_refusal_the_tool_explains_is_recorded_with_how_much_it_had_to_say() {
    let (tracer, sink) = traced();
    let call = call("r-call", "read_file", "{}");
    block_on(request_tool_permission_traced(
        &trace(&tracer, &call, PermissionMode::Ask),
        async { Ok(PermissionOutcome::tool_failure("nope")) },
    ))
    .expect("a decision nothing failed to make");
    assert!(sink.written().contains("decision=tool_failure"));
    assert!(sink.written().contains("model_output_bytes=4"));
}

#[test]
fn a_target_the_tool_can_explain_becomes_something_the_model_is_told() {
    let (tracer, sink) = traced();
    let call = call("r-call", "read_file", "{}");
    let outcome = block_on(request_tool_permission_traced(
        &trace(&tracer, &call, PermissionMode::Ask),
        async {
            Err(PermissionRequestFailedError::Target(TargetError::Resolve(
                ResolveError::PathOutsideWorkspace("/etc".into()),
            )))
        },
    ))
    .expect("a failure the model is told about is not a failure of the turn");
    let PermissionOutcome::Refused { tool_failure, .. } = &outcome else {
        panic!("a resolution failure refuses the call");
    };
    assert!(
        tool_failure
            .as_deref()
            .expect("a message for the model")
            .contains("Path is outside the workspace")
    );
    assert!(sink.written().contains("permission_target_resolution_error"));
}

#[test]
fn a_failure_the_model_cannot_be_told_about_stops_the_turn_instead() {
    let (tracer, sink) = traced();
    let call = call("r-call", "read_file", "{}");
    let failed = block_on(request_tool_permission_traced(
        &trace(&tracer, &call, PermissionMode::Ask),
        async { Err(PermissionRequestFailedError::PreparedFileMutationUnavailable) },
    ));
    assert!(matches!(
        failed,
        Err(PermissionRequestFailedError::PreparedFileMutationUnavailable)
    ));
    assert!(sink.written().contains("permission_error"));
}

/// Everything a session was told about the grants a turn kept.
#[derive(Default)]
struct Told {
    retained: Mutex<Vec<String>>,
    announced: Mutex<Vec<String>>,
}

impl Told {
    fn lines(names: &Mutex<Vec<String>>) -> Vec<String> {
        names.lock().expect("a lock nothing poisoned").clone()
    }
}

#[async_trait(?Send)]
impl GrantPropagation for Told {
    async fn retain(&self, grant: &SessionGrant) {
        self.retained.lock().expect("a lock nothing poisoned").push(format!(
            "{}:{}",
            grant.permission.as_str(),
            grant.pattern.as_str()
        ));
    }

    async fn announce(&self, grant: &SessionGrant) {
        self.announced
            .lock()
            .expect("a lock nothing poisoned")
            .push(grant.permission.as_str().to_owned());
    }
}

/// A host with one fixed answer about every call.
struct Says(Result<ToolCallValidation, ToolInquiryFailedError>);

#[async_trait(?Send)]
impl ToolCallValidator for Says {
    async fn validate(&self, _call: &ToolCall) -> Result<ToolCallValidation, ToolInquiryFailedError> {
        self.0.clone()
    }
}

#[async_trait(?Send)]
impl ToolAvailability for Says {
    async fn unavailable(&self, _call: &ToolCall) -> Result<Option<String>, ToolInquiryFailedError> {
        match &self.0 {
            Ok(ToolCallValidation::Failure(reason)) => Ok(Some(reason.clone())),
            Ok(_) => Ok(None),
            Err(failed) => Err(failed.clone()),
        }
    }
}

fn identity(name: &str, arguments: &serde_json::Value) -> CallPermissionIdentity {
    CallPermissionIdentity::of(&registry(), &tool(name), arguments)
}

#[test]
fn answering_always_about_a_file_keeps_everything_the_prompt_offered() {
    let mut grants = SessionGrants::new();
    let told = Told::default();
    let arguments = serde_json::json!({ "path": "/w/src/main.rs" });
    block_on(apply_initial_session_grants(
        &mut grants,
        &told,
        &identity("read_file", &arguments),
        "/w/src/main.rs",
        &GrantBreadth::Workspace(DirectoryTreePattern::for_directory(Path::new("/w"))),
    ));

    assert!(grants.allows(&tool("read_file"), "/w/anything"));
    assert!(grants.allows(&tool("write_file"), "/w/anything"));
    assert_eq!(Told::lines(&told.retained).len(), grants.grants().len());
}

#[test]
fn answering_about_a_command_never_widens_the_sandbox_along_with_it() {
    let mut grants = SessionGrants::new();
    let told = Told::default();
    let arguments = serde_json::json!({ "action": "exec", "command": "git status" });
    block_on(apply_initial_session_grants(
        &mut grants,
        &told,
        &identity("terminal", &arguments),
        "/w::git status",
        &GrantBreadth::ThisTargetOnly,
    ));

    assert_eq!(Told::lines(&told.announced), ["bash"]);
    assert!(
        grants
            .grants()
            .iter()
            .all(|grant| grant.permission.as_str() != "sandbox")
    );
}

#[test]
fn replaying_a_frozen_change_announces_only_what_the_turn_did_not_have() {
    let mut grants = SessionGrants::new();
    let told = Told::default();
    let frozen = [
        SessionGrant::new("edit", "/w/**"),
        SessionGrant::new("edit", "/w/src/main.rs"),
    ];
    block_on(apply_frozen_file_mutation_session_grants(&mut grants, &told, &frozen));

    assert_eq!(grants.grants().len(), 1);
    assert_eq!(Told::lines(&told.announced), ["edit"]);
}

#[test]
fn a_set_assembled_to_decide_with_tells_the_session_nothing() {
    let mut grants = SessionGrants::new();
    append_frozen_file_mutation_grants(&mut grants, &[SessionGrant::new("edit", "/w/**")]);

    assert!(grants.allows(&tool("write_file"), "/w/src/main.rs"));
}

#[test]
fn a_call_the_host_will_not_register_is_refused_in_the_hosts_own_words() {
    let says = Says(Ok(ToolCallValidation::Failure("no such mode".to_owned())));
    let refused = block_on(registered_tool_validation_failure(
        Some(&says),
        &call("r-call", "terminal", "{}"),
    ))
    .expect("a host that answered")
    .expect("a refusal");

    assert_eq!(refused.status, ToolExecutionStatus::Failure);
    assert_eq!(refused.model_output, "no such mode");
}

#[test]
fn a_name_the_host_does_not_know_is_left_for_somebody_else_to_refuse() {
    let says = Says(Ok(ToolCallValidation::NotRegistered));
    let nothing = block_on(registered_tool_validation_failure(
        Some(&says),
        &call("r-call", "terminal", "{}"),
    ))
    .expect("a host that answered");

    assert!(nothing.is_none());
}

#[test]
fn a_call_the_provider_already_ran_is_not_one_this_host_validates() {
    let says = Says(Ok(ToolCallValidation::Failure("no such mode".to_owned())));
    let upstream = ToolCall {
        provenance: Provenance::ProviderExecuted {
            result: "done".to_owned(),
        },
        ..call("r-call", "terminal", "{}")
    };

    assert!(
        block_on(registered_tool_validation_failure(Some(&says), &upstream))
            .expect("a host that answered")
            .is_none()
    );
    assert!(
        block_on(tool_availability_failure(Some(&says), &upstream))
            .expect("a host that answered")
            .is_none()
    );
}

#[test]
fn a_host_with_no_opinion_about_calls_refuses_none_of_them() {
    assert!(
        block_on(registered_tool_validation_failure(
            None,
            &call("r-call", "terminal", "{}")
        ))
        .expect("a host that answered")
        .is_none()
    );
    assert!(
        block_on(tool_availability_failure(None, &call("r-call", "terminal", "{}")))
            .expect("a host that answered")
            .is_none()
    );
}

#[test]
fn a_tool_that_cannot_be_reached_says_so_instead_of_running() {
    let says = Says(Ok(ToolCallValidation::Failure(
        "the server is not connected".to_owned(),
    )));
    let unavailable = block_on(tool_availability_failure(
        Some(&says),
        &call("r-call", "terminal", "{}"),
    ))
    .expect("a host that answered")
    .expect("a refusal");

    assert_eq!(unavailable.model_output, "the server is not connected");
}

#[test]
fn a_host_that_could_not_say_is_not_read_as_having_said_yes() {
    let says = Says(Err(ToolInquiryFailedError::new("the registry is being rebuilt")));

    assert!(
        block_on(registered_tool_validation_failure(
            Some(&says),
            &call("r-call", "terminal", "{}")
        ))
        .is_err()
    );
    assert!(
        block_on(tool_availability_failure(
            Some(&says),
            &call("r-call", "terminal", "{}")
        ))
        .is_err()
    );
}

fn answered_with(calls: Vec<ToolCall>) -> ProviderCompletion {
    ProviderCompletion {
        tool_calls: calls,
        finish_reason: Some(trogonai_harness_types::FinishReason::ToolCalls),
        ..ProviderCompletion::default()
    }
}

#[test]
fn an_answer_whose_calls_all_add_up_is_not_refused() {
    assert!(RefusedCalls::of(&answered_with(vec![call("one", "read_file", "{}")])).is_none());
}

#[test]
fn an_answer_that_asked_for_nothing_has_no_calls_to_refuse() {
    assert!(RefusedCalls::of(&answered_with(Vec::new())).is_none());
}

#[test]
fn two_calls_that_cannot_be_told_apart_are_refused_together() {
    let refused = RefusedCalls::of(&answered_with(vec![
        call("one", "read_file", "{}"),
        call("one", "read_file", "{}"),
    ]))
    .expect("calls that will not run");

    assert_eq!(refused, RefusedCalls::DuplicateIdentity);
    assert_eq!(refused.outcome(), PromptOutcome::DuplicateToolIdentity);
    assert_eq!(refused.fault(), "duplicate");
    assert!(refused.provenance().is_none());
    assert!(!refused.closes_rows_as_malformed_arguments());
}

#[test]
fn a_call_named_too_long_to_write_down_names_the_field_it_failed_on() {
    let oversized = "n".repeat(trogonai_harness_types::MAX_CONVERSATION_IDENTITY_BYTES + 1);
    let refused =
        RefusedCalls::of(&answered_with(vec![call(&oversized, "read_file", "{}")])).expect("calls that will not run");

    assert_eq!(refused, RefusedCalls::UnstorableIdentity(IdentityField::Id));
    assert_eq!(refused.outcome(), PromptOutcome::UnstorableToolIdentity);
    assert_eq!(refused.fault(), "too_long");
    assert_eq!(refused.field(), Some("id"));
    assert!(refused.provenance().is_none());
    assert!(!refused.closes_rows_as_malformed_arguments());
}

#[test]
fn a_result_the_provider_reported_that_does_not_add_up_is_refused() {
    let answer = ProviderCompletion {
        provider_result_fault: Some(ProviderResultFault::Unmatched),
        ..answered_with(vec![call("one", "read_file", "{}")])
    };
    let refused = RefusedCalls::of(&answer).expect("calls that will not run");

    assert_eq!(refused, RefusedCalls::ProviderResult(ProviderResultFault::Unmatched));
    assert_eq!(refused.outcome(), PromptOutcome::MalformedProviderResult);
    assert_eq!(refused.provenance(), Some("provider_executed"));
    assert!(!refused.closes_rows_as_malformed_arguments());
}

#[test]
fn arguments_the_provider_already_ran_on_and_nobody_can_read_close_their_own_rows() {
    let refused = RefusedCalls::of(&answered_with(vec![ToolCall::provider_executed(
        ToolCallId::new("one").expect("a static call id"),
        tool("read_file"),
        "{not json".to_owned(),
        "already done".to_owned(),
    )]))
    .expect("calls that will not run");

    assert_eq!(refused, RefusedCalls::ProviderArguments);
    assert_eq!(refused.outcome(), PromptOutcome::MalformedProviderToolArguments);
    assert_eq!(refused.fault(), "malformed_json");
    assert_eq!(refused.provenance(), Some("provider_executed"));
    assert!(refused.closes_rows_as_malformed_arguments());
}

#[test]
fn an_answer_that_never_completed_is_refused_somewhere_else() {
    let answer = ProviderCompletion {
        finish_reason: None,
        ..answered_with(vec![call("one", "read_file", "{}"), call("one", "read_file", "{}")])
    };

    assert!(RefusedCalls::of(&answer).is_none());
}

#[test]
fn a_tool_that_refused_itself_says_so_in_its_own_words() {
    let outcome = PermissionOutcome::Refused {
        denial: DenialReason::PolicyDenied,
        requirement: None,
        tool_failure: Some("the path is outside the workspace".to_owned()),
        feedback: None,
        auto_review: None,
        rule: None,
    };

    let verdict = GroupedCallVerdict::of(&outcome);

    assert_eq!(
        verdict,
        GroupedCallVerdict::Preflight("the path is outside the workspace".to_owned())
    );
    assert_eq!(verdict.status_label(), None);
}

#[test]
fn a_call_a_rule_refused_carries_the_reason_it_was_refused_for() {
    let verdict = GroupedCallVerdict::of(&PermissionOutcome::refused(DenialReason::PermissionRequired));

    assert_eq!(verdict, GroupedCallVerdict::Denied(DenialReason::PermissionRequired));
    assert_eq!(verdict.status_label(), Some("Permission required"));
}

#[test]
fn a_call_nobody_had_to_be_asked_about_runs_without_recording_anything() {
    let verdict = GroupedCallVerdict::of(&PermissionOutcome::admitted(ToolExecutionAuthority::Ordinary));

    assert_eq!(verdict, GroupedCallVerdict::Runs { records_grant: false });
}

#[test]
fn a_call_a_person_allowed_for_good_records_that_before_it_runs() {
    let outcome = PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::Ordinary,
        human_approval: HumanApprovalProvenance::Always,
        feedback: None,
        auto_review: None,
    };

    assert_eq!(
        GroupedCallVerdict::of(&outcome),
        GroupedCallVerdict::Runs { records_grant: true }
    );
}

#[test]
fn a_call_a_person_allowed_once_records_nothing_for_later() {
    let outcome = PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::Ordinary,
        human_approval: HumanApprovalProvenance::Once,
        feedback: None,
        auto_review: None,
    };

    assert_eq!(
        GroupedCallVerdict::of(&outcome),
        GroupedCallVerdict::Runs { records_grant: false }
    );
}

#[test]
fn a_call_admitted_under_a_re_checked_authority_does_not_belong_in_a_group() {
    let outcome = PermissionOutcome::admitted(direct_authority());

    assert_eq!(GroupedCallVerdict::of(&outcome), GroupedCallVerdict::Ungroupable);
}

#[test]
fn a_row_opens_now_only_when_neither_reason_to_wait_holds() {
    let registry = registry();
    let exec = serde_json::json!({"action": "exec", "command": "pwd"});
    let read = serde_json::json!({"path": "note.txt"});

    assert!(tool_row_opens_now(
        &registry,
        &tool("terminal"),
        &exec,
        PermissionMode::Ask,
        ScopeKind::Interactive,
    ));
    assert!(
        !tool_row_opens_now(
            &registry,
            &tool("terminal"),
            &exec,
            PermissionMode::Auto,
            ScopeKind::Interactive,
        ),
        "a command approved without asking shows its notice before its row"
    );
    assert!(
        !tool_row_opens_now(
            &registry,
            &tool("web_fetch"),
            &read,
            PermissionMode::Ask,
            ScopeKind::Interactive,
        ),
        "a tool whose prompt is where the call begins opens no row before it"
    );
}

#[test]
fn a_shell_request_needs_a_command_authority_whatever_else_it_looks_like() {
    let required = RequiredAuthority::of(&tool("terminal"), true, false);
    assert_eq!(required, RequiredAuthority::Command);
    assert!(required.check(&ToolExecutionAuthority::Ordinary).is_err());
    assert!(required.check(&direct_authority()).is_ok());
}

#[test]
fn a_change_to_a_file_needs_the_proof_its_targets_were_evaluated() {
    let required = RequiredAuthority::of(&tool("write_file"), false, true);
    assert_eq!(required, RequiredAuthority::FileMutation);
    assert!(required.check(&ToolExecutionAuthority::Ordinary).is_err());
}

#[test]
fn a_look_at_images_takes_either_the_paths_or_nothing() {
    let required = RequiredAuthority::of(&tool("vision"), false, false);
    assert_eq!(required, RequiredAuthority::Vision);
    assert!(required.check(&ToolExecutionAuthority::Ordinary).is_ok());
    assert!(required.check(&direct_authority()).is_err());
}

#[test]
fn everything_else_needs_nothing_rechecked() {
    let required = RequiredAuthority::of(&tool("read_file"), false, false);
    assert_eq!(required, RequiredAuthority::Ordinary);
    assert!(required.check(&ToolExecutionAuthority::Ordinary).is_ok());
    assert_eq!(
        required
            .check(&direct_authority())
            .expect_err("an ordinary call cannot act under a command authority")
            .required,
        RequiredAuthority::Ordinary
    );
}

#[test]
fn a_rule_that_keeps_refusing_variations_of_a_call_says_how_often_it_has() {
    let mut escalation = IdenticalFailureEscalationState::default();
    let rule = |pattern| Some(trogonai_harness_contracts::DenyingRule::new("bash", pattern, None));
    let attempt = |id: &str, arguments: &str| {
        ToolCall::local(
            trogonai_harness_types::ToolCallId::new(id).expect("a static call id"),
            trogonai_harness_types::ToolName::new("run_command").expect("a static tool name"),
            arguments.to_owned(),
        )
    };
    let refused_this_turn = |body: &str| {
        let body: serde_json::Value = serde_json::from_str(body).expect("a refusal is one JSON body");
        body["error"]
            .get("refused_this_turn")
            .and_then(serde_json::Value::as_u64)
    };
    let policy = trogonai_harness_contracts::DenialReason::PolicyDenied;

    let first = denied_output(
        &attempt("c1", r#"{"command":"git push"}"#),
        policy,
        rule("git push *"),
        &mut escalation,
    );
    let varied = denied_output(
        &attempt("c2", r#"{"command":"git push -f"}"#),
        policy,
        rule("git push *"),
        &mut escalation,
    );
    let other = denied_output(
        &attempt("c3", r#"{"command":"rm x"}"#),
        policy,
        rule("rm *"),
        &mut escalation,
    );
    let unnamed = denied_output(
        &attempt("c4", "{}"),
        trogonai_harness_contracts::DenialReason::UserDenied,
        None,
        &mut escalation,
    );

    assert_eq!(refused_this_turn(&first), None, "a first refusal is not a repeat");
    assert_eq!(refused_this_turn(&varied), Some(2), "different arguments, same rule");
    assert_eq!(refused_this_turn(&other), None, "another rule counts on its own");
    assert_eq!(
        refused_this_turn(&unnamed),
        None,
        "a refusal no rule made is not counted"
    );
}
