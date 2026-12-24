//! Provider-owned response state must remain bound to its persisted assistant unit.
#![allow(clippy::unwrap_used)]

use trogonai_harness_session::history_messages::append_execution_memory_messages;
use trogonai_harness_session::{
    append_history_messages, durable_execution_json, durable_turn_json, parse_durable_execution, parse_durable_turn,
};
use trogonai_harness_types::{
    AssistantHistoryTurn, ExecutionMemory, HistoryTurn, Message, ModelId, PersistedToolResult, PersistedToolStatus,
    ProviderId, ProviderReplay, ProviderSelection, ToolCall, ToolCallId, ToolExecutionStep, ToolName, UserTurn,
};

fn replay() -> ProviderReplay {
    ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Codex,
            model: ModelId::new("rust-fixture-model").unwrap(),
        },
        parts_json: r#"[{"type":"reasoning","encrypted_content":"retained-state"}]"#.into(),
    }
}

#[test]
fn a_durable_final_answer_retains_its_provider_state_in_the_next_prompt() {
    let turn = HistoryTurn::Assistant(Box::new(
        AssistantHistoryTurn::new(UserTurn::new("question"), "answer").replaying(replay()),
    ));
    let restored = parse_durable_turn(&durable_turn_json(&turn)).unwrap();
    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[restored]);
    assert_eq!(messages[1].content(), Some("answer"));
    assert_eq!(messages[1].provider_replay(), Some(&replay()));
}

#[test]
fn a_durable_tool_round_retains_its_provider_state_and_result_identity() {
    let call = ToolCall::local(
        ToolCallId::new("read").unwrap(),
        ToolName::new("read_file").unwrap(),
        "{}".into(),
    );
    let mut step = ToolExecutionStep::new(
        vec![call.clone()],
        vec![PersistedToolResult::new(
            call.id.clone(),
            call.name.clone(),
            PersistedToolStatus::Success,
            "read result",
        )],
    );
    step.provider_replay = Some(replay());
    let execution = ExecutionMemory {
        tool_steps: vec![step],
        ..ExecutionMemory::default()
    };
    let restored = parse_durable_execution(&durable_execution_json(&execution)).unwrap();
    let mut messages = Vec::new();
    append_execution_memory_messages(&mut messages, &restored);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].tool_calls(), [call]);
    assert_eq!(messages[0].provider_replay(), Some(&replay()));
    assert!(matches!(&messages[1], Message::ToolResult { tool_call_id, content, .. }
        if tool_call_id.as_str() == "read" && content == "read result"));
}

#[test]
fn a_durable_reasoning_only_round_is_not_erased_when_rebuilding_the_prompt() {
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: None,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            provider_replay: Some(replay()),
        }],
        ..ExecutionMemory::default()
    };
    let restored = parse_durable_execution(&durable_execution_json(&execution)).unwrap();
    let mut messages = Vec::new();
    append_execution_memory_messages(&mut messages, &restored);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].provider_replay(), Some(&replay()));
    assert!(messages[0].tool_calls().is_empty());
}
