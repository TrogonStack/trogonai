use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;
use crate::fixture::{Collected, active_session, server_state_writing};
use crate::prompt::tool_identity_record::ToolIdentity;
use futures_executor::block_on;
use std::sync::Arc;
use trogonai_harness_host::Mode as PrivateMode;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;

fn empty_memory() -> ToolResultMemory {
    ToolResultMemory::inline(0, 0, false)
}

#[test]
fn execution_replay_plan_interleaves_assistant_text_and_orphan_results() {
    let state = server_state_writing(Collected::default());
    let cfg = crate::fixture::launch_config();
    let calls = [ToolCall::local(
        ToolCallId::new("a-call").expect("id"),
        ToolName::new("read_file").expect("name"),
        r#"{"path":"a.txt"}"#.to_owned(),
    )];
    let results = [
        PersistedToolResult {
            call: ToolCallId::new("a-call").expect("id"),
            tool_name: ToolName::new("read_file").expect("name"),
            status: PersistedToolStatus::Success,
            output: "alpha".to_owned(),
            memory: empty_memory(),
            provider_native: false,
            review_feedback: false,
            created_at: None,
            permission_feedback: Vec::new(),
        },
        PersistedToolResult {
            call: ToolCallId::new("q-call-lost1").expect("id"),
            tool_name: ToolName::new("write_file").expect("name"),
            status: PersistedToolStatus::Failure,
            output: "denied".to_owned(),
            memory: empty_memory(),
            provider_native: false,
            review_feedback: false,
            created_at: None,
            permission_feedback: Vec::new(),
        },
    ];
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: Some("working".to_owned()),
            tool_calls: calls.to_vec(),
            tool_results: results.to_vec(),
            provider_replay: None,
        }],
        ..ExecutionMemory::default()
    };
    let frames = plan_execution_replay(&state, &cfg, &execution);
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0], ReplayFrame::AssistantText("working".to_owned()));
    let ReplayFrame::ToolCall(first) = &frames[1] else {
        panic!("expected tool call");
    };
    assert_eq!(first.id, "a-call");
    assert_eq!(first.status, ToolCallStatus::Completed);
    assert_eq!(first.kind, ToolCallKind::Read);
    assert_eq!(first.content_text.as_deref(), Some("alpha"));
    let ReplayFrame::ToolCall(second) = &frames[2] else {
        panic!("expected orphan tool call");
    };
    assert_eq!(second.id, "q-call-lost1");
    assert_eq!(second.status, ToolCallStatus::Failed);
    assert!(second.raw_input.is_some());
}

#[test]
fn execution_replay_leaves_a_resultless_call_pending() {
    let state = server_state_writing(Collected::default());
    let cfg = crate::fixture::launch_config();
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: None,
            tool_calls: vec![ToolCall::local(
                ToolCallId::new("call_pending").expect("id"),
                ToolName::new("read_file").expect("name"),
                r#"{"path":"a.txt"}"#.to_owned(),
            )],
            tool_results: Vec::new(),
            provider_replay: None,
        }],
        ..ExecutionMemory::default()
    };

    let frames = plan_execution_replay(&state, &cfg, &execution);

    assert_eq!(frames.len(), 1);
    let ReplayFrame::ToolCall(call) = &frames[0] else {
        panic!("expected tool call");
    };
    assert_eq!(call.status, ToolCallStatus::Pending);
    assert!(call.content_text.is_none());
}

#[test]
fn execution_replay_redacts_arguments_and_clips_result_content() {
    let state = server_state_writing(Collected::default());
    let cfg = crate::fixture::launch_config();
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: None,
            tool_calls: vec![ToolCall::local(
                ToolCallId::new("call_secret").expect("id"),
                ToolName::new("run_command").expect("name"),
                r#"{"command":"echo ok","api_key":"sk-live-secret"}"#.to_owned(),
            )],
            tool_results: vec![PersistedToolResult {
                call: ToolCallId::new("call_secret").expect("id"),
                tool_name: ToolName::new("run_command").expect("name"),
                status: PersistedToolStatus::Success,
                output: "x".repeat(500),
                memory: empty_memory(),
                provider_native: false,
                review_feedback: false,
                created_at: None,
                permission_feedback: Vec::new(),
            }],
            provider_replay: None,
        }],
        ..ExecutionMemory::default()
    };

    let frames = plan_execution_replay(&state, &cfg, &execution);

    let ReplayFrame::ToolCall(call) = &frames[0] else {
        panic!("expected tool call");
    };
    let raw_input = call.raw_input.as_ref().expect("masked arguments");
    assert_eq!(raw_input["api_key"], "[REDACTED]");
    assert_eq!(call.content_text.as_deref().map(str::len), Some(200));
}

#[test]
fn a_replayed_call_the_registry_does_not_know_carries_its_remembered_mcp_identity() {
    let mut state = server_state_writing(Collected::default());
    let cfg = crate::fixture::launch_config();
    let active = active_session();
    block_on(active.tool_identity_record.borrow_mut().remember(
        None,
        "mcp_mini_browser_eval",
        ToolIdentity {
            server: "mini".to_owned(),
            tool: "browser_eval".to_owned(),
            title: Some("Evaluate JavaScript".to_owned()),
        },
    ))
    .expect("room for a new name");
    state.active_session = Some(active);
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: None,
            tool_calls: vec![ToolCall::local(
                ToolCallId::new("call_mcp").expect("id"),
                ToolName::new("mcp_mini_browser_eval").expect("name"),
                "{}".to_owned(),
            )],
            tool_results: Vec::new(),
            provider_replay: None,
        }],
        ..ExecutionMemory::default()
    };

    let frames = plan_execution_replay(&state, &cfg, &execution);

    assert_eq!(frames.len(), 1);
    let ReplayFrame::ToolCall(call) = &frames[0] else {
        panic!("expected tool call");
    };
    assert_eq!(call.title, "Evaluate JavaScript");
    let mcp = call.meta.mcp.as_ref().expect("a remembered mcp identity");
    assert_eq!(mcp.server, "mini");
    assert_eq!(mcp.tool, "browser_eval");
    assert!(!call.meta.internal);
}

fn memory_capability() -> trogonai_harness_session::child_store::SessionChildCapability {
    let dir = MemoryPrivateDir::with_mode(PrivateMode::PRIVATE_DIR) as Arc<dyn PrivateDirHandle>;
    block_on(trogonai_harness_session::child_store::SessionChildCapability::init(
        dir,
        "/s",
        Mode::Writable,
    ))
    .expect("a capability over a private directory")
}

#[test]
fn a_restored_session_replays_a_tool_call_persisted_before_the_restore() {
    let mut state = server_state_writing(Collected::default());
    let cfg = crate::fixture::launch_config();
    let active = active_session();
    let mut capability = memory_capability();
    block_on(active.tool_identity_record.borrow_mut().remember(
        Some(&mut capability),
        "mcp_mini_browser_eval",
        ToolIdentity {
            server: "mini".to_owned(),
            tool: "browser_eval".to_owned(),
            title: None,
        },
    ))
    .expect("room for a new name");
    let restored = block_on(Record::load(&mut capability)).expect("a readable record");
    *active.tool_identity_record.borrow_mut() = restored;
    state.active_session = Some(active);
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: None,
            tool_calls: vec![ToolCall::local(
                ToolCallId::new("call_mcp").expect("id"),
                ToolName::new("mcp_mini_browser_eval").expect("name"),
                "{}".to_owned(),
            )],
            tool_results: Vec::new(),
            provider_replay: None,
        }],
        ..ExecutionMemory::default()
    };

    let frames = plan_execution_replay(&state, &cfg, &execution);

    assert_eq!(frames.len(), 1);
    let ReplayFrame::ToolCall(call) = &frames[0] else {
        panic!("expected tool call");
    };
    assert_eq!(call.title, "browser_eval");
    let mcp = call.meta.mcp.as_ref().expect("a restored mcp identity");
    assert_eq!(mcp.server, "mini");
}
