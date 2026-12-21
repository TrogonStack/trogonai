//! Guidance remains part of the history budget after durable recovery.
#![allow(clippy::expect_used)]

use trogonai_harness_session::compaction::estimate_history_turn_tokens;
use trogonai_harness_session::{
    HistoryBudget, append_history_messages_budgeted, durable_execution_json, parse_durable_execution,
};
use trogonai_harness_types::execution::{PersistedSteering, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};

#[test]
fn restored_guidance_and_interrupted_assistant_prefix_consume_history_budget() {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("task"), "done");
    let base = estimate_history_turn_tokens(&HistoryTurn::Assistant(Box::new(turn.clone())));
    turn.execution
        .steering
        .push(PersistedSteering::new("abcd".repeat(800), 0).interrupting("efgh".repeat(100)));
    turn.execution = parse_durable_execution(&durable_execution_json(&turn.execution)).expect("durable recovery");
    assert_eq!(
        estimate_history_turn_tokens(&HistoryTurn::Assistant(Box::new(turn))),
        base + 900
    );
}

#[test]
fn budgeted_provider_history_keeps_latest_guidance_without_admitting_older_turns_as_free() {
    let old = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("old prompt"),
        "old answer",
    )));
    let mut latest = AssistantHistoryTurn::new(UserTurn::new("latest prompt"), "latest answer");
    let correction = "保留完整指示é".repeat(300);
    latest
        .execution
        .steering
        .push(PersistedSteering::new(correction.clone(), 0));
    latest.execution = parse_durable_execution(&durable_execution_json(&latest.execution)).expect("durable recovery");
    let mut messages = Vec::new();
    append_history_messages_budgeted(
        &mut messages,
        &[old, HistoryTurn::Assistant(Box::new(latest))],
        HistoryBudget::of_tokens(20),
    );
    assert!(
        messages
            .iter()
            .any(|message| message.content() == Some(correction.as_str()))
    );
    assert!(!messages.iter().any(|message| message.content() == Some("old prompt")));
}
