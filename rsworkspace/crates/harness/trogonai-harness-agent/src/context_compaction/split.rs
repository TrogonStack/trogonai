//! Render a completed prefix for a tool-free summary without changing the retained messages.

use trogonai_harness_types::context_note::ContextNoteKind;
use trogonai_harness_types::{Message, ToolCall};

use crate::constants::SUMMARY_TOOL_RESULT_UNITS;
use crate::context_compaction_state::{render_semantic_messages, result_handle_for_continuation};
use crate::runtime_config::SummaryTranscript;

pub(super) fn transcript(messages: &[Message], layout: SummaryTranscript) -> String {
    let mut parts = Vec::new();
    for message in messages {
        match message {
            Message::User { content, .. } => parts.push(format!("[User]: {content}")),
            Message::Assistant {
                content, tool_calls, ..
            } => {
                if let Some(text) = content.as_ref().filter(|text| !text.is_empty()) {
                    parts.push(format!("[Assistant]: {text}"));
                }
                if !tool_calls.is_empty() {
                    append_calls(&mut parts, tool_calls, layout);
                }
            }
            Message::ToolResult { content, memory, .. }
                if memory.as_ref().and_then(result_handle_for_continuation).is_none() =>
            {
                if !content.is_empty() || layout == SummaryTranscript::JsonArguments {
                    parts.push(format!("[Tool result]: {}", result_text(content, layout)));
                }
            }
            Message::ContextNote { note }
                if matches!(note.kind, ContextNoteKind::StepStatus | ContextNoteKind::AnswerStatus)
                    && layout == SummaryTranscript::JsonArguments =>
            {
                parts.push(format!("[Developer]: {}", note.text));
            }
            // Keep the ordinary trust labels and result handles for any additional runtime messages.
            _ => parts.push(render_semantic_messages(std::slice::from_ref(message))),
        }
    }
    parts.join("\n\n")
}

fn append_calls(parts: &mut Vec<String>, calls: &[ToolCall], layout: SummaryTranscript) {
    match layout {
        SummaryTranscript::JsonArguments => {
            for call in calls {
                let args = if call.arguments_json.is_empty() {
                    "{}"
                } else {
                    &call.arguments_json
                };
                parts.push(format!("[Assistant tool call]: {}({args})", call.name.as_str()));
            }
        }
        SummaryTranscript::NamedArguments => {
            let group = calls.iter().map(named_call).collect::<Vec<_>>().join("; ");
            parts.push(format!("[Assistant tool calls]: {group}"));
        }
    }
}

fn named_call(call: &ToolCall) -> String {
    let arguments = match serde_json::from_str::<serde_json::Value>(&call.arguments_json) {
        Ok(serde_json::Value::Object(fields)) => fields
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join(", "),
        _ => call.arguments_json.clone(),
    };
    format!("{}({arguments})", call.name.as_str())
}

fn result_text(content: &str, layout: SummaryTranscript) -> String {
    let mut length = 0;
    let mut end = 0;
    for (index, ch) in content.char_indices() {
        length += match layout {
            SummaryTranscript::JsonArguments => 1,
            SummaryTranscript::NamedArguments => ch.len_utf16(),
        };
        if length <= SUMMARY_TOOL_RESULT_UNITS {
            end = index + ch.len_utf8();
        }
    }
    if length <= SUMMARY_TOOL_RESULT_UNITS {
        return content.to_owned();
    }
    let prefix = &content[..end];
    let gap = match layout {
        SummaryTranscript::JsonArguments => "\n",
        SummaryTranscript::NamedArguments => "\n\n",
    };
    let omitted = length - SUMMARY_TOOL_RESULT_UNITS;
    format!("{prefix}{gap}[... {omitted} more characters truncated]")
}

#[cfg(test)]
mod tests;
