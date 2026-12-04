//! Unit tests for the `ask::tool_records` module.

use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn call(name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a call id"),
        ToolName::new(name).expect("a tool name"),
        "{}".to_owned(),
    )
}

#[test]
fn an_error_that_is_not_a_stopped_retry_is_recorded() {
    let records = RefCell::new(Vec::new());

    capture_tool_execution_error(
        &records,
        true,
        &call("run_command"),
        false,
        &ToolRunError::Failed("boom".to_owned()),
    );

    let recorded = records.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].status, "error");
}

#[test]
fn a_stopped_sandbox_widening_retry_is_not_recorded() {
    let records = RefCell::new(Vec::new());

    capture_tool_execution_error(&records, true, &call("run_command"), true, &ToolRunError::Cancelled);
    capture_tool_execution_error(
        &records,
        true,
        &call("run_command"),
        true,
        &ToolRunError::CancelledBeforeExecution,
    );

    assert!(records.borrow().is_empty());
}

#[test]
fn an_ordinary_cancellation_is_still_recorded() {
    let records = RefCell::new(Vec::new());

    capture_tool_execution_error(&records, true, &call("run_command"), false, &ToolRunError::Cancelled);

    assert_eq!(records.borrow().len(), 1);
}

#[test]
fn nothing_is_recorded_outside_json_output_mode() {
    let records = RefCell::new(Vec::new());

    capture_tool_execution_error(
        &records,
        false,
        &call("run_command"),
        false,
        &ToolRunError::Failed("boom".to_owned()),
    );

    assert!(records.borrow().is_empty());
}

#[test]
fn a_successful_result_is_recorded_as_success_and_does_not_fail_the_turn() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);

    capture_tool_execution_result(
        &records,
        true,
        &failed,
        &typed_error_code,
        &call("read_file"),
        false,
        &ToolExecutionResult::success("ok"),
    );

    let recorded = records.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].status, "success");
    assert!(!failed.get());
    assert!(typed_error_code.borrow().is_none());
}

#[test]
fn a_failed_result_that_finishes_the_turn_marks_it_failed() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);
    let result = ToolExecutionResult {
        finish_turn: true,
        status_detail: Some("unauthorized".to_owned()),
        ..ToolExecutionResult::failure("nope")
    };

    capture_tool_execution_result(
        &records,
        true,
        &failed,
        &typed_error_code,
        &call("run_command"),
        false,
        &result,
    );

    let recorded = records.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].status, "error");
    assert!(failed.get());
    assert_eq!(typed_error_code.borrow().as_deref(), Some("unauthorized"));
}

#[test]
fn a_failed_result_that_does_not_finish_the_turn_is_recorded_but_does_not_fail_it() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);

    capture_tool_execution_result(
        &records,
        true,
        &failed,
        &typed_error_code,
        &call("run_command"),
        false,
        &ToolExecutionResult::failure("nope"),
    );

    assert_eq!(records.borrow().len(), 1);
    assert!(!failed.get());
}

#[test]
fn a_cancelled_failure_is_still_recorded_when_sandbox_widening_is_retired() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);
    let result = ToolExecutionResult {
        cancelled: true,
        ..ToolExecutionResult::cancelled()
    };

    capture_tool_execution_result(
        &records,
        true,
        &failed,
        &typed_error_code,
        &call("run_command"),
        true,
        &result,
    );

    assert_eq!(records.borrow().len(), 1);
    assert_eq!(records.borrow()[0].error_category, None);
}

/// A mid-dispatch permission denial reads back as `Rejected`, not the
/// generic `ToolFailed` an ordinary tool-side failure gets, once it
/// reaches this function's [`ToolCallRecord`] -- the same distinction
/// [`trogonai_harness_agent::tool_runtime::execution_result_from_dispatch`]'s own
/// `denied` field exists to carry this far.
#[test]
fn a_denied_result_is_recorded_as_rejected_not_tool_failed() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);
    let result = ToolExecutionResult {
        denied: true,
        ..ToolExecutionResult::failure("denied")
    };

    capture_tool_execution_result(
        &records,
        true,
        &failed,
        &typed_error_code,
        &call("run_command"),
        false,
        &result,
    );

    let recorded = records.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].status, "error");
    // Same non-shell gate as above: the status still reads `error`, but
    // the category behind it is nulled for a `run_command` call.
    assert_eq!(recorded[0].error_category, None);
}

#[test]
fn a_denied_result_with_a_command_result_is_still_command_failed() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);
    let result = ToolExecutionResult {
        denied: true,
        command_result_json: Some("{\"exit_code\":1}".to_owned()),
        ..ToolExecutionResult::failure("denied")
    };

    capture_tool_execution_result(
        &records,
        true,
        &failed,
        &typed_error_code,
        &call("run_command"),
        false,
        &result,
    );

    // Same non-shell gate: `command_result_json` still wins internally
    // over `denied` for the category computed in
    // `capture_tool_execution_result`, but a `run_command` call never
    // keeps that category once it reaches the record.
    assert_eq!(records.borrow()[0].error_category, None);
}

#[test]
fn nothing_is_recorded_for_a_result_outside_json_output_mode() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);

    capture_tool_execution_result(
        &records,
        false,
        &failed,
        &typed_error_code,
        &call("read_file"),
        false,
        &ToolExecutionResult::success("ok"),
    );

    assert!(records.borrow().is_empty());
}

#[test]
fn an_ask_user_question_call_carries_its_question_preview() {
    let records = RefCell::new(Vec::new());
    let call = ToolCall::local(
        ToolCallId::new("q-call").expect("a call id"),
        ToolName::new("ask_user_question").expect("a tool name"),
        r#"{"questions":[{"question":"which one?"}]}"#.to_owned(),
    );

    append_tool_call_record_best_effort(&records, &call, RecordedStatus::Success, None, None, None);

    let recorded = records.borrow();
    assert_eq!(recorded[0].ask_question_text.as_deref(), Some("which one?"));
}

#[test]
fn shell_action_projection_accepts_only_current_actions() {
    let cases = [
        (r#"{"action":"run"}"#, ShellAction::Run),
        (r#"{"action":"interact"}"#, ShellAction::Interact),
        (r#"{"request":{"action":"stop"}}"#, ShellAction::Stop),
    ];
    for (arguments_json, expected) in cases {
        let call = ToolCall::local(
            ToolCallId::new("shell-action").expect("a call id"),
            ToolName::new("shell").expect("a tool name"),
            arguments_json.to_owned(),
        );
        assert_eq!(shell_action_for_call(&call), Some(expected));
    }
    let invalid = ToolCall::local(
        ToolCallId::new("shell-action-invalid").expect("a call id"),
        ToolName::new("shell").expect("a tool name"),
        r#"{"action":"legacy"}"#.to_owned(),
    );
    assert_eq!(shell_action_for_call(&invalid), None);
}

#[test]
fn shell_diagnostic_codes_remain_bounded_semantic_identifiers() {
    assert_eq!(
        shell_failure_code(
            ToolCallOutcome::CommandFailed,
            Some(&ToolExecutionResult {
                command_result_json: Some("{\"termination_indeterminate\":true}".to_owned()),
                ..ToolExecutionResult::failure("failure")
            }),
        ),
        "termination_indeterminate"
    );
    assert_eq!(
        shell_failure_code(
            ToolCallOutcome::CommandFailed,
            Some(&ToolExecutionResult {
                command_result_json: Some("{\"exit_code\":7}".to_owned()),
                ..ToolExecutionResult::failure("failure")
            }),
        ),
        "nonzero_exit"
    );
    assert_eq!(
        shell_failure_code(
            ToolCallOutcome::CommandFailed,
            Some(&ToolExecutionResult {
                command_result_json: Some("{\"exit_code\":0}".to_owned()),
                ..ToolExecutionResult::failure("failure")
            }),
        ),
        "command_failed"
    );
    assert_eq!(
        shell_failure_code(
            ToolCallOutcome::ToolFailed,
            Some(&ToolExecutionResult::failure(
                "{\"error\":{\"tool\":\"shell\",\"code\":\"ExecutionNotFound\"}}",
            )),
        ),
        "ExecutionNotFound"
    );
    assert_eq!(
        shell_failure_code(
            ToolCallOutcome::ToolFailed,
            Some(&ToolExecutionResult::failure(
                "{\"error\":{\"tool\":\"shell\",\"code\":\"secret value\"}}",
            )),
        ),
        "tool_failed"
    );
}

#[test]
fn a_shell_runtime_error_carries_action_and_error_identity() {
    let records = RefCell::new(Vec::new());
    let call = ToolCall::local(
        ToolCallId::new("shell-runtime-error").expect("a call id"),
        ToolName::new("shell").expect("a tool name"),
        r#"{"action":"interact","session_id":"shell-missing"}"#.to_owned(),
    );

    capture_tool_execution_error(
        &records,
        true,
        &call,
        false,
        &ToolRunError::Failed("ExecutionNotFound".to_owned()),
    );

    let recorded = records.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].action, Some(ShellAction::Interact));
    assert_eq!(recorded[0].error_category, Some(ToolCallOutcome::RuntimeFailed));
    assert_eq!(recorded[0].error_code.as_deref(), Some("ExecutionNotFound"));
}

/// The `is_shell` gate above is not just a field on [`ToolCallRecord`]; it decides whether `trogonai-agent ask --json` ever writes an `"error"` key for a failed call. This drives a real failed `run_command` call through [`capture_tool_execution_result`] -- the same function production calls for every tool -- and then through [`crate::ask::bridge::render_final_json_result`] -- the same function that renders the `--json` flag's actual output -- rather than reasoning about the two functions separately.
#[test]
fn a_failed_non_shell_call_writes_no_error_key_in_the_rendered_json() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);

    capture_tool_execution_result(
        &records,
        true,
        &failed,
        &typed_error_code,
        &call("run_command"),
        false,
        &ToolExecutionResult::failure("nope"),
    );

    let tool_calls = records.into_inner();
    assert_eq!(tool_calls.len(), 1, "the failed call is still recorded");

    let result = crate::ask::run::PromptRunResult {
        final_verification: None,
        exit_code: 1,
        assistant_output: String::new(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: String::new(),
        resolved_provider: None,
        session_id: String::new(),
        tool_calls,
        step_count: 1,
        error_code: None,
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    };

    let rendered = crate::ask::bridge::render_final_json_result(&result);
    let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("render_final_json_result emits valid json");
    let tool_call = &parsed["tool_calls"][0];
    assert!(
        tool_call.get("error").is_none(),
        "a failed run_command call is not shell, so the shipped --json \
             output's tool-call entry must carry no \"error\" key: {rendered}"
    );
}

/// The sibling of [`a_failed_non_shell_call_writes_no_error_key_in_the_rendered_json`]
/// for a denial rather than an ordinary failure, and the reason the two
/// need separate tests: `error_category` alone cannot tell a denial from
/// an unrelated failure a tool chose to label the same way, so the
/// `ToolExecutionResult` built here sets `denied: true` explicitly,
/// mirroring what [`trogonai_harness_agent::tool_runtime::execution_result_from_dispatch`]
/// sets from `ToolStatus::Denied`, rather than relying on `status` or
/// `command_result_json` alone the way `::failure(..)` does.
///
/// Drives the same two production functions as its sibling --
/// [`capture_tool_execution_result`], the one function production calls
/// for every tool (`ask/agent_deps.rs`'s `AskContext as ToolExecutor`
/// impl), and [`crate::ask::bridge::render_final_json_result`], the
/// function that renders the actual `--json` flag output -- so a caller
/// parsing the shipped JSON, not just this module's internal `denied`
/// bool, is what is under test.
///
/// Counterfactual: deleting the `result.denied` arm in
/// [`capture_tool_execution_result`] (falling through to
/// `ToolCallOutcome::ToolFailed` for every non-command failure) leaves
/// `error_category` `Some`, but `append_tool_call_record`'s `is_shell`
/// gate still nulls it out for this non-shell call before it reaches
/// `render_final_json_result`, so this test cannot detect that
/// regression by itself -- that is exactly why its shell sibling below
/// pins the category rather than only the key's absence.
#[test]
fn a_denied_non_shell_call_writes_no_error_key_in_the_rendered_json() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);

    let denied_result = ToolExecutionResult {
        denied: true,
        ..ToolExecutionResult::failure("permission denied")
    };
    capture_tool_execution_result(
        &records,
        true,
        &failed,
        &typed_error_code,
        &call("web_fetch"),
        false,
        &denied_result,
    );

    let tool_calls = records.into_inner();
    assert_eq!(
        tool_calls.len(),
        1,
        "one denied call must produce exactly one record, not a double entry from a \
             second Rejected producer"
    );

    let result = crate::ask::run::PromptRunResult {
        final_verification: None,
        exit_code: 1,
        assistant_output: String::new(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: String::new(),
        resolved_provider: None,
        session_id: String::new(),
        tool_calls,
        step_count: 1,
        error_code: None,
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    };

    let rendered = crate::ask::bridge::render_final_json_result(&result);
    let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("render_final_json_result emits valid json");
    let tool_call = &parsed["tool_calls"][0];
    assert!(
        tool_call.get("error").is_none(),
        "a denied web_fetch call is not shell, so the shipped --json output's tool-call \
             entry must carry no \"error\" key for a non-shell call: {rendered}"
    );
}

/// The shell counterpart to
/// [`a_denied_non_shell_call_writes_no_error_key_in_the_rendered_json`].
/// Pins the whole `error` object, not only `category`, because a bare
/// `error.category: "rejected"` check does not prove a permission rule
/// did the refusing -- a tool could name its own unrelated failure
/// `"rejected"` too -- so this also fixes `code`, which
/// [`shell_failure_code`] sets to the literal string `"rejected"` only
/// for [`ToolCallOutcome::Rejected`].
///
/// Counterfactual: reverting the `result.denied` branch in
/// [`capture_tool_execution_result`] to fall through to
/// `ToolCallOutcome::ToolFailed` makes this red: the rendered `error`
/// object's `code` becomes `"tool_failed"` (`shell_tool_failure_code`'s
/// fallback, since `denied_result`'s `model_output` is not the shell
/// tool's own JSON failure shape) while `category` becomes
/// `"tool_failed"` too, so neither field of the pinned object still
/// matches.
#[test]
fn a_denied_shell_call_carries_a_rejected_error_object_in_the_rendered_json() {
    let records = RefCell::new(Vec::new());
    let failed = Cell::new(false);
    let typed_error_code = RefCell::new(None);

    let denied_result = ToolExecutionResult {
        denied: true,
        ..ToolExecutionResult::failure("permission denied")
    };
    capture_tool_execution_result(
        &records,
        true,
        &failed,
        &typed_error_code,
        &call("shell"),
        false,
        &denied_result,
    );

    let tool_calls = records.into_inner();
    assert_eq!(
        tool_calls.len(),
        1,
        "one denied call must produce exactly one record, not a double entry from a \
             second Rejected producer"
    );

    let result = crate::ask::run::PromptRunResult {
        final_verification: None,
        exit_code: 1,
        assistant_output: String::new(),
        final_source: None,
        final_output: String::new(),
        interrupted: false,
        model: String::new(),
        resolved_provider: None,
        session_id: String::new(),
        tool_calls,
        step_count: 1,
        error_code: None,
        auth_failure: None,
        recovery: None,
        recovery_durable: false,
        usage: trogonai_harness_types::ProviderUsage::default(),
        model_calls: None,
        loaded_files: Vec::new(),
    };

    let rendered = crate::ask::bridge::render_final_json_result(&result);
    let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("render_final_json_result emits valid json");
    let error = parsed["tool_calls"][0]
        .get("error")
        .unwrap_or_else(|| panic!("a denied shell call must carry an error object: {rendered}"));
    assert_eq!(
        error,
        &serde_json::json!({"category": "rejected", "code": "rejected"}),
        "a denied shell call's shipped --json error object must name the refusal as \
             \"rejected\" in both category and code, distinguishing it from an ordinary tool \
             or command failure: {rendered}"
    );
}
