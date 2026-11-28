//! Nested `request` wrappers for legacy `read_tool_result` history.

use trogonai_harness_types::{ArgumentIntegrity, Message};

use crate::terminal_request_arguments::project_read_tool_result_arguments;

/// Returns `None` when no assistant call needed wrapping.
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
            if call.argument_integrity() != ArgumentIntegrity::Valid {
                continue;
            }
            if call.name.as_str() != "read_tool_result" {
                continue;
            }
            let Some(arguments_json) = project_read_tool_result_arguments(&call.arguments_json) else {
                continue;
            };
            let owned = projected.get_or_insert_with(|| source.to_vec());
            if let Message::Assistant { tool_calls, .. } = &mut owned[message_index] {
                tool_calls[call_index].arguments_json = arguments_json;
            }
        }
    }
    projected
}

#[cfg(test)]
mod tests {
    use super::*;
    use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, ToolStatus};

    fn assistant(calls: Vec<ToolCall>) -> Message {
        Message::Assistant {
            content: None,
            tool_calls: calls,
            provider_replay: None,
            standalone_response: false,
        }
    }

    fn read_call(id: &str, arguments_json: &str) -> ToolCall {
        ToolCall::local(
            ToolCallId::new(id).expect("id"),
            ToolName::new("read_tool_result").expect("name"),
            arguments_json.to_owned(),
        )
    }

    #[test]
    fn legacy_read_tool_result_history_gains_one_nested_request_wrapper() {
        let calls = vec![
            read_call("legacy", r#"{"handle":"legacy.bin","start_byte":1,"byte_count":160}"#),
            read_call("nested", r#"{"request":{"handle":"new.bin","query":"needle"}}"#),
        ];
        let original_arguments = calls[0].arguments_json.clone();
        let messages = vec![assistant(calls.clone())];

        let projected = project_read_tool_result_request_messages(true, &messages).expect("projected");
        let Message::Assistant { tool_calls, .. } = &projected[0] else {
            panic!("assistant message");
        };
        assert_eq!(
            tool_calls[0].arguments_json,
            r#"{"request":{"handle":"legacy.bin","start_byte":1,"byte_count":160}}"#
        );
        assert_eq!(tool_calls[1].arguments_json, calls[1].arguments_json);
        assert_eq!(messages[0].tool_calls()[0].arguments_json, original_arguments);

        assert!(project_read_tool_result_request_messages(true, &projected).is_none());
        assert!(project_read_tool_result_request_messages(false, &messages).is_none());
    }

    #[test]
    fn non_assistant_messages_are_left_alone() {
        let messages = vec![Message::User {
            content: "hello".to_owned(),
            images: Vec::new(),
        }];
        assert!(project_read_tool_result_request_messages(true, &messages).is_none());
    }

    #[test]
    fn tool_results_do_not_trigger_projection() {
        let messages = vec![Message::ToolResult {
            tool_call_id: ToolCallId::new("legacy").expect("id"),
            tool_name: ToolName::new("read_tool_result").expect("name"),
            content: r#"{"handle":"legacy.bin"}"#.to_owned(),
            status: ToolStatus::Success,
            memory: None,
            created_at: None,
        }];
        assert!(project_read_tool_result_request_messages(true, &messages).is_none());
    }
}
