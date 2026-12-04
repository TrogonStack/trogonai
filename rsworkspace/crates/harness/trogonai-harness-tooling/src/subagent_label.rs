//! Naming a subagent call for the person watching it.

use serde_json::Value;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::ToolCall;

use crate::tool_args::ToolArguments;

mod constants;
use constants::{NAME_ENCODE_LIMIT, PREVIEW_BUFFER_BYTES, PREVIEW_ENCODE_LIMIT, PREVIEW_SCAN_LIMIT};

/// How a steering message was delivered to a child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteeringDelivery {
    /// The message is waiting to be applied.
    Queued,
    /// The child applied it.
    Applied,
    /// The child refused or could not apply it.
    NotApplied,
}

impl SteeringDelivery {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "applied" => Some(Self::Applied),
            "not_applied" => Some(Self::NotApplied),
            _ => None,
        }
    }
}

/// What a subagent call looks like while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentActionState {
    /// The subagent's identity line only.
    Identity,
    /// The subagent is working.
    Active,
    /// The subagent is still running after a pending result.
    Pending,
    /// The subagent finished normally.
    Completed,
    /// A steering message receipt.
    Feedback(SteeringDelivery),
    /// The subagent stopped with a reason string.
    Stopped(&'static str),
}

/// A subagent label and optional detail line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentAction {
    /// The primary label.
    pub label: String,
    /// The secondary detail, often empty.
    pub detail: String,
}

/// Builds a subagent label and detail for one call and state.
///
/// Invalid requests have no projection.
#[must_use]
pub fn subagent_action(call: &ToolCall, state: SubagentActionState) -> Option<SubagentAction> {
    if call.name.as_str() != "subagent" {
        return None;
    }
    let arguments = ToolArguments::parse(&call.arguments_json).ok()?;
    let fields = arguments.fields();
    let args = match fields.get("request") {
        Some(Value::Object(request)) => request,
        _ => fields,
    };
    let action = args.get("action")?.as_str()?;
    let named = action == "message";
    if !named && action != "run" {
        return None;
    }
    if matches!(state, SubagentActionState::Feedback(_)) && !named {
        return None;
    }
    let raw_name = if named {
        args.get("agent")?.as_str()?
    } else {
        "Subagent"
    };
    let raw_preview = args.get(if named { "message" } else { "task" })?.as_str()?;
    let name = TerminalSafe::encode(raw_name.as_bytes(), NAME_ENCODE_LIMIT).into_string();
    let preview = subagent_preview(raw_preview);
    let label = match state {
        SubagentActionState::Identity => name,
        SubagentActionState::Active => format!("{name} working"),
        SubagentActionState::Pending => format!("{name} still running"),
        SubagentActionState::Completed => {
            if named {
                format!("{name} replied")
            } else {
                format!("{name} finished")
            }
        }
        SubagentActionState::Feedback(delivery) => {
            let word = match delivery {
                SteeringDelivery::Queued => "queued",
                SteeringDelivery::Applied => "applied",
                SteeringDelivery::NotApplied => "not applied",
            };
            format!("{name} feedback {word}")
        }
        SubagentActionState::Stopped(reason) => match reason {
            "Failed" => format!("{name} failed"),
            "Busy" => format!("{name} busy; message not sent"),
            "Cancelled" | "Interrupted" => format!("{name} interrupted"),
            other => format!("{other} {name}"),
        },
    };
    let detail = if preview.is_empty() {
        String::new()
    } else {
        format!("· {preview}")
    };
    Some(SubagentAction { label, detail })
}

fn subagent_preview(raw: &str) -> String {
    let source = if raw.len() > PREVIEW_SCAN_LIMIT {
        &raw[..utf8_backward_boundary(raw, PREVIEW_SCAN_LIMIT)]
    } else {
        raw
    };
    let mut buffer = [0u8; PREVIEW_BUFFER_BYTES];
    let mut len = 0;
    let mut pending_space = false;
    for byte in source.bytes() {
        if byte.is_ascii_whitespace() {
            pending_space = len > 0;
            continue;
        }
        if pending_space {
            buffer[len] = b' ';
            len += 1;
            pending_space = false;
        }
        if len == buffer.len() {
            break;
        }
        buffer[len] = byte;
        len += 1;
        if len == buffer.len() {
            break;
        }
    }
    TerminalSafe::encode(&buffer[..len], PREVIEW_ENCODE_LIMIT).into_string()
}

fn utf8_backward_boundary(text: &str, max_bytes: usize) -> usize {
    if text.len() <= max_bytes {
        return text.len();
    }
    let mut index = max_bytes;
    while index > 0 && (text.as_bytes()[index] & 0b1100_0000) == 0b1000_0000 {
        index -= 1;
    }
    index
}

/// A subagent status receipt or pending result, as one plain line.
#[must_use]
pub fn subagent_status_line(call: &ToolCall, output: &str) -> Option<String> {
    if call.name.as_str() != "subagent" {
        return None;
    }
    let parsed: Value = serde_json::from_str(output).ok()?;
    let Value::Object(fields) = parsed else {
        return None;
    };
    if let Some(value) = fields.get("delivery").and_then(Value::as_str) {
        let delivery = SteeringDelivery::parse(value)?;
        let ok = fields.get("ok")?.as_bool()?;
        if ok != (delivery != SteeringDelivery::NotApplied) {
            return None;
        }
        return format_subagent_plain_action(call, SubagentActionState::Feedback(delivery));
    }
    if !fields.get("pending").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let ok = fields.get("ok")?.as_bool()?;
    if !ok {
        return None;
    }
    format_subagent_plain_action(call, SubagentActionState::Pending)
}

/// Only structured child terminal failures change the failure label.
#[must_use]
pub fn subagent_failure_label(call: &ToolCall, output: &str) -> &'static str {
    if call.name.as_str() != "subagent" {
        return "Failed";
    }
    let Ok(parsed) = serde_json::from_str::<Value>(output) else {
        return "Failed";
    };
    let Value::Object(fields) = parsed else {
        return "Failed";
    };
    if fields.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return "Failed";
    }
    match fields.get("error_code").and_then(Value::as_str) {
        Some("child_busy") => "Busy",
        Some("feedback_capacity" | "operation_conflict" | "override_after_create") => "Message not sent to",
        Some("child_cancelled" | "child_interrupted") => "Interrupted",
        _ => "Failed",
    }
}

/// One plain subagent row for a surface that draws a single line.
#[must_use]
pub fn format_subagent_plain_action(call: &ToolCall, state: SubagentActionState) -> Option<String> {
    let action = subagent_action(call, state)?;
    if action.detail.is_empty() {
        Some(action.label)
    } else {
        Some(format!("{} {}", action.label, action.detail))
    }
}

#[cfg(test)]
mod tests;
