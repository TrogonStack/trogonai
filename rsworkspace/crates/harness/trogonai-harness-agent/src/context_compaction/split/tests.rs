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
    let prefix = "x".repeat(SUMMARY_TOOL_RESULT_UNITS - 1);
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
