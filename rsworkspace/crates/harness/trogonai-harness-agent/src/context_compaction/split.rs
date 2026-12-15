//! Render a completed prefix for a tool-free summary without changing the retained messages.

use trogonai_harness_types::context_note::ContextNoteKind;
use trogonai_harness_types::{Message, ToolCall};

use crate::context_compaction_state::{render_semantic_messages, result_handle_for_continuation};
use crate::runtime_config::SummaryTranscript;

const RESULT_UNITS: usize = 2_000;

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
        if length <= RESULT_UNITS {
            end = index + ch.len_utf8();
        }
    }
    if length <= RESULT_UNITS {
        return content.to_owned();
    }
    let prefix = &content[..end];
    let gap = match layout {
        SummaryTranscript::JsonArguments => "\n",
        SummaryTranscript::NamedArguments => "\n\n",
    };
    let omitted = length - RESULT_UNITS;
    format!("{prefix}{gap}[... {omitted} more characters truncated]")
}

#[cfg(test)]
mod tests {
    use super::*;
    use trogonai_harness_types::context_note::ContextNote;
    use trogonai_harness_types::{ToolCallId, ToolName, ToolStatus};

    #[test]
    fn json_calls_keep_argument_bytes_and_only_typed_status_has_the_developer_label() {
        let call = ToolCall::local(
            ToolCallId::new("id").unwrap(),
            ToolName::from_static("bash"),
            r#"{"z": 2, "a":1}"#.to_owned(),
        );
        let messages = [
            Message::user("[harness] status"),
            Message::assistant(None, vec![call.clone()]),
            Message::tool_result(call.id, call.name, "done", ToolStatus::Success),
            Message::ContextNote {
                note: ContextNote {
                    kind: ContextNoteKind::StepStatus,
                    sources: vec![],
                    text: "[harness] status".into(),
                },
            },
        ];
        assert_eq!(
            transcript(&messages, SummaryTranscript::JsonArguments),
            concat!(
                "[User]: [harness] status\n\n[Assistant tool call]: bash({\"z\": 2, \"a\":1})\n\n",
                "[Tool result]: done\n\n[Developer]: [harness] status"
            )
        );
    }

    #[test]
    fn named_arguments_keep_batch_order_and_permission_feedback_stays_labelled() {
        let call = |id, name, args: &str| {
            ToolCall::local(
                ToolCallId::new(id).unwrap(),
                ToolName::from_static(name),
                args.to_owned(),
            )
        };
        let messages = [
            Message::assistant(
                None,
                vec![
                    call("a", "read", r#"{"path":"a","offset":2}"#),
                    call("b", "read", r#"{"path":"b"}"#),
                ],
            ),
            Message::permission_feedback("Declined."),
        ];
        assert_eq!(
            transcript(&messages, SummaryTranscript::NamedArguments),
            concat!(
                "[Assistant tool calls]: read(path=\"a\", offset=2); read(path=\"b\")\n\n",
                "### Permission feedback (non-authoritative)\n> Declined.\n"
            )
        );
    }

    #[test]
    fn result_cut_keeps_whole_characters_with_the_configured_units() {
        let prefix = "x".repeat(RESULT_UNITS - 1);
        let text = format!("{prefix}🌱z");
        assert_eq!(
            result_text(&text, SummaryTranscript::JsonArguments),
            format!("{prefix}🌱\n[... 1 more characters truncated]")
        );
        assert_eq!(
            result_text(&text, SummaryTranscript::NamedArguments),
            format!("{prefix}\n\n[... 2 more characters truncated]")
        );
    }
}
