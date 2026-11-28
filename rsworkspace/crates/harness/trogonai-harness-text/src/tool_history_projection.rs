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

const TERMINAL_HISTORY_PLACEHOLDER: &str =
    "Prior terminal actions are represented as completed history summaries below.";
const SUBAGENT_HISTORY_PLACEHOLDER: &str =
    "Prior removed subagent actions are represented as completed history summaries below.";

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
    ToolName::new("shell").expect("shell")
}

fn terminal_name() -> ToolName {
    ToolName::new("terminal").expect("terminal")
}

fn subagent_name() -> ToolName {
    ToolName::new("subagent").expect("subagent")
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
mod tests {
    use trogonai_harness_types::chat::ProviderReplay;
    use trogonai_harness_types::provider::ProviderId;
    use trogonai_harness_types::{ModelId, ToolName, ToolStatus};

    use super::*;

    fn route(model: &str) -> ProviderSelection {
        ProviderSelection {
            provider: ProviderId::Gateway,
            model: ModelId::new(model).expect("model"),
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("test replay")]
    struct TestReplayError;

    fn noop_replay(
        replay: &ProviderReplay,
        _calls: &[ToolCall],
        _include_text: bool,
        _include_reasoning: bool,
    ) -> Result<Option<ProviderReplay>, TestReplayError> {
        Ok(Some(replay.clone()))
    }

    fn assistant(content: Option<&str>, calls: Vec<ToolCall>) -> Message {
        Message::Assistant {
            content: content.map(str::to_owned),
            tool_calls: calls,
            provider_replay: None,
            standalone_response: false,
        }
    }

    fn tool_result(id: &str, name: &str, content: &str) -> Message {
        Message::tool_result(
            ToolCallId::new(id).expect("id"),
            ToolName::new(name).expect("name"),
            content,
            ToolStatus::Success,
        )
    }

    fn terminal_call(id: &str, arguments_json: &str) -> ToolCall {
        ToolCall::local(
            ToolCallId::new(id).expect("id"),
            terminal_name(),
            arguments_json.to_owned(),
        )
    }

    fn shell_call(id: &str, arguments_json: &str) -> ToolCall {
        ToolCall::local(
            ToolCallId::new(id).expect("id"),
            shell_name(),
            arguments_json.to_owned(),
        )
    }

    fn subagent_call(id: &str, arguments_json: &str) -> ToolCall {
        ToolCall::local(
            ToolCallId::new(id).expect("id"),
            subagent_name(),
            arguments_json.to_owned(),
        )
    }

    fn is_terminal_executor(name: &str) -> bool {
        matches!(name, "shell" | "terminal")
    }

    #[test]
    fn terminal_request_projection_unwraps_historical_shell_arguments() {
        let calls = vec![
            shell_call("missing-action", r#"{"request":{}}"#),
            shell_call(
                "atomic-keys",
                r#"{"request":{"action":"write","session_id":"terminal-a","input":{"keys":["enter"]}}}"#,
            ),
        ];
        let messages = vec![
            Message::user("keep user message"),
            assistant(Some("assistant"), calls.clone()),
            tool_result("atomic-keys", "shell", "keep result"),
        ];
        let projected =
            project_terminal_request_messages(true, true, &messages, is_terminal_executor, &route("test"), noop_replay)
                .expect("projection")
                .expect("changed");
        assert_eq!(projected[0].content(), Some("keep user message"));
        assert_eq!(projected[1].content(), Some("assistant"));
        assert_eq!(projected[1].tool_calls()[0].arguments_json, r#"{}"#);
        assert_eq!(
            projected[1].tool_calls()[1].arguments_json,
            r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#
        );
        assert_eq!(projected[2].content(), Some("keep result"));
        assert_eq!(messages[1].tool_calls()[1].arguments_json, calls[1].arguments_json);

        let idempotent = project_terminal_request_messages(
            true,
            true,
            &projected,
            is_terminal_executor,
            &route("test"),
            noop_replay,
        )
        .expect("idempotent");
        assert!(idempotent.is_none());
        let ineligible = project_terminal_request_messages(
            false,
            true,
            &messages,
            is_terminal_executor,
            &route("test"),
            noop_replay,
        )
        .expect("ineligible");
        assert!(ineligible.is_none());
    }

    #[test]
    fn mixed_legacy_terminal_batches_become_inert() {
        let calls = vec![
            terminal_call(
                "legacy-exec",
                r#"{"action":"exec","command":"printf ok","timeout_ms":1000}"#,
            ),
            terminal_call("legacy-start", r#"{"action":"start","command":"sleep 5"}"#),
        ];
        let messages = vec![
            assistant(None, calls.clone()),
            tool_result("legacy-exec", "terminal", "exit_code=0"),
            tool_result("legacy-start", "terminal", "session started"),
        ];
        let projected =
            project_terminal_request_messages(true, true, &messages, is_terminal_executor, &route("test"), noop_replay)
                .expect("projection")
                .expect("changed");
        assert!(projected[0].tool_calls().is_empty());
        assert_eq!(projected[1].role(), Role::Assistant);
        assert!(
            projected[1]
                .content()
                .unwrap()
                .contains("Prior terminal exec action completed")
        );
        assert_eq!(projected[2].role(), Role::Assistant);
        assert!(
            projected[2]
                .content()
                .unwrap()
                .contains("Prior terminal start action completed")
        );
        assert_eq!(messages[0].tool_calls()[0].name, terminal_name());
    }

    #[test]
    fn legacy_request_projection_preserves_complete_surviving_exchanges() {
        let removed_terminal = terminal_call("removed", r#"{"action":"read","session_id":"missing"}"#);
        let retained = ToolCall::local(
            ToolCallId::new("retained").expect("id"),
            ToolName::new("read_file").expect("name"),
            "{}".to_owned(),
        );
        let second = ToolCall::local(
            ToolCallId::new("second").expect("id"),
            ToolName::new("read_file").expect("name"),
            "{}".to_owned(),
        );
        for removed_first in [false, true] {
            let calls = if removed_first {
                vec![removed_terminal.clone(), retained.clone(), second.clone()]
            } else {
                vec![retained.clone(), second.clone(), removed_terminal.clone()]
            };
            let messages = vec![
                assistant(None, calls.clone()),
                tool_result(calls[0].id.as_str(), calls[0].name.as_str(), "first result"),
                tool_result(calls[1].id.as_str(), calls[1].name.as_str(), "second result"),
                tool_result(calls[2].id.as_str(), calls[2].name.as_str(), "third result"),
                Message::user("next turn"),
            ];
            let projected = project_terminal_request_messages(
                true,
                true,
                &messages,
                is_terminal_executor,
                &route("test"),
                noop_replay,
            )
            .expect("projection")
            .expect("changed");
            assert_eq!(projected[0].tool_calls().len(), 2);
            assert_eq!(projected[0].tool_calls()[0].id.as_str(), "retained");
            assert_eq!(projected[1].role(), Role::Tool);
            assert_eq!(projected[1].tool_call_id().unwrap().as_str(), "retained");
            assert_eq!(projected[2].role(), Role::Tool);
            assert_eq!(projected[2].tool_call_id().unwrap().as_str(), "second");
            assert_eq!(projected[3].role(), Role::Assistant);
            assert!(projected[3].content().unwrap().contains(if removed_first {
                "first result"
            } else {
                "third result"
            }));
            assert_eq!(projected[4].content(), Some("next turn"));

            let mut invalid = messages.clone();
            if let Message::ToolResult { tool_call_id, .. } = &mut invalid[1] {
                *tool_call_id = ToolCallId::new("unmatched").expect("id");
            }
            assert!(matches!(
                project_terminal_request_messages::<TestReplayError>(
                    true,
                    true,
                    &invalid,
                    is_terminal_executor,
                    &route("test"),
                    noop_replay,
                ),
                Err(ToolHistoryProjectionError::InvalidToolHistoryProjection)
            ));
        }
    }

    #[test]
    fn non_object_subagent_calls_keep_their_exchange() {
        let calls = vec![
            subagent_call("rejected", "[]"),
            ToolCall::local(
                ToolCallId::new("valid").expect("id"),
                ToolName::new("read_file").expect("name"),
                r#"{"path":"file"}"#.to_owned(),
            ),
        ];
        let messages = vec![
            assistant(None, calls.clone()),
            tool_result("rejected", "subagent", "not executed"),
            tool_result("valid", "read_file", "contents"),
        ];
        let projected = project_subagent_request_messages(true, true, &messages, &route("test"), noop_replay)
            .expect("projection")
            .unwrap_or_else(|| messages.clone());
        assert_eq!(projected[0].tool_calls().len(), 2);
        assert_eq!(projected[0].tool_calls()[0].id.as_str(), "rejected");
        assert_eq!(projected[0].tool_calls()[0].arguments_json, "[]");
        assert_eq!(projected[1].role(), Role::Tool);
        assert_eq!(projected[1].content(), Some("not executed"));
    }

    #[test]
    fn subagent_history_makes_removed_manager_actions_inert() {
        let calls = vec![subagent_call(
            "legacy-create",
            r#"{"command":{"create":{"name":"worker","mode":"persistent","prompt":"do it"}}}"#,
        )];
        let messages = vec![
            assistant(None, calls),
            tool_result("legacy-create", "subagent", "created"),
        ];
        let projected = project_subagent_request_messages(true, true, &messages, &route("test"), noop_replay)
            .expect("projection")
            .expect("changed");
        assert!(projected[0].tool_calls().is_empty());
        assert_eq!(projected[1].role(), Role::Assistant);
        assert!(
            projected[1]
                .content()
                .unwrap()
                .contains("Prior subagent create action completed")
        );
    }
}
