use super::super::tool::ShellTool;
use std::sync::Arc;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

use serde_json::json;

use super::*;

#[test]
fn interact_classification_follows_optional_input() {
    let cases = [
        (json!({"action":"interact","session_id":"shell-r"}), true, true),
        (
            json!({"action":"interact","session_id":"shell-r","chars":""}),
            true,
            true,
        ),
        (
            json!({"action":"interact","session_id":"shell-r","chars":"hello\n"}),
            false,
            false,
        ),
        (
            json!({"action":"interact","session_id":"shell-r","keys":[]}),
            true,
            true,
        ),
        (
            json!({"action":"interact","session_id":"shell-r","keys":["ctrl-c"]}),
            false,
            false,
        ),
    ];
    for (arguments, expect_reads_only, expect_process_local) in cases {
        let input = super::super::decode::try_decode(&arguments).expect("fixture decodes");
        assert_eq!(reads_only(&input), expect_reads_only);
        assert_eq!(is_process_local(&input), expect_process_local);
    }
}

#[test]
fn a_captured_run_is_not_process_local_when_tty_is_set() {
    let input = super::super::decode::try_decode(&json!({
        "action": "run",
        "command": "true",
        "tty": true,
    }))
    .expect("a tty run");
    assert!(!is_captured_command(&input));
    assert!(!is_process_local(&input));
}

#[test]
fn terminal_session_completed_action_label_matches_interact_and_stop() {
    let mut registry = Registry::new();
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
    )]
    let shell = Arc::new(ShellTool::new());
    registry.register(shell).expect("shell registers");

    let call = |id: &str, arguments: &str| {
        ToolCall::local(
            ToolCallId::new(id).expect("a call id"),
            ToolName::new("shell").expect("shell is a tool name"),
            arguments.to_owned(),
        )
    };

    assert_eq!(
        registry
            .terminal_session_completed_action_label(&call(
                "observe",
                r#"{"action":"interact","session_id":"shell-r"}"#
            ))
            .as_deref(),
        Some("Observed")
    );
    assert_eq!(
        registry
            .terminal_session_completed_action_label(&call(
                "send",
                r#"{"action":"interact","session_id":"shell-r","chars":"ls\n"}"#
            ))
            .as_deref(),
        Some("Sent input to")
    );
    assert_eq!(
        registry
            .terminal_session_completed_action_label(&call(
                "press",
                r#"{"action":"interact","session_id":"shell-r","keys":["enter"]}"#
            ))
            .as_deref(),
        Some("Sent input to")
    );
    assert_eq!(
        registry
            .terminal_session_completed_action_label(&call("stop", r#"{"action":"stop","session_id":"shell-r"}"#))
            .as_deref(),
        Some("Stopped")
    );
    assert!(
        registry
            .terminal_session_completed_action_label(&call("run", r#"{"action":"run","command":"printf ok"}"#))
            .is_none()
    );

    let read = ToolCall::local(
        ToolCallId::new("read").expect("a call id"),
        ToolName::new("read_file").expect("read_file is a tool name"),
        r#"{"path":"note.txt"}"#.to_owned(),
    );
    assert!(registry.terminal_session_completed_action_label(&read).is_none());
}
