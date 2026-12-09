//! Regression coverage for consumed guidance across interruption and restored history.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use trogonai_harness_agent::runtime_execution_memory::{
    CompactedExecutionBoundary, build_interrupted_execution_memory, parent_steering_message, steering_message,
};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::conversation_event::{
    ConversationEnvelope, append_history_turn_conversation_events, encode_conversation_frame,
};
use trogonai_harness_session::conversation_frame::CONVERSATION_SCHEMA_VERSION;
use trogonai_harness_session::conversation_replay::replay_conversation_history;
use trogonai_harness_session::{
    append_compaction_history_messages, append_history_messages, context_history_range, durable_execution_json,
    parse_durable_execution,
};
use trogonai_harness_types::chat::{Message, ToolCall, ToolStatus};
use trogonai_harness_types::execution::{ExecutionMemory, PersistedSteering, ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, ContextHistoryCut, HistoryTurn};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::{ToolCallId, ToolName};

fn id(value: &str) -> ToolCallId {
    ToolCallId::new(value).expect("call id")
}

fn call(value: &str) -> ToolCall {
    ToolCall::local(id(value), ToolName::new("read_file").expect("tool"), "{}".to_owned())
}

fn result(value: &str) -> Message {
    Message::tool_result(
        id(value),
        ToolName::new("read_file").expect("tool"),
        "done".to_owned(),
        ToolStatus::Success,
    )
}

fn step(value: &str) -> ToolExecutionStep {
    ToolExecutionStep::new(
        vec![call(value)],
        vec![
            PersistedToolResult::new(
                id(value),
                ToolName::new("read_file").expect("tool"),
                PersistedToolStatus::Success,
                "done",
            )
            .remembering(ToolResultMemory::inline(4, 4, false).stored(format!("result-{value}.txt"), "done")),
        ],
    )
}

fn restored_history(execution: ExecutionMemory) -> Vec<HistoryTurn> {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("original task"), "final answer");
    turn.execution = execution;
    vec![HistoryTurn::Assistant(Box::new(turn))]
}

fn contents(messages: &[Message]) -> Vec<&str> {
    messages.iter().filter_map(Message::content).collect()
}

#[test]
fn interrupted_turn_keeps_user_steering_after_completed_tool() {
    let messages = [
        Message::assistant(None, vec![call("completed")]),
        result("completed"),
        Message::user(steering_message("check the tests too")),
        Message::user("unmarked hint"),
        Message::assistant(Some("on it".to_owned()), vec![call("active")]),
    ];
    let memory =
        build_interrupted_execution_memory(&FixedClock::new(), &messages, Some(&id("active"))).expect("memory");
    assert_eq!(memory.tool_steps.len(), 1);
    assert_eq!(
        memory.steering.len(),
        1,
        "consumed user guidance must survive interruption"
    );
    assert_eq!(memory.steering[0].text, "check the tests too");
    assert_eq!(memory.steering[0].after_tool_steps, 1);
}

#[test]
fn interrupted_mixed_tail_retains_long_guidance_and_permission_identity() {
    let correction = "請保持測試結果完整é\n".repeat(300);
    let parent = "parent-agent feedback, not new user authority:\n\nreview the diff";
    let messages = [
        Message::user(steering_message("before tool work")),
        Message::assistant(None, vec![call("completed"), call("active")]),
        result("completed"),
        result("active"),
        Message::PermissionFeedback {
            content: "feedback for completed".to_owned(),
            tool_call_id: Some(id("completed")),
        },
        Message::user(steering_message(&correction)),
        Message::PermissionFeedback {
            content: "feedback for active".to_owned(),
            tool_call_id: Some(id("active")),
        },
        Message::user("ordinary hint"),
        Message::user(parent_steering_message("review the diff")),
        Message::PermissionFeedback {
            content: "unnamed feedback".to_owned(),
            tool_call_id: None,
        },
    ];
    let memory =
        build_interrupted_execution_memory(&FixedClock::new(), &messages, Some(&id("active"))).expect("memory");
    assert_eq!(memory.tool_steps.len(), 1);
    assert_eq!(memory.tool_steps[0].tool_calls, vec![call("completed")]);
    assert_eq!(
        memory.tool_steps[0].tool_results[0].permission_feedback,
        ["feedback for completed", "unnamed feedback"]
    );
    assert_eq!(
        memory.steering,
        vec![
            PersistedSteering::new("before tool work", 0),
            PersistedSteering::new(correction, 1),
            PersistedSteering::new(parent, 1)
        ]
    );
}

#[test]
fn interrupted_guidance_survives_when_no_tool_round_completed() {
    let messages = [
        Message::user(steering_message("before work")),
        Message::assistant(None, vec![call("active")]),
        result("active"),
        Message::user(steering_message("after cancellation")),
    ];
    let memory =
        build_interrupted_execution_memory(&FixedClock::new(), &messages, Some(&id("active"))).expect("memory");
    assert!(memory.tool_steps.is_empty());
    assert_eq!(
        memory.steering,
        vec![
            PersistedSteering::new("before work", 0),
            PersistedSteering::new("after cancellation", 0)
        ]
    );
}

#[test]
fn durable_history_replays_steering_at_the_original_tool_boundaries() {
    let correction = "保留完整指示é\n".repeat(300);
    let parent = "parent-agent feedback, not new user authority:\n\nreview the diff";
    let mut first = step("first");
    first.tool_results[0]
        .permission_feedback
        .push("permission notice".to_owned());
    let execution = ExecutionMemory {
        tool_steps: vec![first, step("second")],
        steering: vec![
            PersistedSteering::new("before tools", 0),
            PersistedSteering::new(correction.clone(), 1).interrupting("partial assistant"),
            PersistedSteering::new(parent, 1),
            PersistedSteering::new("after tools", 2),
        ],
        ..ExecutionMemory::default()
    };
    let loaded = parse_durable_execution(&durable_execution_json(&execution)).expect("durable memory");
    assert_eq!(loaded, execution);
    let mut messages = Vec::new();
    let history = restored_history(loaded);
    let mut events = Vec::new();
    append_history_turn_conversation_events(&mut events, &history[0]).expect("conversation events");
    let log: String = events
        .into_iter()
        .enumerate()
        .map(|(index, event)| {
            encode_conversation_frame(&ConversationEnvelope {
                compatibility_usage_totals: None,
                schema_version: CONVERSATION_SCHEMA_VERSION,
                seq: u64::try_from(index + 1).expect("sequence"),
                timestamp_ms: 0,
                event,
            })
            .expect("durable frame")
        })
        .collect();
    let (replayed, _, open_work) =
        replay_conversation_history(&log, u64::try_from(log.len()).expect("log length"), None).expect("durable replay");
    assert!(open_work.is_none());
    let replayed_steering = &replayed[0].execution().expect("execution").steering;
    assert_eq!(replayed_steering.len(), execution.steering.len());
    for (actual, expected) in replayed_steering.iter().zip(&execution.steering) {
        assert_eq!(actual.text, expected.text);
        assert_eq!(actual.after_tool_steps, expected.after_tool_steps);
        assert_eq!(
            actual.assistant_prefix.as_deref().unwrap_or_default(),
            expected.assistant_prefix.as_deref().unwrap_or_default()
        );
    }
    append_history_messages(&mut messages, &replayed);
    assert_eq!(
        contents(&messages),
        [
            "original task",
            "before tools",
            "done",
            "permission notice",
            "partial assistant",
            correction.as_str(),
            parent,
            "done",
            "after tools",
            "final answer"
        ]
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| matches!(m, Message::PermissionFeedback { .. }))
            .count(),
        1
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| matches!(m, Message::User { content, .. } if content == "permission notice"))
            .count(),
        0
    );
}

#[test]
fn retained_compaction_rebases_and_projects_guidance_exactly_once() {
    let execution = ExecutionMemory {
        tool_steps: vec![step("first"), step("second")],
        steering: vec![
            PersistedSteering::new("older correction", 1),
            PersistedSteering::new("retained correction", 1),
            PersistedSteering::new("after second", 2),
        ],
        ..ExecutionMemory::default()
    };
    let cut = CompactedExecutionBoundary {
        tool_steps: 1,
        steering: 1,
        external_observations: 0,
    };
    let projected = cut.project(execution.clone());
    assert_eq!(projected.steering[0].after_tool_steps, 0);
    assert_eq!(projected.steering[1].after_tool_steps, 1);
    let retained = context_history_range(
        &restored_history(execution),
        ContextHistoryCut {
            turns: 0,
            tool_steps: 1,
            steering: 1,
            external_observations: 0,
        },
        None,
    )
    .expect("retained suffix");
    assert_eq!(retained[0].execution(), Some(&projected));
    let mut messages = Vec::new();
    append_compaction_history_messages(&mut messages, &retained, 0);
    assert_eq!(
        contents(&messages),
        [
            "original task",
            "retained correction",
            "done",
            "after second",
            "final answer"
        ]
    );
}

#[test]
fn interrupted_guidance_keeps_the_assistant_prefix_without_an_orphan_tool_step() {
    let messages = [
        Message::assistant(Some("partial response".to_owned()), Vec::new()),
        Message::user(steering_message("first correction")),
        Message::assistant(Some("unrelated prefix".to_owned()), Vec::new()),
        Message::user("ordinary hint"),
        Message::user(steering_message("second correction")),
    ];
    let memory = build_interrupted_execution_memory(&FixedClock::new(), &messages, None).expect("memory");
    assert!(memory.tool_steps.is_empty());
    assert_eq!(
        memory.steering,
        vec![
            PersistedSteering::new("first correction", 0).interrupting("partial response"),
            PersistedSteering::new("second correction", 0)
        ]
    );
}

#[test]
fn interrupted_context_preserves_the_snapshot_notes_and_completed_results() {
    let snapshot = trogonai_harness_types::context_note::CapturedRuntimeContext {
        fixed: vec!["original instructions".into()],
        current: vec!["original runtime".into()],
    };
    let note = trogonai_harness_types::context_note::ContextNote {
        kind: trogonai_harness_types::context_note::ContextNoteKind::ScopedRules,
        sources: Vec::new(),
        text: "admitted rules".into(),
    };
    let messages = vec![
        Message::ContextSnapshot {
            snapshot: snapshot.clone(),
        },
        Message::assistant(None, vec![call("completed"), call("active")]),
        Message::ContextNote { note: note.clone() },
        result("completed"),
    ];
    let execution = build_interrupted_execution_memory(&FixedClock::new(), &messages, Some(&id("active"))).unwrap();
    assert_eq!(execution.initial_runtime_context, Some(snapshot));
    assert_eq!(execution.tool_steps.len(), 1);
    assert_eq!(execution.tool_steps[0].tool_calls[0].id, id("completed"));
    assert_eq!(execution.tool_steps[0].tool_results[0].call, id("completed"));
    assert_eq!(execution.context_notes.len(), 1);
    assert_eq!(execution.context_notes[0].note, note);
    assert_eq!(execution.context_notes[0].after_tool_steps, 1);
}

#[test]
fn interruption_without_a_completed_call_retains_source_free_context_at_the_original_boundary() {
    let note = trogonai_harness_types::context_note::ContextNote {
        kind: trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles,
        sources: Vec::new(),
        text: "old handles unavailable".into(),
    };
    let messages = vec![
        Message::assistant(None, vec![call("active")]),
        Message::ContextNote { note: note.clone() },
    ];
    let execution = build_interrupted_execution_memory(&FixedClock::new(), &messages, Some(&id("active"))).unwrap();
    assert!(execution.tool_steps.is_empty());
    assert_eq!(execution.context_notes.len(), 1);
    assert_eq!(execution.context_notes[0].note, note);
    assert_eq!(execution.context_notes[0].after_tool_steps, 0);
}
