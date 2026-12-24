//! Recognising a call that repeats one an interruption left unanswered.
//!
//! A turn that dies while an MCP call runs is resumed with that call answered as possibly
//! executed, and a model that still wants the effect asks for it again under a new call id,
//! because a call id that already has an answer is never given to another call. An idempotency key made from the new
//! id would tell the server this is a different action, and the server could apply it twice.
//!
//! Which call repeats which is read from the turn's own messages, so it needs no record of its
//! own and survives as many restarts as the messages do.

use std::collections::VecDeque;

use trogonai_harness_mcp::runtime::{not_selected_output, stale_definition_output};
use trogonai_harness_session::{AWAITING_APPROVAL_TOOL_OUTPUT, INTERRUPTED_TOOL_OUTPUT};
use trogonai_harness_tooling::mcp_registry::{CallOperation, unsupported_tool_message};
use trogonai_harness_types::script_tool::is_script_tool;
use trogonai_harness_types::{Message, ToolCall, ToolCallId, ToolStatus};

use crate::execution_memory::durable_call_id;

/// A matching call whose answer has not been reached yet.
struct Running<'a> {
    id: &'a ToolCallId,
    operation: ToolCallId,
    repeats: bool,
}

/// The operation `call` asks for: its own, or that of the earliest interrupted call to the same
/// tool with equal arguments that no call has repeated yet.
///
/// Each interrupted call is repeated once, so a model that wants the effect a second time gets
/// a new operation for its next call. A repeat that is itself interrupted leaves the operation
/// to be repeated again, and so does one that never reached the server.
#[must_use]
pub fn operation_of(current_turn_messages: &[Message], call: &ToolCall) -> CallOperation {
    let arguments = arguments_of(call);
    let mut unrepeated: VecDeque<ToolCallId> = VecDeque::new();
    let mut running: Vec<Running<'_>> = Vec::new();
    for message in current_turn_messages {
        match message {
            Message::Assistant { tool_calls, .. } => {
                for asked in tool_calls {
                    // The turn holds the call being run too, and what comes after it is later.
                    if asked.id == call.id {
                        return operation(unrepeated.pop_front(), call);
                    }
                    if same_tool(asked, call) && arguments_of(asked) == arguments {
                        let CallOperation { call, repeats } = operation(unrepeated.pop_front(), asked);
                        running.push(Running {
                            id: &asked.id,
                            operation: call,
                            repeats,
                        });
                    }
                }
            }
            Message::ToolResult {
                tool_call_id,
                content,
                status,
                ..
            } => {
                let Some(index) = running.iter().position(|running| running.id == tool_call_id) else {
                    continue;
                };
                let answered = running.remove(index);
                if content == INTERRUPTED_TOOL_OUTPUT || (answered.repeats && never_sent(call, content, *status)) {
                    unrepeated.push_back(answered.operation);
                }
            }
            _ => {}
        }
    }
    operation(unrepeated.pop_front(), call)
}

fn operation(repeated: Option<ToolCallId>, call: &ToolCall) -> CallOperation {
    CallOperation {
        repeats: repeated.is_some(),
        // Restored messages hold the durable form of an id, so the first call's key uses it too.
        call: repeated.unwrap_or_else(|| durable_call_id(&call.id)),
    }
}

/// Whether both calls are to one tool. A script interrupted before its tool was renamed is
/// repeated under the new name.
fn same_tool(asked: &ToolCall, call: &ToolCall) -> bool {
    asked.name == call.name || (is_script_tool(asked.name.as_str()) && is_script_tool(call.name.as_str()))
}

/// Whether the answer says the harness stopped the call before any server saw it.
fn never_sent(call: &ToolCall, content: &str, status: ToolStatus) -> bool {
    // A refusal the model ran into twice is stored with a note behind it.
    let content = crate::tool_admission::without_identical_failure_escalation(content);
    status == ToolStatus::Denied
        || content == AWAITING_APPROVAL_TOOL_OUTPUT
        || content == not_selected_output(call.name.as_str())
        || content == stale_definition_output(call.name.as_str())
        || content == unsupported_tool_message(call.name.as_str())
}

/// The arguments as a value, so spacing and key order do not tell two calls apart.
fn arguments_of(call: &ToolCall) -> Result<serde_json::Value, &str> {
    serde_json::from_str(&call.arguments_json).map_err(|_| call.arguments_json.as_str())
}

#[cfg(test)]
mod tests;
