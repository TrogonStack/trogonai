//! Message-level projection for legacy terminal and subagent tool history.

use trogonai_harness_types::chat::{ArgumentIntegrity, Message, ProviderReplay, Role, ToolCall};
use trogonai_harness_types::provider::ProviderSelection;
use trogonai_harness_types::{ToolCallId, ToolName};

use crate::subagent_request_arguments::{
    legacy_subagent_action, normalize_subagent_request_arguments, project_subagent_result_content,
};
use crate::terminal_request_arguments::{
    legacy_terminal_action, project_legacy_terminal_exec_arguments, project_terminal_request_arguments,
};
use crate::tool_history_summary::{legacy_terminal_tool_summary, subagent_history_summary};

mod constants;
use constants::{SUBAGENT_HISTORY_PLACEHOLDER, TERMINAL_HISTORY_PLACEHOLDER};

/// Why [`complete_projected_tool_exchanges`] refused a history slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidToolHistoryProjection;

/// Errors while projecting legacy tool history onto provider-facing messages.
#[derive(Debug, thiserror::Error)]
pub enum ToolHistoryProjectionError<E: std::error::Error + Send + Sync + 'static = std::convert::Infallible> {
    /// Result rows no longer line up with the assistant calls they belonged to.
    #[error("tool history projection is inconsistent with surviving calls")]
    InvalidToolHistoryProjection,
    /// Provider replay could not be sliced for the surviving calls.
    #[error("provider replay could not be projected for the surviving calls")]
    Replay(#[source] E),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LegacyTerminalCall {
    assistant_index: usize,
    id: ToolCallId,
    action: String,
    mapped: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubagentHistoryDisposition {
    Current,
    Inert,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SubagentHistoryCall {
    assistant_index: usize,
    id: ToolCallId,
    action: String,
    disposition: SubagentHistoryDisposition,
}

fn find_legacy_call<'a>(
    calls: &'a [LegacyTerminalCall],
    assistant_index: Option<usize>,
    id: &ToolCallId,
) -> Option<&'a LegacyTerminalCall> {
    let owner = assistant_index?;
    calls
        .iter()
        .find(|call| call.assistant_index == owner && call.id == *id)
}

fn find_subagent_history_call<'a>(
    calls: &'a [SubagentHistoryCall],
    assistant_index: Option<usize>,
    id: &ToolCallId,
) -> Option<&'a SubagentHistoryCall> {
    let owner = assistant_index?;
    calls
        .iter()
        .find(|call| call.assistant_index == owner && call.id == *id)
}

fn shell_name() -> ToolName {
    const { ToolName::from_static(trogonai_harness_types::command_tool::SHELL_TOOL_NAME) }
}

fn terminal_name() -> ToolName {
    const { ToolName::from_static(trogonai_harness_types::command_tool::LEGACY_TERMINAL_TOOL_NAME) }
}

fn subagent_name() -> ToolName {
    const { ToolName::from_static("subagent") }
}

fn clone_message(message: &Message) -> Message {
    match message {
        Message::ExternalObservation { observation } => Message::ExternalObservation {
            observation: observation.clone(),
        },
        Message::ContextSnapshot { snapshot } => Message::ContextSnapshot {
            snapshot: snapshot.clone(),
        },
        Message::ContextNote { note } => Message::ContextNote { note: note.clone() },
        Message::System { content } => Message::System {
            content: content.clone(),
        },
        Message::User { content, images } => Message::User {
            content: content.clone(),
            images: images.clone(),
        },
        Message::PermissionFeedback { content, tool_call_id } => Message::PermissionFeedback {
            content: content.clone(),
            tool_call_id: tool_call_id.clone(),
        },
        Message::Assistant {
            content,
            tool_calls,
            provider_replay,
            standalone_response,
        } => Message::Assistant {
            content: content.clone(),
            tool_calls: tool_calls.clone(),
            provider_replay: provider_replay.clone(),
            standalone_response: *standalone_response,
        },
        Message::ToolResult {
            tool_call_id,
            tool_name,
            content,
            status,
            memory,
            created_at,
        } => Message::ToolResult {
            tool_call_id: tool_call_id.clone(),
            tool_name: tool_name.clone(),
            content: content.clone(),
            status: *status,
            memory: memory.clone(),
            created_at: *created_at,
        },
    }
}

/// Mutates `projected` in place after terminal or subagent projection removed calls from an
/// assistant anchor.
pub fn complete_projected_tool_exchanges<E>(
    source: &[Message],
    projected: &mut [Message],
    selection: &ProviderSelection,
    project_replay: impl Fn(&ProviderReplay, &[ToolCall], bool, bool) -> Result<Option<ProviderReplay>, E>,
) -> Result<(), ToolHistoryProjectionError<E>>
where
    E: std::error::Error + Send + Sync + 'static,
{
    for (index, source_message) in source.iter().enumerate() {
        let Message::Assistant {
            tool_calls: source_calls,
            ..
        } = source_message
        else {
            continue;
        };
        if source_calls.is_empty() {
            continue;
        }

        let Message::Assistant {
            tool_calls: target_calls,
            provider_replay,
            content,
            ..
        } = &mut projected[index]
        else {
            continue;
        };
        let rewritten = target_calls.iter().any(|target| {
            source_calls
                .iter()
                .find(|source| source.id == target.id)
                .is_none_or(|source| source.name != target.name || source.arguments_json != target.arguments_json)
        });
        if rewritten {
            *provider_replay = None;
        }
        if target_calls.len() == source_calls.len() {
            continue;
        }

        let mut end = index + 1;
        while end < source.len() && source[end].role() == Role::Tool {
            end += 1;
        }
        if end - index - 1 != source_calls.len() {
            return Err(ToolHistoryProjectionError::InvalidToolHistoryProjection);
        }

        let mut seen = vec![false; source_calls.len()];
        for result in &source[index + 1..end] {
            let Message::ToolResult {
                tool_call_id,
                tool_name,
                ..
            } = result
            else {
                return Err(ToolHistoryProjectionError::InvalidToolHistoryProjection);
            };

            let mut matched = None;
            for (call_index, call) in source_calls.iter().enumerate() {
                if call.id != *tool_call_id {
                    continue;
                }
                if matched.is_some() || seen[call_index] || call.name != *tool_name {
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
            *provider_replay =
                project_replay(replay, target_calls, include_text, true).map_err(ToolHistoryProjectionError::Replay)?;
        }

        let results = projected[index + 1..end].to_vec();
        let mut next = index + 1;
        for keep_tool_result in [true, false] {
            for result in &results {
                let is_tool = matches!(result, Message::ToolResult { .. });
                if is_tool == keep_tool_result {
                    projected[next] = result.clone();
                    next += 1;
                }
            }
        }
    }
    Ok(())
}

/// Returns `Ok(None)` when every message is already canonical and the caller
/// should keep `source`. Registry presence is expressed as `shell_registered`;
/// executor classification is delegated to `is_terminal_executor`.
pub fn project_terminal_request_messages<E>(
    attempt_eligible: bool,
    shell_registered: bool,
    source: &[Message],
    is_terminal_executor: impl Fn(&str) -> bool,
    selection: &ProviderSelection,
    project_replay: impl Fn(&ProviderReplay, &[ToolCall], bool, bool) -> Result<Option<ProviderReplay>, E>,
) -> Result<Option<Vec<Message>>, ToolHistoryProjectionError<E>>
where
    E: std::error::Error + Send + Sync + 'static,
{
    if !attempt_eligible || !shell_registered {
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
            if call.argument_integrity() != ArgumentIntegrity::Valid || call.name != terminal_name() {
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
            if call.argument_integrity() != ArgumentIntegrity::Valid {
                continue;
            }
            if call.name == terminal_name() {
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
            if !is_terminal_executor(call.name.as_str()) {
                continue;
            }
            if project_terminal_request_arguments(&call.arguments_json).is_some() {
                needs_projection = true;
            }
        }
    }
    if !needs_projection {
        return Ok(None);
    }

    let mut projected: Vec<Message> = Vec::with_capacity(source.len());
    let mut assistant_index = None;
    for (message_index, message) in source.iter().enumerate() {
        if message.role() != Role::Tool {
            assistant_index = (message.role() == Role::Assistant).then_some(message_index);
        }
        let mut target = clone_message(message);
        if let Message::Assistant { tool_calls, .. } = &mut target {
            tool_calls.clear();
        }

        if let Message::ToolResult {
            tool_call_id,
            content,
            status,
            memory,
            created_at,
            ..
        } = message
            && let Some(legacy) = find_legacy_call(&legacy_calls, assistant_index, tool_call_id)
        {
            if legacy.mapped {
                target = Message::ToolResult {
                    tool_call_id: tool_call_id.clone(),
                    tool_name: shell_name(),
                    content: content.clone(),
                    status: *status,
                    memory: memory.clone(),
                    created_at: *created_at,
                };
            } else {
                target = Message::Assistant {
                    content: Some(legacy_terminal_tool_summary(&legacy.action, Some(content))),
                    tool_calls: Vec::new(),
                    provider_replay: None,
                    standalone_response: false,
                };
            }
        }

        if let Message::Assistant {
            tool_calls: source_calls,
            ..
        } = message
        {
            let mut projected_calls = Vec::new();
            for call in source_calls {
                if call.argument_integrity() == ArgumentIntegrity::Valid && call.name == terminal_name() {
                    let Some(legacy) = find_legacy_call(&legacy_calls, Some(message_index), &call.id) else {
                        continue;
                    };
                    if !legacy.mapped {
                        continue;
                    }
                    let Some(arguments) = project_legacy_terminal_exec_arguments(&call.arguments_json) else {
                        continue;
                    };
                    projected_calls.push(ToolCall {
                        name: shell_name(),
                        arguments_json: arguments,
                        ..call.clone()
                    });
                    continue;
                }
                let registered_terminal = is_terminal_executor(call.name.as_str());
                let arguments = if call.argument_integrity() == ArgumentIntegrity::Valid && registered_terminal {
                    project_terminal_request_arguments(&call.arguments_json)
                        .unwrap_or_else(|| call.arguments_json.clone())
                } else {
                    call.arguments_json.clone()
                };
                projected_calls.push(ToolCall {
                    arguments_json: arguments,
                    ..call.clone()
                });
            }
            if let Message::Assistant {
                tool_calls, content, ..
            } = &mut target
            {
                *tool_calls = projected_calls;
                if !source_calls.is_empty() && tool_calls.is_empty() && content.is_none() {
                    *content = Some(TERMINAL_HISTORY_PLACEHOLDER.to_owned());
                }
            }
        }

        projected.push(target);
    }

    complete_projected_tool_exchanges(source, &mut projected, selection, project_replay)?;
    Ok(Some(projected))
}

/// Returns `Ok(None)` when every message is already canonical and the caller
/// should keep `source`. Registry presence is expressed as `subagent_registered`.
pub fn project_subagent_request_messages<E>(
    attempt_eligible: bool,
    subagent_registered: bool,
    source: &[Message],
    selection: &ProviderSelection,
    project_replay: impl Fn(&ProviderReplay, &[ToolCall], bool, bool) -> Result<Option<ProviderReplay>, E>,
) -> Result<Option<Vec<Message>>, ToolHistoryProjectionError<E>>
where
    E: std::error::Error + Send + Sync + 'static,
{
    if !attempt_eligible || !subagent_registered {
        return Ok(None);
    }

    let mut calls = Vec::new();
    let mut needs_projection = false;
    for (message_index, message) in source.iter().enumerate() {
        let Message::Assistant { tool_calls, .. } = message else {
            continue;
        };
        for call in tool_calls {
            if call.name != subagent_name() {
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

    let mut projected: Vec<Message> = Vec::with_capacity(source.len());
    assistant_index = None;
    for (message_index, message) in source.iter().enumerate() {
        if message.role() != Role::Tool {
            assistant_index = (message.role() == Role::Assistant).then_some(message_index);
        }
        let mut target = clone_message(message);
        if let Message::Assistant { tool_calls, .. } = &mut target {
            tool_calls.clear();
        }

        if let Message::ToolResult {
            tool_call_id,
            tool_name,
            content,
            status,
            memory,
            created_at,
        } = message
            && let Some(call) = find_subagent_history_call(&calls, assistant_index, tool_call_id)
        {
            if call.disposition == SubagentHistoryDisposition::Inert {
                target = Message::Assistant {
                    content: Some(subagent_history_summary(&call.action, Some(content))),
                    tool_calls: Vec::new(),
                    provider_replay: None,
                    standalone_response: false,
                };
            } else if let Some(compact) = project_subagent_result_content(content) {
                target = Message::ToolResult {
                    tool_call_id: tool_call_id.clone(),
                    tool_name: tool_name.clone(),
                    content: compact,
                    status: *status,
                    memory: memory.clone(),
                    created_at: *created_at,
                };
            }
        }

        if let Message::Assistant {
            tool_calls: source_calls,
            ..
        } = message
        {
            let mut projected_calls = Vec::new();
            for call in source_calls {
                let history_call = (call.name == subagent_name())
                    .then(|| find_subagent_history_call(&calls, Some(message_index), &call.id))
                    .flatten();
                if let Some(known) = history_call {
                    if known.disposition == SubagentHistoryDisposition::Inert {
                        continue;
                    }
                    let arguments = normalize_subagent_request_arguments(&call.arguments_json)
                        .unwrap_or_else(|| call.arguments_json.clone());
                    projected_calls.push(ToolCall {
                        arguments_json: arguments,
                        ..call.clone()
                    });
                    continue;
                }
                projected_calls.push(ToolCall {
                    arguments_json: call.arguments_json.clone(),
                    ..call.clone()
                });
            }
            if let Message::Assistant {
                tool_calls, content, ..
            } = &mut target
            {
                *tool_calls = projected_calls;
                if !source_calls.is_empty() && tool_calls.is_empty() && content.is_none() {
                    *content = Some(SUBAGENT_HISTORY_PLACEHOLDER.to_owned());
                }
            }
        }

        projected.push(target);
    }

    complete_projected_tool_exchanges(source, &mut projected, selection, project_replay)?;
    Ok(Some(projected))
}

#[cfg(test)]
mod tests;
