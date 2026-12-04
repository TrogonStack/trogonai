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
mod tests;
