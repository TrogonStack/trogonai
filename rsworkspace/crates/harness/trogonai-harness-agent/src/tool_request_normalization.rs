//! Normalizing nested terminal and subagent tool arguments on a call batch.

use trogonai_harness_text::{normalize_subagent_request_arguments, normalize_terminal_request_arguments};
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::{ToolCall, ToolName};

/// Whether a registered tool uses the terminal executor kind.
#[must_use]
fn is_terminal_executor_tool(name: &ToolName) -> bool {
    trogonai_harness_types::command_tool::is_terminal_executor_tool(name.as_str())
}

/// Whether a registered tool uses the subagent executor kind.
#[must_use]
fn is_subagent_executor_tool(name: &ToolName) -> bool {
    name.as_str() == "subagent"
}

/// Returns normalized terminal-request arguments when any call needs rewriting.
///
/// When nothing changes, returns `None` and the caller keeps `source`.
#[must_use]
pub fn normalize_terminal_request_tool_calls(
    registry: &Registry,
    attempt_eligible: bool,
    source: &[ToolCall],
) -> Option<Vec<ToolCall>> {
    if !attempt_eligible {
        return None;
    }

    let mut normalized: Option<Vec<ToolCall>> = None;
    for (index, call) in source.iter().enumerate() {
        if !call.arguments_are_wellformed() {
            continue;
        }
        if !registry
            .get(&call.name)
            .is_some_and(|tool| is_terminal_executor_tool(&tool.spec().name))
        {
            continue;
        }
        let Some(arguments_json) = normalize_terminal_request_arguments(&call.arguments_json) else {
            continue;
        };
        normalized.get_or_insert_with(|| source.to_vec())[index].arguments_json = arguments_json;
    }
    normalized
}

/// Returns normalized subagent-request arguments when any call needs rewriting.
///
/// When nothing changes, returns `None` and the caller keeps `source`.
#[must_use]
pub fn normalize_subagent_request_tool_calls(
    registry: &Registry,
    attempt_eligible: bool,
    source: &[ToolCall],
) -> Option<Vec<ToolCall>> {
    if !attempt_eligible {
        return None;
    }

    let mut normalized: Option<Vec<ToolCall>> = None;
    for (index, call) in source.iter().enumerate() {
        if !call.arguments_are_wellformed() {
            continue;
        }
        if !registry
            .get(&call.name)
            .is_some_and(|tool| is_subagent_executor_tool(&tool.spec().name))
        {
            continue;
        }
        let Some(arguments_json) = normalize_subagent_request_arguments(&call.arguments_json) else {
            continue;
        };
        normalized.get_or_insert_with(|| source.to_vec())[index].arguments_json = arguments_json;
    }
    normalized
}

#[cfg(test)]
mod tests;
