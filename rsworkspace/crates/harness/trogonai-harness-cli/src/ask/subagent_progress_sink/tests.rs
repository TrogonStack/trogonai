//! Unit tests for the `ask::subagent_progress_sink` module.

use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;

use trogonai_harness_agent::tool_presentation::{LifecycleDeliveryFailedError, ToolLifecycleSink};
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::{
    SubagentStatus, SubagentStatusRenderer, ToolCall, ToolCallId, ToolLifecycleId, ToolName, TurnId,
};

use crate::ask::run::{AskContext, ProcessQueuedPromptError, ProcessQueuedPromptFn};
use crate::ask::subagent_status_renderer::AskSubagentStatusRenderer;
use crate::ask::test_fixtures::{TestAskConfigDeps, test_prompt_run_deps_with_process, test_save_under_memory_home};

use std::sync::{Arc, Mutex};

use super::*;
use trogonai_harness_agent::subagent_progress::SubagentProgressBridge;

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

fn subagent_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"action":"run","task":"review the diff"}"#.into(),
    )
}

fn with_persisted_ask_context<Body, Out>(body: Body) -> Out
where
    Body: FnOnce(&mut AskContext<'_, OfflineTransport>) -> Out,
{
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    test_save_under_memory_home(&mut deps);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    futures_executor::block_on(ctx.initialize_session_stores()).expect("session stores open");
    body(&mut ctx)
}

#[test]
fn note_completion_and_take_completion_round_trip() {
    with_persisted_ask_context(|_ctx| {
        let slot = SubagentInvocationSlot::new();
        let call_id = ToolCallId::new("q-call").expect("a tool call id");
        let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
        slot.bind(&subagent_call(), lifecycle_id);
        let status = sample_status();
        slot.note_completion(&call_id, status.clone());
        assert_eq!(slot.take_completion(&call_id).as_ref(), Some(&status));
        assert!(slot.take_completion(&call_id).is_none());
    });
}

#[test]
fn clear_resets_completion_state() {
    with_persisted_ask_context(|_ctx| {
        let slot = SubagentInvocationSlot::new();
        let call_id = ToolCallId::new("q-call").expect("a tool call id");
        let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
        slot.bind(&subagent_call(), lifecycle_id);
        slot.note_completion(&call_id, sample_status());
        slot.clear(&call_id);
        assert!(slot.take_completion(&call_id).is_none());
    });
}

#[test]
fn bind_invocation_wires_a_progress_sink() {
    with_persisted_ask_context(|ctx| {
        let slot = SubagentInvocationSlot::new();
        let call_id = ToolCallId::new("q-call").expect("a tool call id");
        let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
        slot.bind(&subagent_call(), lifecycle_id);
        let sink = slot
            .progress_sink(ctx, &call_id)
            .expect("a bound invocation exposes a progress sink");
        sink.publish(&sample_status());
        assert_eq!(slot.take_completion(&call_id).as_ref(), Some(&sample_status()));
    });
}

#[test]
fn clear_resets_progress_sink_bindings() {
    with_persisted_ask_context(|ctx| {
        let slot = SubagentInvocationSlot::new();
        let call_id = ToolCallId::new("q-call").expect("a tool call id");
        let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
        slot.bind(&subagent_call(), lifecycle_id);
        slot.clear(&call_id);
        assert!(slot.progress_sink(ctx, &call_id).is_none());
    });
}

#[test]
fn progress_sink_without_bound_invocation_returns_none() {
    with_persisted_ask_context(|ctx| {
        let slot = SubagentInvocationSlot::new();
        let call_id = ToolCallId::new("q-call").expect("a tool call id");
        assert!(slot.progress_sink(ctx, &call_id).is_none());
    });
}

#[test]
fn bind_invocation_twice_resets_last_status() {
    with_persisted_ask_context(|_ctx| {
        let slot = SubagentInvocationSlot::new();
        let call_id = ToolCallId::new("q-call").expect("a tool call id");
        let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
        slot.bind(&subagent_call(), lifecycle_id.clone());
        slot.note_completion(&call_id, sample_status());
        slot.bind(&subagent_call(), lifecycle_id);
        assert!(slot.take_completion(&call_id).is_none());
    });
}

#[test]
fn publish_stores_the_latest_status_sample() {
    with_persisted_ask_context(|ctx| {
        let slot = SubagentInvocationSlot::new();
        let call_id = ToolCallId::new("q-call").expect("a tool call id");
        let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
        slot.bind(&subagent_call(), lifecycle_id);
        let sink = slot
            .progress_sink(ctx, &call_id)
            .expect("a bound invocation exposes a progress sink");
        let first = sample_status();
        let mut second = first.clone();
        second.model = "openai/gpt-5.5".into();
        sink.publish(&first);
        sink.publish(&second);
        assert_eq!(slot.take_completion(&call_id).as_ref(), Some(&second));
    });
}

#[test]
fn publish_renders_model_into_the_progress_row() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = true;
        let slot = SubagentInvocationSlot::new();
        let call_id = ToolCallId::new("q-call").expect("a tool call id");
        let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
        slot.bind(&subagent_call(), lifecycle_id);
        let status = sample_status();
        let renderer = AskSubagentStatusRenderer::new(ctx);
        let mut buf = [0_u8; 256];
        let line = renderer.render(&mut buf, &status);
        assert!(line.contains("gpt-5"));
        let sink = slot
            .progress_sink(ctx, &call_id)
            .expect("a bound invocation exposes a progress sink");
        sink.publish(&status);
        assert_eq!(slot.take_completion(&call_id).as_ref(), Some(&status));
    });
}

#[test]
fn two_concurrently_bound_calls_keep_separate_sinks_and_statuses() {
    with_persisted_ask_context(|ctx| {
        let slot = SubagentInvocationSlot::new();
        let fast_id = ToolCallId::new("call-fast").expect("a tool call id");
        let slow_id = ToolCallId::new("call-slow").expect("a tool call id");
        let fast_call = ToolCall::local(
            fast_id.clone(),
            ToolName::new("subagent").expect("a tool name"),
            r#"{"action":"run","task":"fast review"}"#.into(),
        );
        let slow_call = ToolCall::local(
            slow_id.clone(),
            ToolName::new("subagent").expect("a tool name"),
            r#"{"action":"run","task":"slow review"}"#.into(),
        );
        slot.bind(&fast_call, ToolLifecycleId::new(TurnId::new(1), fast_id.clone()));
        slot.bind(&slow_call, ToolLifecycleId::new(TurnId::new(1), slow_id.clone()));

        let fast_sink = slot
            .progress_sink(ctx, &fast_id)
            .expect("the fast call exposes its own progress sink");
        let slow_sink = slot
            .progress_sink(ctx, &slow_id)
            .expect("the slow call exposes its own progress sink");

        let mut fast_status = sample_status();
        fast_status.model = "openai/gpt-5-fast".into();
        fast_sink.publish(&fast_status);

        assert_eq!(slot.take_completion(&fast_id).as_ref(), Some(&fast_status));
        assert!(
            slot.take_completion(&slow_id).is_none(),
            "the slow sibling has not published a status yet"
        );

        let mut slow_status = sample_status();
        slow_status.model = "openai/gpt-5-slow".into();
        slow_sink.publish(&slow_status);
        assert_eq!(slot.take_completion(&slow_id).as_ref(), Some(&slow_status));

        slot.clear(&fast_id);
        assert!(slot.progress_sink(ctx, &fast_id).is_none());
        assert!(
            slot.progress_sink(ctx, &slow_id).is_some(),
            "clearing one call must not clear its sibling"
        );
    });
}

#[test]
fn publish_builds_a_two_line_progress_row_with_task_label() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = true;
        ctx.statusline_session = true;
        let renderer = AskSubagentStatusRenderer::new(ctx);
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
    });
}

#[test]
fn command_schema_calls_do_not_publish_progress_rows() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = true;
        let renderer = AskSubagentStatusRenderer::new(ctx);
        let rows = CaptureRows {
            text: Arc::new(Mutex::new(None)),
        };
        let call = ToolCall::local(
            ToolCallId::new("call-create-progress").expect("a tool call id"),
            ToolName::new("subagent").expect("a tool name"),
            r#"{"command":{"create":{"name":"reviewer","mode":"one_off","prompt":"review auth"}}}"#.into(),
        );
        let bridge = SubagentProgressBridge::new(
            &call,
            ToolLifecycleId::new(
                TurnId::new(1),
                ToolCallId::new("call-create-progress").expect("a tool call id"),
            ),
            &renderer,
            &rows,
        );
        bridge.publish(&SubagentStatus {
            session_title: None,
            model: "openai/gpt-5".into(),
            effort: ReasoningEffort::Auto,
            input_tokens: 4_000,
            context_window: Some(100_000),
        });
        assert!(rows.text.lock().expect("lock").is_none());
    });
}

#[test]
fn bridge_publishes_message_action_labels() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = true;
        let renderer = AskSubagentStatusRenderer::new(ctx);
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
        bridge.publish(&SubagentStatus {
            session_title: None,
            model: "openai/gpt-5".into(),
            effort: ReasoningEffort::Auto,
            input_tokens: 4_000,
            context_window: Some(100_000),
        });
        let row = rows.text.lock().expect("lock").clone().expect("a progress row");
        assert!(row.contains("Reviewer working"));
        assert!(row.contains("check auth"));
    });
}

#[test]
fn inspect_command_schema_calls_do_not_publish_progress_rows() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = true;
        let renderer = AskSubagentStatusRenderer::new(ctx);
        let rows = CaptureRows {
            text: Arc::new(Mutex::new(None)),
        };
        let call = ToolCall::local(
            ToolCallId::new("call-inspect-progress").expect("a tool call id"),
            ToolName::new("subagent").expect("a tool name"),
            r#"{"command":{"inspect":{"id":"00000000-0000-4000-8000-000000000099","sections":["status"]}}}"#.into(),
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
        bridge.publish(&SubagentStatus {
            session_title: None,
            model: "openai/gpt-5".into(),
            effort: ReasoningEffort::Auto,
            input_tokens: 4_000,
            context_window: Some(100_000),
        });
        assert!(rows.text.lock().expect("lock").is_none());
    });
}

#[test]
fn lifecycle_command_schema_calls_do_not_publish_progress_rows() {
    with_persisted_ask_context(|ctx| {
        ctx.statusline_context = true;
        let renderer = AskSubagentStatusRenderer::new(ctx);
        let rows = CaptureRows {
            text: Arc::new(Mutex::new(None)),
        };
        let call = ToolCall::local(
            ToolCallId::new("call-lifecycle-progress").expect("a tool call id"),
            ToolName::new("subagent").expect("a tool name"),
            r#"{"command":{"lifecycle":{"id":"00000000-0000-4000-8000-000000000099","action":"cancel"}}}"#.into(),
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
        bridge.publish(&SubagentStatus {
            session_title: None,
            model: "openai/gpt-5".into(),
            effort: ReasoningEffort::Auto,
            input_tokens: 4_000,
            context_window: Some(100_000),
        });
        assert!(rows.text.lock().expect("lock").is_none());
    });
}
