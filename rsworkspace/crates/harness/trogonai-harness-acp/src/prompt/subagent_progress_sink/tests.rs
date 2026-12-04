use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{SubagentStatus, SubagentStatusRenderer, ToolCallId, ToolLifecycleId, TurnId};

use crate::prompt::context::AcpContext;
use crate::prompt::subagent_test_support::{
    create_tool_call, inspect_tool_call, lifecycle_tool_call, prompt_handles_with_subagent_store, subagent_call,
    turn_ctx,
};

use std::sync::{Arc, Mutex};

use super::*;
use crate::fixture::{Collected, active_session, server_state_writing};
use trogonai_harness_types::{ToolCall, ToolName};

/// Keeps the text of the last progress row pushed to it.
struct CaptureRows {
    text: Arc<Mutex<Option<String>>>,
}

impl ToolLifecycleSink for CaptureRows {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        if let ToolLifecycleEvent::Progress { text, .. } = event {
            *self.text.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(text);
        }
        Ok(())
    }
}

fn sample_status() -> SubagentStatus {
    SubagentStatus {
        session_title: Some("child".into()),
        model: "openai/gpt-5".into(),
        effort: ReasoningEffort::Auto,
        input_tokens: 4_000,
        context_window: Some(100_000),
    }
}

fn turn_ctx_without_store() -> AcpContext<OfflineTransport> {
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(active_session());
    turn_ctx(state.prompt_handles().expect("a session to run in"))
}

#[test]
fn note_completion_and_take_completion_round_trip() {
    let slot = SubagentInvocationSlot::new();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    slot.bind(&subagent_call(), lifecycle_id);
    let status = sample_status();
    slot.note_completion(&call_id, status.clone());
    assert_eq!(slot.take_completion(&call_id).as_ref(), Some(&status));
    assert!(slot.take_completion(&call_id).is_none());
}

#[test]
fn clear_resets_completion_state() {
    let slot = SubagentInvocationSlot::new();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    slot.bind(&subagent_call(), lifecycle_id);
    slot.note_completion(&call_id, sample_status());
    slot.clear(&call_id);
    assert!(slot.take_completion(&call_id).is_none());
}

#[test]
fn bind_invocation_wires_a_progress_sink() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let slot = SubagentInvocationSlot::new();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    slot.bind(&subagent_call(), lifecycle_id);
    let sink = slot
        .progress_sink(&ctx, &call_id)
        .expect("a bound invocation exposes a progress sink");
    sink.publish(&sample_status());
    assert_eq!(slot.take_completion(&call_id).as_ref(), Some(&sample_status()));
}

#[test]
fn clear_resets_progress_sink_bindings() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let slot = SubagentInvocationSlot::new();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    slot.bind(&subagent_call(), lifecycle_id);
    slot.clear(&call_id);
    assert!(slot.progress_sink(&ctx, &call_id).is_none());
}

#[test]
fn publish_renders_model_into_the_progress_row() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let slot = SubagentInvocationSlot::new();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    slot.bind(&subagent_call(), lifecycle_id);
    let status = sample_status();
    let mut buf = [0_u8; 256];
    let line = AcpSubagentStatusRenderer::new(Rc::clone(&ctx)).render(&mut buf, &status);
    assert!(line.contains("gpt-5"));
    let sink = slot
        .progress_sink(&ctx, &call_id)
        .expect("a bound invocation exposes a progress sink");
    sink.publish(&status);
    assert_eq!(slot.take_completion(&call_id).as_ref(), Some(&status));
}

#[test]
fn progress_sink_without_bound_invocation_returns_none() {
    let ctx = Rc::new(RefCell::new(turn_ctx_without_store()));
    let slot = SubagentInvocationSlot::new();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    assert!(slot.progress_sink(&ctx, &call_id).is_none());
}

#[test]
fn bind_invocation_twice_resets_last_status() {
    let slot = SubagentInvocationSlot::new();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    slot.bind(&subagent_call(), lifecycle_id.clone());
    slot.note_completion(&call_id, sample_status());
    slot.bind(&subagent_call(), lifecycle_id);
    assert!(slot.take_completion(&call_id).is_none());
}

#[test]
fn publish_stores_the_latest_status_sample() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let slot = SubagentInvocationSlot::new();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    slot.bind(&subagent_call(), lifecycle_id);
    let sink = slot
        .progress_sink(&ctx, &call_id)
        .expect("a bound invocation exposes a progress sink");
    let first = sample_status();
    let mut second = first.clone();
    second.model = "openai/gpt-5.5".into();
    sink.publish(&first);
    sink.publish(&second);
    assert_eq!(slot.take_completion(&call_id).as_ref(), Some(&second));
}

#[test]
fn two_concurrently_bound_calls_keep_separate_sinks_and_statuses() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let slot = SubagentInvocationSlot::new();
    let fast_id = ToolCallId::new("call-fast").expect("a tool call id");
    let slow_id = ToolCallId::new("call-slow").expect("a tool call id");
    slot.bind(
        &create_tool_call("fast task", "call-fast"),
        ToolLifecycleId::new(TurnId::new(1), fast_id.clone()),
    );
    slot.bind(
        &create_tool_call("slow task", "call-slow"),
        ToolLifecycleId::new(TurnId::new(1), slow_id.clone()),
    );

    let fast_sink = slot
        .progress_sink(&ctx, &fast_id)
        .expect("the fast call has its own progress sink");
    let slow_sink = slot
        .progress_sink(&ctx, &slow_id)
        .expect("the slow call has its own progress sink");

    let mut fast_status = sample_status();
    fast_status.model = "openai/gpt-5-fast".into();
    let mut slow_status = sample_status();
    slow_status.model = "openai/gpt-5-slow".into();
    fast_sink.publish(&fast_status);
    slow_sink.publish(&slow_status);

    assert_eq!(slot.take_completion(&fast_id).as_ref(), Some(&fast_status));
    assert_eq!(slot.take_completion(&slow_id).as_ref(), Some(&slow_status));

    slot.clear(&fast_id);
    assert!(slot.progress_sink(&ctx, &fast_id).is_none());
    assert!(slot.progress_sink(&ctx, &slow_id).is_some());
}

#[test]
fn bridge_publishes_task_label_when_session_title_is_missing() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let renderer = AcpSubagentStatusRenderer::new(Rc::clone(&ctx));
    let rows = CaptureRows {
        text: Arc::new(Mutex::new(None)),
    };
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("q-call").expect("a tool call id"));
    let call = subagent_call();
    let bridge = SubagentProgressBridge::new(&call, lifecycle_id, &renderer, &rows);
    bridge.publish(&SubagentStatus {
        session_title: None,
        model: "openai/gpt-5".into(),
        effort: ReasoningEffort::Auto,
        input_tokens: 4_000,
        context_window: Some(100_000),
    });
    let row = rows.text.lock().expect("lock").clone().expect("a progress row");
    assert!(row.contains("review the diff"));
    assert!(row.contains("gpt-5"));
}

#[test]
fn command_schema_calls_do_not_publish_progress_rows() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let renderer = AcpSubagentStatusRenderer::new(Rc::clone(&ctx));
    let rows = CaptureRows {
        text: Arc::new(Mutex::new(None)),
    };
    let call = create_tool_call("review auth", "call-create-progress");
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new("call-create-progress").expect("a tool call id"),
        ),
        &renderer,
        &rows,
    );
    bridge.publish(&sample_status());
    assert!(rows.text.lock().expect("lock").is_none());
}

#[test]
fn bridge_still_publishes_for_legacy_run_action_calls() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let renderer = AcpSubagentStatusRenderer::new(Rc::clone(&ctx));
    let rows = CaptureRows {
        text: Arc::new(Mutex::new(None)),
    };
    let call = subagent_call();
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new("call-run-progress").expect("a tool call id"),
        ),
        &renderer,
        &rows,
    );
    bridge.publish(&sample_status());
    let row = rows.text.lock().expect("lock").clone().expect("a progress row");
    assert!(row.contains("review the diff"));
}

#[test]
fn bridge_publishes_message_action_labels() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let renderer = AcpSubagentStatusRenderer::new(Rc::clone(&ctx));
    let rows = CaptureRows {
        text: Arc::new(Mutex::new(None)),
    };
    let call = ToolCall::local(
        ToolCallId::new("call-message").expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"action":"message","agent":"Reviewer","message":"check auth"}"#.into(),
    );
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("call-message").expect("a tool call id")),
        &renderer,
        &rows,
    );
    bridge.publish(&sample_status());
    let row = rows.text.lock().expect("lock").clone().expect("a progress row");
    assert!(row.contains("Reviewer working"));
    assert!(row.contains("check auth"));
}

#[test]
fn inspect_command_schema_calls_do_not_publish_progress_rows() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let renderer = AcpSubagentStatusRenderer::new(Rc::clone(&ctx));
    let rows = CaptureRows {
        text: Arc::new(Mutex::new(None)),
    };
    let call = inspect_tool_call(
        crate::prompt::subagent_test_support::MISSING_CHILD,
        "call-inspect-progress",
    );
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new("call-inspect-progress").expect("a tool call id"),
        ),
        &renderer,
        &rows,
    );
    bridge.publish(&sample_status());
    assert!(rows.text.lock().expect("lock").is_none());
}

#[test]
fn lifecycle_command_schema_calls_do_not_publish_progress_rows() {
    let ctx = Rc::new(RefCell::new(turn_ctx(prompt_handles_with_subagent_store())));
    let renderer = AcpSubagentStatusRenderer::new(Rc::clone(&ctx));
    let rows = CaptureRows {
        text: Arc::new(Mutex::new(None)),
    };
    let call = lifecycle_tool_call(
        crate::prompt::subagent_test_support::MISSING_CHILD,
        "call-lifecycle-progress",
    );
    let bridge = SubagentProgressBridge::new(
        &call,
        ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new("call-lifecycle-progress").expect("a tool call id"),
        ),
        &renderer,
        &rows,
    );
    bridge.publish(&sample_status());
    assert!(rows.text.lock().expect("lock").is_none());
}
