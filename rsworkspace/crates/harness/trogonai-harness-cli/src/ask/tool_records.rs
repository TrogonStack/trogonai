//! Tool-call capture for `trogonai-agent ask --json`.
//!
//! Execution appends records to the buffer drained by
//! [`crate::ask::run::AskContext::take_tool_call_records`] at the end of a run. This summary is
//! separate from ACP progress: ACP streams each call outcome directly rather than buffering an end-
//! of-run JSON document.

use std::cell::{Cell, RefCell};

use trogonai_harness_agent::parallel_execution::ToolRunError;
use trogonai_harness_agent::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};
use trogonai_harness_tooling::ToolCallOutcome;
use trogonai_harness_types::ToolCall;

use crate::ask::agent_deps::question_text_for_ask_call;
use crate::ask::run::{ShellAction, ToolCallRecord};

/// What a captured record's `status` field says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordedStatus {
    Success,
    Error,
}

impl RecordedStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
        }
    }
}

/// Reads a shell call's action from its JSON arguments.
fn shell_action_for_call(call: &ToolCall) -> Option<ShellAction> {
    if !trogonai_harness_types::command_tool::is_shell_tool(call.name.as_str()) {
        return None;
    }
    let parsed = serde_json::from_str::<serde_json::Value>(&call.arguments_json).ok()?;
    let request = parsed
        .get("request")
        .and_then(serde_json::Value::as_object)
        .or_else(|| parsed.as_object())?;
    match request.get("action")?.as_str()? {
        "run" => Some(ShellAction::Run),
        "interact" => Some(ShellAction::Interact),
        "stop" => Some(ShellAction::Stop),
        _ => None,
    }
}

/// Whether `code` is safe to emit as a shell diagnostic identifier.
fn safe_error_code(code: &str) -> bool {
    if code.is_empty() || code.len() > 64 {
        return false;
    }
    code.chars()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == '_' || byte == '-')
}

fn json_bool(object: &serde_json::Map<String, serde_json::Value>, name: &str) -> bool {
    object.get(name).and_then(serde_json::Value::as_bool).unwrap_or(false)
}

fn json_has_value(object: &serde_json::Map<String, serde_json::Value>, name: &str) -> bool {
    object.get(name).is_some_and(|value| !value.is_null())
}

fn json_nonzero_int(object: &serde_json::Map<String, serde_json::Value>, name: &str) -> bool {
    object
        .get(name)
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|value| value != 0)
}

fn command_failure_code(result: Option<&ToolExecutionResult>) -> &'static str {
    let Some(json) = result.and_then(|result| result.command_result_json.as_deref()) else {
        return "command_failed";
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(json) else {
        return "command_failed";
    };
    let Some(object) = parsed.as_object() else {
        return "command_failed";
    };
    if json_bool(object, "termination_indeterminate") {
        return "termination_indeterminate";
    }
    if json_bool(object, "output_incomplete") {
        return "output_incomplete";
    }
    if json_bool(object, "timed_out") {
        return "timeout";
    }
    if json_has_value(object, "signal") {
        return "signal";
    }
    if json_nonzero_int(object, "exit_code") {
        return "nonzero_exit";
    }
    "command_failed"
}

fn shell_tool_failure_code(result: Option<&ToolExecutionResult>) -> String {
    let Some(body) = result.map(|result| result.model_output.as_str()) else {
        return "tool_failed".to_owned();
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(body) else {
        return "tool_failed".to_owned();
    };
    let Some(root) = parsed.as_object() else {
        return "tool_failed".to_owned();
    };
    let Some(failure) = root.get("error").and_then(serde_json::Value::as_object) else {
        return "tool_failed".to_owned();
    };
    let Some(tool) = failure.get("tool").and_then(serde_json::Value::as_str) else {
        return "tool_failed".to_owned();
    };
    if !trogonai_harness_types::command_tool::is_shell_tool(tool) {
        return "tool_failed".to_owned();
    }
    let Some(code) = failure.get("code").and_then(serde_json::Value::as_str) else {
        return "tool_failed".to_owned();
    };
    if safe_error_code(code) {
        code.to_owned()
    } else {
        "tool_failed".to_owned()
    }
}

fn shell_failure_code(category: ToolCallOutcome, result: Option<&ToolExecutionResult>) -> String {
    match category {
        ToolCallOutcome::Succeeded => "tool_failed".to_owned(),
        ToolCallOutcome::Rejected => "rejected".to_owned(),
        ToolCallOutcome::RuntimeFailed => "runtime_failed".to_owned(),
        ToolCallOutcome::CommandFailed => command_failure_code(result).to_owned(),
        ToolCallOutcome::ToolFailed => shell_tool_failure_code(result),
    }
}

/// Appends one record to `records`, unconditionally.
///
/// So this function is infallible, and [`append_tool_call_record_best_effort`] has nothing left to catch either; see its own doc comment.
fn append_tool_call_record(
    records: &RefCell<Vec<ToolCallRecord>>,
    call: &ToolCall,
    status: RecordedStatus,
    result: Option<&ToolExecutionResult>,
    error_category: Option<ToolCallOutcome>,
    explicit_error_code: Option<&str>,
) {
    let is_shell = trogonai_harness_types::command_tool::is_shell_tool(call.name.as_str());
    let shell_failure = error_category.filter(|_| is_shell);
    let action = shell_failure.and_then(|_| shell_action_for_call(call));
    let error_code = shell_failure.map(|category| {
        explicit_error_code
            .map(str::to_owned)
            .unwrap_or_else(|| shell_failure_code(category, result))
    });
    records.borrow_mut().push(ToolCallRecord {
        name: call.name.as_str().to_owned(),
        status: status.as_str().to_owned(),
        action,
        error_category: shell_failure,
        error_code,
        command_result_json: result.and_then(|result| result.command_result_json.clone()),
        ask_question_text: question_text_for_ask_call(call),
        web_search_completion: result.and_then(|result| result.web_search_completion),
        web_fetch_completion: result.and_then(|result| result.web_fetch_completion.clone()),
    });
}

/// Appends one record to `records`, dropping it silently on failure.
pub(crate) fn append_tool_call_record_best_effort(
    records: &RefCell<Vec<ToolCallRecord>>,
    call: &ToolCall,
    status: RecordedStatus,
    result: Option<&ToolExecutionResult>,
    error_category: Option<ToolCallOutcome>,
    explicit_error_code: Option<&str>,
) {
    append_tool_call_record(records, call, status, result, error_category, explicit_error_code);
}

/// Records a call that produced no result at all, unless the failure is a sandbox-widening
/// retry being stopped.
///
/// `is_sandbox_widening_retry` is `request.is_sandbox_widening_retry()`,
/// captured by the caller before `request` moved into
/// [`trogonai_harness_agent::tool_runtime::execute_authorized`]; see this module's own doc
/// comment for why a request is not a parameter here.
pub(crate) fn capture_tool_execution_error(
    records: &RefCell<Vec<ToolCallRecord>>,
    captures_json: bool,
    call: &ToolCall,
    is_sandbox_widening_retry: bool,
    error: &ToolRunError,
) {
    let stopped_retry =
        is_sandbox_widening_retry && matches!(error, ToolRunError::Cancelled | ToolRunError::CancelledBeforeExecution);
    if stopped_retry {
        return;
    }
    if captures_json {
        append_tool_call_record_best_effort(
            records,
            call,
            RecordedStatus::Error,
            None,
            Some(ToolCallOutcome::RuntimeFailed),
            Some(error.label()),
        );
    }
}

/// Records a call that produced a result, unless that result is still awaiting a sandbox-
/// widening decision, and marks the turn failed when the result both failed and ends the turn.
///
/// `is_sandbox_widening_retry` is `request.is_sandbox_widening_retry()`, for
/// the same reason [`capture_tool_execution_error`] takes it. `failed` and
/// `typed_error_code` are `AskContext::failed` and
/// `AskContext::typed_error_code`; see this module's own doc comment for why
/// they are parameters rather than fields reached through `ctx`.
///
/// That pre-dispatch denial is [`trogonai_harness_agent::step_run::settle_denied_call`]'s
/// `seams.recording.rejected` call, which reaches
/// [`crate::ask::tool_permission::record_tool_call_rejected`] through
/// [`crate::ask::tool_permission::RejectedCallRecorder for AskContext`]. It
/// cannot double up with the branch added here: `settle_denied_call` returns
/// without ever calling `execute_authorized`, so a call it denies never
/// produces a [`ToolExecutionResult`] and never reaches this function at
/// all. The two `Rejected` producers sit on either side of "did dispatch
/// run for this call" and are mutually exclusive by construction, not by
/// current wiring. `record_tool_call_rejected`'s other caller,
/// `finish_cli_permission_outcome`, ends the turn instead of settling the
/// call, so it never reaches `settle_denied_call` or this function either.
pub(crate) fn capture_tool_execution_result(
    records: &RefCell<Vec<ToolCallRecord>>,
    captures_json: bool,
    failed: &Cell<bool>,
    typed_error_code: &RefCell<Option<String>>,
    call: &ToolCall,
    is_sandbox_widening_retry: bool,
    result: &ToolExecutionResult,
) {
    // OS sandbox widening is retired; results never await a widening decision.
    let _ = (result.cancelled, is_sandbox_widening_retry);

    let status = if result.status == ToolExecutionStatus::Failure {
        RecordedStatus::Error
    } else {
        RecordedStatus::Success
    };
    let error_category = if result.status == ToolExecutionStatus::Failure {
        Some(if result.command_result_json.is_some() {
            ToolCallOutcome::CommandFailed
        } else if result.denied {
            ToolCallOutcome::Rejected
        } else {
            ToolCallOutcome::ToolFailed
        })
    } else {
        None
    };
    if captures_json {
        append_tool_call_record_best_effort(records, call, status, Some(result), error_category, None);
    }

    if result.status == ToolExecutionStatus::Failure && result.finish_turn {
        failed.set(true);
        *typed_error_code.borrow_mut() = result.status_detail.clone();
    }
}

#[cfg(test)]
mod tests;
