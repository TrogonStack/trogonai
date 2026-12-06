use trogonai_harness_tooling::subagent_label::{
    SubagentActionState, format_subagent_plain_action, subagent_failure_label,
};
use trogonai_harness_types::{ToolCallId, ToolName};

use crate::tool_presentation::LifecycleDeliveryFailedError;

use super::*;

struct CaptureRenderer;

impl SubagentStatusRenderer for CaptureRenderer {
    fn render<'buf>(&self, buf: &'buf mut [u8], status: &SubagentStatus) -> &'buf str {
        let line = format!(
            "{} · {} · {} · {}k",
            status.model,
            status.effort.display_label(),
            status.session_title.as_deref().unwrap_or("missing"),
            status.input_tokens / 1000
        );
        let end = line.len().min(buf.len());
        buf[..end].copy_from_slice(&line.as_bytes()[..end]);
        std::str::from_utf8(&buf[..end]).unwrap_or("")
    }
}

struct CaptureRows {
    text: std::sync::Mutex<Option<String>>,
}

impl ToolLifecycleSink for CaptureRows {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        if let ToolLifecycleEvent::Progress { text, .. } = event {
            *self.text.lock().expect("lock") = Some(text);
        }
        Ok(())
    }
}

struct EmptyRenderer;

impl SubagentStatusRenderer for EmptyRenderer {
    fn render<'buf>(&self, _buf: &'buf mut [u8], _status: &SubagentStatus) -> &'buf str {
        ""
    }
}

#[test]
fn publish_skips_lifecycle_rows_when_the_renderer_returns_empty() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"action":"run","task":"inspect auth"}"#.into(),
    );
    let rows = CaptureRows {
        text: std::sync::Mutex::new(None),
    };
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            trogonai_harness_types::TurnId::new(4),
            ToolCallId::new("child").expect("id"),
        ),
        &EmptyRenderer,
        &rows,
    );
    bridge.publish(&SubagentStatus {
        session_title: None,
        model: "openai/gpt-5.5".into(),
        effort: "high".parse().expect("effort"),
        input_tokens: 12_000,
        context_window: Some(100_000),
    });
    assert!(rows.text.lock().expect("lock").is_none());
}

#[test]
fn progress_publishes_a_complete_two_line_lifecycle_row() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"action":"run","task":"inspect auth"}"#.into(),
    );
    let rows = CaptureRows {
        text: std::sync::Mutex::new(None),
    };
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            trogonai_harness_types::TurnId::new(4),
            ToolCallId::new("child").expect("id"),
        ),
        &CaptureRenderer,
        &rows,
    );
    bridge.publish(&SubagentStatus {
        session_title: None,
        model: "openai/gpt-5.5".into(),
        effort: "high".parse().expect("effort"),
        input_tokens: 12_000,
        context_window: Some(100_000),
    });
    assert_eq!(
        rows.text.lock().expect("lock").as_deref(),
        Some("● Subagent working · inspect auth\n  openai/gpt-5.5 · high · Subagent · 12k")
    );
}

#[test]
fn progress_uses_the_named_agent_label_for_message_actions() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"action":"message","agent":"Reviewer","message":"check auth"}"#.into(),
    );
    let rows = CaptureRows {
        text: std::sync::Mutex::new(None),
    };
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            trogonai_harness_types::TurnId::new(4),
            ToolCallId::new("child").expect("id"),
        ),
        &CaptureRenderer,
        &rows,
    );
    bridge.publish(&SubagentStatus {
        session_title: None,
        model: "openai/gpt-5.5".into(),
        effort: "high".parse().expect("effort"),
        input_tokens: 12_000,
        context_window: Some(100_000),
    });
    let row = rows.text.lock().expect("lock").clone().expect("a row");
    assert!(row.contains("Reviewer working"));
    assert!(row.contains("check auth"));
}

#[test]
fn command_schema_calls_skip_progress_rows() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"command":{"create":{"name":"helper","mode":"one_off","prompt":"review"}}}"#.into(),
    );
    let rows = CaptureRows {
        text: std::sync::Mutex::new(None),
    };
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            trogonai_harness_types::TurnId::new(4),
            ToolCallId::new("child").expect("id"),
        ),
        &CaptureRenderer,
        &rows,
    );
    bridge.publish(&SubagentStatus {
        session_title: None,
        model: "openai/gpt-5.5".into(),
        effort: "high".parse().expect("effort"),
        input_tokens: 12_000,
        context_window: Some(100_000),
    });
    assert!(rows.text.lock().expect("lock").is_none());
}

#[test]
fn progress_uses_subagent_label_for_run_tasks_with_session_title() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"action":"run","task":"lint the crate"}"#.into(),
    );
    let rows = CaptureRows {
        text: std::sync::Mutex::new(None),
    };
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            trogonai_harness_types::TurnId::new(4),
            ToolCallId::new("child").expect("id"),
        ),
        &CaptureRenderer,
        &rows,
    );
    bridge.publish(&SubagentStatus {
        session_title: Some("worker".into()),
        model: "openai/gpt-5.5".into(),
        effort: "high".parse().expect("effort"),
        input_tokens: 12_000,
        context_window: Some(100_000),
    });
    let row = rows.text.lock().expect("lock").clone().expect("a row");
    assert!(row.contains("lint the crate"));
    assert!(row.contains("Subagent"));
}

#[test]
fn progress_uses_completed_label_for_finished_run_actions() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"action":"run","task":"lint the crate"}"#.into(),
    );
    let line = format_subagent_plain_action(&call, SubagentActionState::Completed).expect("a completed label");
    assert!(line.contains("Subagent finished"));
    assert!(line.contains("lint the crate"));
}

#[test]
fn progress_uses_busy_label_for_structured_child_busy_failures() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"action":"run","task":"lint the crate"}"#.into(),
    );
    let label = subagent_failure_label(&call, r#"{"ok":false,"error_code":"child_busy"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Stopped(label)).expect("line");
    assert!(line.contains("busy"));
}

#[test]
fn progress_uses_interrupted_label_for_structured_child_interruptions() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"action":"run","task":"lint the crate"}"#.into(),
    );
    let label = subagent_failure_label(&call, r#"{"ok":false,"error_code":"child_interrupted"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Stopped(label)).expect("line");
    assert!(line.contains("interrupted"));
}

#[test]
fn progress_uses_message_not_sent_label_for_feedback_capacity() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"action":"message","agent":"Reviewer","message":"check auth"}"#.into(),
    );
    let label = subagent_failure_label(&call, r#"{"ok":false,"error_code":"feedback_capacity"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Stopped(label)).expect("line");
    assert!(line.contains("Message not sent to"));
}

#[test]
fn configure_command_schema_calls_skip_progress_rows() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        r#"{"command":{"configure":{"id":"child-1","model":"openai/gpt-5"}}}"#.into(),
    );
    let rows = CaptureRows {
        text: std::sync::Mutex::new(None),
    };
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            trogonai_harness_types::TurnId::new(4),
            ToolCallId::new("child").expect("id"),
        ),
        &CaptureRenderer,
        &rows,
    );
    bridge.publish(&SubagentStatus {
        session_title: None,
        model: "openai/gpt-5.5".into(),
        effort: "high".parse().expect("effort"),
        input_tokens: 12_000,
        context_window: Some(100_000),
    });
    assert!(rows.text.lock().expect("lock").is_none());
}
