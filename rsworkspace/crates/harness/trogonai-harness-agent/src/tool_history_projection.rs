//! Projecting legacy terminal and subagent history for provider replay.

use trogonai_harness_contracts::ProviderReplayError;
use trogonai_harness_gateway::replay_projection::project_replay_for_route;
use trogonai_harness_text::{
    legacy_subagent_action, legacy_terminal_action, legacy_terminal_tool_summary, normalize_subagent_request_arguments,
    project_legacy_terminal_exec_arguments, project_terminal_request_arguments, subagent_history_summary,
};
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::chat::{ArgumentIntegrity, Message, Role};
use trogonai_harness_types::provider::ProviderSelection;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

fn project_subagent_result_content(content: &str) -> Option<String> {
    let serde_json::Value::Object(object) = serde_json::from_str::<serde_json::Value>(content).ok()? else {
        return None;
    };
    let ok = object.get("ok")?.as_bool()?;
    let result = object.get("result").cloned().unwrap_or(serde_json::Value::Null);
    let error_code = object.get("error_code")?.clone();
    if !matches!(result, serde_json::Value::Null | serde_json::Value::String(_))
        || !matches!(error_code, serde_json::Value::Null | serde_json::Value::String(_))
    {
        return None;
    }

    let pending = object.get("pending").is_some_and(|value| value.as_bool() == Some(true));
    let delivery = object
        .get("delivery")
        .and_then(serde_json::Value::as_str)
        .filter(|value| matches!(*value, "queued" | "applied" | "not_applied"));
    let expected_fields = 3 + usize::from(pending) + usize::from(delivery.is_some());
    if object.len() == expected_fields {
        return None;
    }

    let mut compact = serde_json::Map::new();
    compact.insert("ok".to_owned(), serde_json::Value::Bool(ok));
    compact.insert("result".to_owned(), result);
    compact.insert("error_code".to_owned(), error_code);
    if pending {
        compact.insert("pending".to_owned(), serde_json::Value::Bool(true));
    }
    if let Some(delivery) = delivery {
        compact.insert("delivery".to_owned(), serde_json::Value::String(delivery.to_owned()));
    }
    serde_json::to_string(&serde_json::Value::Object(compact)).ok()
}

/// One legacy terminal call discovered while scanning assistant history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTerminalCall {
    /// The assistant message that owns this call.
    pub assistant_index: usize,
    /// The call id within that assistant message.
    pub id: ToolCallId,
    /// The legacy action name, or `"unknown"`.
    pub action: String,
    /// Whether exec arguments were mapped into flat shell form.
    pub mapped: bool,
}

/// Whether a subagent history call still participates in managed replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentHistoryDisposition {
    /// The call still uses the managed request shape.
    Current,
    /// The call is legacy or malformed and becomes a summary row.
    Inert,
}

/// One subagent call discovered while scanning assistant history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentHistoryCall {
    /// The assistant message that owns this call.
    pub assistant_index: usize,
    /// The call id within that assistant message.
    pub id: ToolCallId,
    /// The legacy branch name, `"malformed"`, or `"managed"`.
    pub action: String,
    /// Whether the call keeps managed arguments or is rewritten to a summary.
    pub disposition: SubagentHistoryDisposition,
}

/// Why a tool-history projection could not be completed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolHistoryProjectionError {
    /// Tool results no longer line up with the assistant call that owns them.
    #[error("invalid tool history projection")]
    InvalidToolHistoryProjection,
    /// Provider replay could not be re-projected for the new call set.
    #[error(transparent)]
    Replay(#[from] ProviderReplayError),
}

/// Finds one legacy terminal call by assistant anchor and id.
#[must_use]
pub fn find_legacy_call<'a>(
    calls: &'a [LegacyTerminalCall],
    assistant_index: Option<usize>,
    id: &ToolCallId,
) -> Option<&'a LegacyTerminalCall> {
    let owner = assistant_index?;
    calls
        .iter()
        .find(|call| call.assistant_index == owner && call.id == *id)
}

/// Finds one subagent history call by assistant anchor and id.
#[must_use]
pub fn find_subagent_history_call<'a>(
    calls: &'a [SubagentHistoryCall],
    assistant_index: Option<usize>,
    id: &ToolCallId,
) -> Option<&'a SubagentHistoryCall> {
    let owner = assistant_index?;
    calls
        .iter()
        .find(|call| call.assistant_index == owner && call.id == *id)
}

fn is_terminal_executor_tool(name: &ToolName) -> bool {
    trogonai_harness_types::command_tool::is_terminal_executor_tool(name.as_str())
}

fn shell_registered(registry: &Registry) -> bool {
    registry
        .get(&const { ToolName::from_static(crate::constants::SHELL_TOOL) })
        .is_some()
}

fn subagent_registered(registry: &Registry) -> bool {
    registry
        .get(&const { ToolName::from_static(crate::constants::SUBAGENT_TOOL_NAME) })
        .is_some()
}

/// Reorders projected tool exchanges and refreshes replay after call rewriting.
pub fn complete_projected_tool_exchanges(
    source: &[Message],
    projected: &mut [Message],
    selection: &ProviderSelection,
) -> Result<(), ToolHistoryProjectionError> {
    for (index, message) in source.iter().enumerate() {
        let Message::Assistant { tool_calls, .. } = message else {
            continue;
        };
        if tool_calls.is_empty() {
            continue;
        }
        let target = &mut projected[index];
        let Message::Assistant {
            tool_calls: projected_calls,
            provider_replay,
            content,
            ..
        } = target
        else {
            continue;
        };
        let rewritten = projected_calls.iter().any(|target| {
            tool_calls
                .iter()
                .find(|source| source.id == target.id)
                .is_none_or(|source| source.name != target.name || source.arguments_json != target.arguments_json)
        });
        if rewritten {
            *provider_replay = None;
        }
        if projected_calls.len() == tool_calls.len() {
            continue;
        }

        let mut end = index + 1;
        while end < source.len() && source[end].role() == Role::Tool {
            end += 1;
        }
        if end - index - 1 != tool_calls.len() {
            return Err(ToolHistoryProjectionError::InvalidToolHistoryProjection);
        }

        let mut seen = vec![false; tool_calls.len()];
        for result in &source[index + 1..end] {
            let Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                ..
            } = result
            else {
                return Err(ToolHistoryProjectionError::InvalidToolHistoryProjection);
            };
            if content.is_empty() {
                return Err(ToolHistoryProjectionError::InvalidToolHistoryProjection);
            }
            let mut matched = None;
            for (call_index, call) in tool_calls.iter().enumerate() {
                if call.id != *tool_call_id {
                    continue;
                }
                if matched.is_some() || seen[call_index] || call.name.as_str() != tool_name.as_str() {
                    return Err(ToolHistoryProjectionError::InvalidToolHistoryProjection);
                }
                matched = Some(call_index);
            }
            seen[matched.ok_or(ToolHistoryProjectionError::InvalidToolHistoryProjection)?] = true;
        }

        if let Some(replay) = provider_replay.as_ref()
            && replay.matches(selection)
        {
            let include_text = content.as_ref().is_some_and(|text| !text.is_empty());
            *provider_replay = project_replay_for_route(Some(replay), projected_calls, include_text, true)?;
        }

        let results = projected[index + 1..end].to_vec();
        let mut next = index + 1;
        for keep_tool in [false, true] {
            for result in &results {
                let is_tool = result.role() == Role::Tool;
                if is_tool == keep_tool {
                    projected[next] = result.clone();
                    next += 1;
                }
            }
        }
    }
    Ok(())
}

/// Returns `None` when no projection is needed; otherwise an owned message list.
///
/// Projects historical wrappers and legacy terminal calls into flat replay.
pub fn project_terminal_request_messages(
    registry: &Registry,
    attempt_eligible: bool,
    source: &[Message],
    selection: &ProviderSelection,
) -> Result<Option<Vec<Message>>, ToolHistoryProjectionError> {
    if !attempt_eligible || !shell_registered(registry) {
        return Ok(None);
    }

    let mut legacy_calls = Vec::new();
    let mut needs_projection = false;
    for (message_index, message) in source.iter().enumerate() {
        let Message::Assistant { tool_calls, .. } = message else {
            continue;
        };
        let mut has_legacy_exec = false;
        let mut has_removed_legacy_action = false;
        for call in tool_calls {
            if !call.arguments_are_wellformed() || call.name.as_str() != "terminal" {
                continue;
            }
            let action = legacy_terminal_action(&call.arguments_json).unwrap_or("unknown");
            if action == "exec" {
                has_legacy_exec = true;
            } else {
                has_removed_legacy_action = true;
            }
        }
        let mixed_legacy_batch = has_legacy_exec && has_removed_legacy_action;
        for call in tool_calls {
            if !call.arguments_are_wellformed() {
                continue;
            }
            if call.name.as_str() == "terminal" {
                let action = legacy_terminal_action(&call.arguments_json).unwrap_or("unknown");
                let mapped = action == "exec"
                    && !mixed_legacy_batch
                    && project_legacy_terminal_exec_arguments(&call.arguments_json).is_some();
                legacy_calls.push(LegacyTerminalCall {
                    assistant_index: message_index,
                    id: call.id.clone(),
                    action: action.to_owned(),
                    mapped,
                });
                needs_projection = true;
                continue;
            }
            if registry
                .get(&call.name)
                .is_some_and(|tool| is_terminal_executor_tool(&tool.spec().name))
                && project_terminal_request_arguments(&call.arguments_json).is_some()
            {
                needs_projection = true;
            }
        }
    }
    if !needs_projection {
        return Ok(None);
    }

    let mut projected = source.to_vec();
    let mut assistant_index = None;
    for (message_index, target) in projected.iter_mut().enumerate() {
        if target.role() != Role::Tool {
            assistant_index = (target.role() == Role::Assistant).then_some(message_index);
        }

        let original = &source[message_index];
        if let Message::ToolResult {
            tool_call_id, content, ..
        } = target
            && let Some(legacy) = find_legacy_call(&legacy_calls, assistant_index, tool_call_id)
        {
            if legacy.mapped {
                *target = Message::tool_result(
                    tool_call_id.clone(),
                    const { ToolName::from_static(crate::constants::SHELL_TOOL) },
                    content.clone(),
                    target.tool_status(),
                );
            } else {
                let summary = legacy_terminal_tool_summary(&legacy.action, Some(content));
                *target = Message::assistant(Some(summary), Vec::new());
            }
        }

        let Message::Assistant {
            tool_calls, content, ..
        } = original
        else {
            continue;
        };
        if tool_calls.is_empty() {
            continue;
        }
        let mut calls = Vec::new();
        for call in tool_calls {
            if call.arguments_are_wellformed() && call.name.as_str() == "terminal" {
                let Some(legacy) = find_legacy_call(&legacy_calls, Some(message_index), &call.id) else {
                    continue;
                };
                if !legacy.mapped {
                    continue;
                }
                let Some(arguments_json) = project_legacy_terminal_exec_arguments(&call.arguments_json) else {
                    continue;
                };
                calls.push(ToolCall {
                    name: const { ToolName::from_static(crate::constants::SHELL_TOOL) },
                    arguments_json,
                    ..call.clone()
                });
                continue;
            }
            let registered_terminal = registry
                .get(&call.name)
                .is_some_and(|tool| is_terminal_executor_tool(&tool.spec().name));
            let arguments_json = if call.arguments_are_wellformed() && registered_terminal {
                project_terminal_request_arguments(&call.arguments_json).unwrap_or_else(|| call.arguments_json.clone())
            } else {
                call.arguments_json.clone()
            };
            calls.push(ToolCall {
                arguments_json,
                ..call.clone()
            });
        }
        if let Message::Assistant {
            content: target_content,
            tool_calls: target_calls,
            ..
        } = target
        {
            *target_calls = calls;
            if !tool_calls.is_empty() && target_calls.is_empty() && target_content.is_none() && content.is_none() {
                *target_content =
                    Some("Prior terminal actions are represented as completed history summaries below.".to_owned());
            }
        }
    }

    complete_projected_tool_exchanges(source, &mut projected, selection)?;
    Ok(Some(projected))
}

/// Returns `None` when no projection is needed; otherwise an owned message list.
pub fn project_subagent_request_messages(
    registry: &Registry,
    attempt_eligible: bool,
    source: &[Message],
    selection: &ProviderSelection,
) -> Result<Option<Vec<Message>>, ToolHistoryProjectionError> {
    if !attempt_eligible || !subagent_registered(registry) {
        return Ok(None);
    }

    let mut calls = Vec::new();
    let mut needs_projection = false;
    for (message_index, message) in source.iter().enumerate() {
        let Message::Assistant { tool_calls, .. } = message else {
            continue;
        };
        for call in tool_calls {
            if call.name.as_str() != "subagent" {
                continue;
            }
            if call.argument_integrity() == ArgumentIntegrity::MalformedJson {
                calls.push(SubagentHistoryCall {
                    assistant_index: message_index,
                    id: call.id.clone(),
                    action: "malformed".to_owned(),
                    disposition: SubagentHistoryDisposition::Inert,
                });
                needs_projection = true;
                continue;
            }
            if let Some(action) = legacy_subagent_action(&call.arguments_json) {
                calls.push(SubagentHistoryCall {
                    assistant_index: message_index,
                    id: call.id.clone(),
                    action: action.to_owned(),
                    disposition: SubagentHistoryDisposition::Inert,
                });
                needs_projection = true;
                continue;
            }
            calls.push(SubagentHistoryCall {
                assistant_index: message_index,
                id: call.id.clone(),
                action: "managed".to_owned(),
                disposition: SubagentHistoryDisposition::Current,
            });
            if normalize_subagent_request_arguments(&call.arguments_json).is_some() {
                needs_projection = true;
            }
        }
    }

    let mut assistant_index = None;
    for (message_index, message) in source.iter().enumerate() {
        if message.role() != Role::Tool {
            assistant_index = (message.role() == Role::Assistant).then_some(message_index);
        }
        let Message::ToolResult {
            tool_call_id, content, ..
        } = message
        else {
            continue;
        };
        let Some(call) = find_subagent_history_call(&calls, assistant_index, tool_call_id) else {
            continue;
        };
        if call.disposition == SubagentHistoryDisposition::Inert {
            needs_projection = true;
            continue;
        }
        if project_subagent_result_content(content).is_some() {
            needs_projection = true;
        }
    }

    if !needs_projection {
        return Ok(None);
    }

    let mut projected = source.to_vec();
    assistant_index = None;
    for (message_index, target) in projected.iter_mut().enumerate() {
        if target.role() != Role::Tool {
            assistant_index = (target.role() == Role::Assistant).then_some(message_index);
        }

        if let Message::ToolResult {
            tool_call_id, content, ..
        } = target
            && let Some(call) = find_subagent_history_call(&calls, assistant_index, tool_call_id)
        {
            if call.disposition == SubagentHistoryDisposition::Inert {
                let summary = subagent_history_summary(&call.action, Some(content.as_str()));
                *target = Message::assistant(Some(summary), Vec::new());
            } else if let Some(compact) = project_subagent_result_content(content) {
                *target = Message::tool_result(
                    tool_call_id.clone(),
                    const { ToolName::from_static(crate::constants::SUBAGENT_TOOL_NAME) },
                    compact,
                    target.tool_status(),
                );
            }
        }

        let Message::Assistant {
            tool_calls, content, ..
        } = &source[message_index]
        else {
            continue;
        };
        if tool_calls.is_empty() {
            continue;
        }
        let mut projected_calls = Vec::new();
        for call in tool_calls {
            if call.name.as_str() == "subagent"
                && let Some(known) = find_subagent_history_call(&calls, Some(message_index), &call.id)
            {
                if known.disposition == SubagentHistoryDisposition::Inert {
                    continue;
                }
                let arguments_json = normalize_subagent_request_arguments(&call.arguments_json)
                    .unwrap_or_else(|| call.arguments_json.clone());
                let mut projected = ToolCall::local(call.id.clone(), call.name.clone(), arguments_json);
                projected.issued_as.clone_from(&call.issued_as);
                projected_calls.push(projected);
                continue;
            }
            projected_calls.push(call.clone());
        }
        if let Message::Assistant {
            content: target_content,
            tool_calls: target_calls,
            ..
        } = target
        {
            *target_calls = projected_calls;
            if !tool_calls.is_empty() && target_calls.is_empty() && target_content.is_none() && content.is_none() {
                *target_content = Some(
                    "Prior removed subagent actions are represented as completed history summaries below.".to_owned(),
                );
            }
        }
    }

    complete_projected_tool_exchanges(source, &mut projected, selection)?;
    Ok(Some(projected))
}

/// Wraps flat read-tool-result arguments under a `request` object when eligible.
///
/// Returns `None` when no message changed and the caller should keep `source`.
#[must_use]
pub fn project_read_tool_result_request_messages(eligible: bool, source: &[Message]) -> Option<Vec<Message>> {
    if !eligible {
        return None;
    }

    let mut projected: Option<Vec<Message>> = None;
    for (message_index, message) in source.iter().enumerate() {
        let Message::Assistant { tool_calls, .. } = message else {
            continue;
        };
        for (call_index, call) in tool_calls.iter().enumerate() {
            if !call.arguments_are_wellformed() || call.name.as_str() != "read_tool_result" {
                continue;
            }
            let Some(arguments_json) = trogonai_harness_text::project_read_tool_result_arguments(&call.arguments_json)
            else {
                continue;
            };
            let messages = projected.get_or_insert_with(|| source.to_vec());
            if let Message::Assistant { tool_calls, .. } = &mut messages[message_index] {
                tool_calls[call_index].arguments_json = arguments_json;
            }
        }
    }
    projected
}

trait ToolResultStatus {
    fn tool_status(&self) -> trogonai_harness_types::ToolStatus;
}

impl ToolResultStatus for Message {
    fn tool_status(&self) -> trogonai_harness_types::ToolStatus {
        match self {
            Message::ToolResult { status, .. } => *status,
            _ => trogonai_harness_types::ToolStatus::Success,
        }
    }
}

#[cfg(test)]
mod tests;
