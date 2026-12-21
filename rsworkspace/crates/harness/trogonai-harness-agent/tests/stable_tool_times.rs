//! A result's birth time survives reconstruction and history replay.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use trogonai_harness_agent::execution_memory::build_execution_memory;
use trogonai_harness_agent::tool_batch::{StepBatch, ToolResultAccounting, TurnSuffix};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::history_messages::append_execution_memory_messages;
use trogonai_harness_types::{Message, ToolCall, ToolCallId, ToolName, UnixMillis};

fn messages(stamp: Option<i64>) -> Vec<Message> {
    let call = ToolCall::local(
        ToolCallId::new("read").unwrap(),
        ToolName::new("read_file").unwrap(),
        r#"{"path":"note.txt"}"#.into(),
    );
    let mut result = serde_json::json!({
        "role": "tool_result", "tool_call_id": "read", "tool_name": "read_file",
        "content": "evidence", "status": "success", "memory": null
    });
    if let Some(stamp) = stamp {
        result["created_at"] = stamp.into();
    }
    vec![
        Message::assistant(None, vec![call]),
        serde_json::from_value(result).unwrap(),
    ]
}

#[test]
fn stamped_results_keep_their_birth_time_when_the_rebuild_clock_advances() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(1000));
    let messages = messages(Some(123));
    let first = build_execution_memory(&clock, &messages).unwrap();
    assert_eq!(
        first.tool_steps[0].tool_results[0].created_at,
        Some(UnixMillis::new(123))
    );
    clock.advance(Duration::from_millis(1000));
    let second = build_execution_memory(&clock, &messages).unwrap();
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&second).unwrap()
    );
    let durable = trogonai_harness_session::durable_execution_json(&first);
    let checkpoint = trogonai_harness_session::parse_durable_execution(&durable).unwrap();
    let mut restored = Vec::new();
    append_execution_memory_messages(&mut restored, &checkpoint);
    let rebuilt = build_execution_memory(&clock, &restored).unwrap();
    assert_eq!(
        serde_json::to_vec(&first).unwrap(),
        serde_json::to_vec(&rebuilt).unwrap()
    );
}

#[test]
fn absent_and_nonpositive_legacy_stamps_use_the_injected_rebuild_clock() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(1000));
    for stamp in [None, Some(0), Some(-1)] {
        let execution = build_execution_memory(&clock, &messages(stamp)).unwrap();
        assert_eq!(
            execution.tool_steps[0].tool_results[0].created_at,
            Some(UnixMillis::new(1000))
        );
    }
}

#[test]
fn an_unstamped_legacy_message_keeps_its_exact_wire_bytes() {
    let wire = r#"{"role":"tool_result","tool_call_id":"read","tool_name":"read_file","content":"evidence","status":"success","memory":null}"#;
    let message: Message = serde_json::from_str(wire).unwrap();
    assert_eq!(serde_json::to_string(&message).unwrap(), wire);
}

#[test]
fn a_manually_created_legacy_suffix_defers_its_stamp_to_the_rebuild_clock() {
    let clock = FixedClock::new();
    let call = messages(None)[0].tool_calls()[0].clone();
    let mut suffix = TurnSuffix::new();
    suffix.append_assistant_step(None, vec![call.clone()]);
    suffix.append_tool_result(
        &mut StepBatch::new(),
        &call,
        "evidence",
        None,
        ToolResultAccounting::default(),
        None,
    );
    let encoded = serde_json::to_value(&suffix.messages()[1]).unwrap();
    assert!(encoded.get("created_at").is_none());
    clock.advance(Duration::from_millis(1000));
    let first = build_execution_memory(&clock, suffix.messages()).unwrap();
    clock.advance(Duration::from_millis(1000));
    let second = build_execution_memory(&clock, suffix.messages()).unwrap();
    assert_eq!(
        first.tool_steps[0].tool_results[0].created_at,
        Some(UnixMillis::new(1000))
    );
    assert_eq!(
        second.tool_steps[0].tool_results[0].created_at,
        Some(UnixMillis::new(2000))
    );
}
