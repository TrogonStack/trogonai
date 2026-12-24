//! External data follows its causal execution boundary across replay and compaction.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use trogonai_harness_session::conversation_event::{
    ConversationEnvelope, append_history_turn_conversation_events, conversation_event_schema, encode_conversation_frame,
};
use trogonai_harness_session::conversation_history::ConversationHistoryReader;
use trogonai_harness_session::durable_turn::{durable_turn_json, parse_durable_turn};
use trogonai_harness_session::history_messages::append_history_messages;
use trogonai_harness_session::{durable_execution_json, parse_durable_execution};
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::external_observation::{ExternalObservation, PersistedExternalObservation};
use trogonai_harness_types::history::CompactedSummaryHistoryTurn;
use trogonai_harness_types::{AssistantHistoryTurn, ExecutionMemory, HistoryTurn, Message, UserTurn};
use trogonai_harness_types::{PersistedToolResult, PersistedToolStatus, ToolCall, ToolCallId, ToolName};

fn execution() -> ExecutionMemory {
    ExecutionMemory {
        external_observations: vec![PersistedExternalObservation {
            observation: ExternalObservation {
                producer: "admitted-producer".into(),
                subscription: "watch".into(),
                generation: 1,
                delivery: "delivery-one".into(),
                position: 1,
                text: "external-causal-observation".into(),
            },
            after_tool_steps: 0,
        }],
        ..ExecutionMemory::default()
    }
}

fn turn() -> HistoryTurn {
    let mut first = AssistantHistoryTurn::new(UserTurn::new("first-user-prompt"), "first-answer");
    first.execution = execution();
    HistoryTurn::Assistant(Box::new(first))
}

#[test]
fn external_data_requires_an_extended_execution_format_and_cannot_be_silently_dropped_by_old_readers() {
    let memory = execution();
    let mut wire = durable_execution_json(&memory);
    assert!(wire["schema_version"].as_u64().unwrap() > 14);
    assert_eq!(parse_durable_execution(&wire).unwrap(), memory);
    wire["schema_version"] = 14.into();
    assert!(parse_durable_execution(&wire).is_err());
}

#[test]
fn fresh_history_projection_keeps_the_observation_before_the_answer_and_later_turns() {
    let reopened = parse_durable_turn(&durable_turn_json(&turn())).unwrap();
    let later = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("later-user-prompt"),
        "later-answer",
    )));
    for _ in 0..2 {
        let mut messages = Vec::new();
        append_history_messages(&mut messages, &[reopened.clone(), later.clone()]);
        let wire = serde_json::to_string(&messages).unwrap();
        assert_eq!(wire.matches("external-causal-observation").count(), 1);
        assert!(wire.find("first-user-prompt").unwrap() < wire.find("external-causal-observation").unwrap());
        assert!(wire.find("external-causal-observation").unwrap() < wire.find("first-answer").unwrap());
        assert!(wire.find("external-causal-observation").unwrap() < wire.find("later-user-prompt").unwrap());
        for message in messages {
            match message {
                Message::User { content, .. } | Message::System { content } => {
                    assert!(!content.contains("external-causal-observation"))
                }
                Message::ContextNote { note } => {
                    assert!(!note.text.contains("external-causal-observation"))
                }
                _ => {}
            }
        }
    }
}

#[test]
fn replacing_the_originating_turn_with_compaction_does_not_resurrect_its_observation() {
    let mut before = Vec::new();
    append_history_messages(&mut before, &[turn()]);
    assert!(
        serde_json::to_string(&before)
            .unwrap()
            .contains("external-causal-observation")
    );
    let compacted = HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("compacted-context", 1, 1));
    let mut after = Vec::new();
    append_history_messages(&mut after, &[compacted]);
    assert!(
        !serde_json::to_string(&after)
            .unwrap()
            .contains("external-causal-observation")
    );
}

#[test]
fn provenance_identity_nonzero_positions_and_payload_bounds_are_validated_by_the_public_codec() {
    let valid = durable_execution_json(&execution());
    for (field, value) in [
        ("producer", serde_json::json!("")),
        ("subscription", serde_json::json!("\ninvalid")),
        ("delivery", serde_json::json!("x".repeat(257))),
        ("generation", serde_json::json!(0)),
        ("position", serde_json::json!(0)),
        ("text", serde_json::json!("x".repeat(16 * 1024 + 1))),
    ] {
        let mut invalid = valid.clone();
        invalid["external_observations"] = serde_json::to_value(&execution().external_observations).unwrap();
        invalid["external_observations"][0]["observation"][field] = value;
        assert!(parse_durable_execution(&invalid).is_err(), "invalid {field}");
    }
}

#[test]
fn duplicate_identity_and_noncausal_boundaries_are_refused_instead_of_projected_twice() {
    let mut memory = execution();
    memory
        .external_observations
        .push(memory.external_observations[0].clone());
    assert!(parse_durable_execution(&durable_execution_json(&memory)).is_err());
    let mut memory = execution();
    memory.external_observations[0].after_tool_steps = 1;
    assert!(parse_durable_execution(&durable_execution_json(&memory)).is_err());
    let mut memory = tool_execution();
    let mut earlier = memory.external_observations[0].clone();
    earlier.observation.delivery = "another-delivery".into();
    earlier.observation.position = 2;
    earlier.after_tool_steps = 0;
    memory.external_observations.push(earlier);
    assert!(parse_durable_execution(&durable_execution_json(&memory)).is_err());
}

fn tool_execution() -> ExecutionMemory {
    let mut memory = execution();
    let call = ToolCall::local(
        ToolCallId::new("causal-call").unwrap(),
        ToolName::new("read_status").unwrap(),
        "{}".into(),
    );
    let result = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Success,
        "causal-tool-result",
    );
    memory.tool_steps.push(ToolExecutionStep::new(vec![call], vec![result]));
    memory.external_observations[0].after_tool_steps = 1;
    memory
}

#[test]
fn an_observation_follows_its_actual_tool_result_before_the_answer_after_restart() {
    let mut first = AssistantHistoryTurn::new(UserTurn::new("inspect"), "causal-answer");
    first.execution = tool_execution();
    let original = HistoryTurn::Assistant(Box::new(first));
    let reopened = parse_durable_turn(&durable_turn_json(&original)).unwrap();
    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[reopened]);
    let wire = serde_json::to_string(&messages).unwrap();
    let observation = wire
        .find("external-causal-observation")
        .expect("typed external observation");
    assert!(wire.find("causal-tool-result").unwrap() < observation);
    assert!(observation < wire.find("causal-answer").unwrap());
}

#[test]
fn native_conversation_frames_retain_external_data_for_a_fresh_history_reader() {
    let original = turn();
    let mut events = Vec::new();
    append_history_turn_conversation_events(&mut events, &original).unwrap();
    let mut wire = String::new();
    for (index, event) in events.into_iter().enumerate() {
        wire.push_str(
            &encode_conversation_frame(&ConversationEnvelope {
                schema_version: conversation_event_schema(&event),
                seq: index as u64 + 1,
                timestamp_ms: 1,
                event,
                compatibility_usage_totals: None,
            })
            .expect("versioned frame supports external producer data"),
        );
    }
    let reopened = ConversationHistoryReader::over(wire).next().unwrap().unwrap();
    assert_eq!(reopened, original);
    let mut projected = Vec::new();
    append_history_messages(&mut projected, &[reopened]);
    assert_eq!(
        serde_json::to_string(&projected)
            .unwrap()
            .matches("external-causal-observation")
            .count(),
        1
    );
}
