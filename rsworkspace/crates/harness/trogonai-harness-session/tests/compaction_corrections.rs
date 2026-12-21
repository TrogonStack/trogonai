//! Native session compaction keeps recent corrections available to the next turn.
#![allow(clippy::expect_used, clippy::panic)]

use trogonai_harness_session::history_messages::append_history_messages;
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_types::execution::{ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, HistoryTurn};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

fn summary(context: &[HistoryTurn]) -> &str {
    let HistoryTurn::CompactedSummary(summary) = &context[0] else {
        panic!("compacted context must start with a summary");
    };
    assert!(summary.summary.len() <= 1_200);
    assert!(summary.summary.lines().count() <= 24);
    assert!(summary.legacy.root_user_messages.is_empty());
    assert!(!summary.legacy.root_user_messages_complete);
    &summary.summary
}

fn tool_turn() -> HistoryTurn {
    let call = ToolCall::local(
        ToolCallId::new("current-read").expect("call"),
        ToolName::new("read_file").expect("tool"),
        r#"{"path":"report.md"}"#.to_owned(),
    );
    let result = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Success,
        "verified current report",
    );
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("continue the report"), "checked");
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    HistoryTurn::Assistant(Box::new(turn))
}

fn append_earlier_work(session: &mut SessionRuntime) {
    session.append_assistant_history_turn("Write the report using approved sources.", "started");
    for index in 0..7 {
        session.append_assistant_history_turn(
            &format!("Inspect earlier source {index}."),
            &format!("earlier source {index} inspected"),
        );
    }
}

#[test]
fn native_compaction_retains_the_original_goal_and_a_recent_correction() {
    let mut session = SessionRuntime::new(16);
    append_earlier_work(&mut session);
    let correction = "Correction: exclude draft records from the report.";
    session.append_assistant_history_turn(correction, "draft records excluded");
    let latest = tool_turn();
    session.append_history_entry(latest.clone());
    let canonical = session.snapshot_history();

    session.force_compaction();
    let context = session.snapshot_context_history();

    let summary = summary(&context);
    assert!(summary.contains("Write the report using approved sources."));
    assert!(
        summary.contains(correction),
        "the correction from the compacted prefix must reach the next model call: {summary}"
    );
    assert_eq!(session.snapshot_history(), canonical);
    assert_eq!(&context[1..], &[latest]);
    let mut messages = Vec::new();
    append_history_messages(&mut messages, &context);
    let calls = messages
        .iter()
        .flat_map(|message| match message {
            trogonai_harness_types::Message::Assistant { tool_calls, .. } => tool_calls.as_slice(),
            _ => &[],
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 1);
    assert!(messages.iter().any(|message| matches!(
        message,
        trogonai_harness_types::Message::ToolResult { tool_call_id, content, .. }
            if *tool_call_id == calls[0].id && content == "verified current report"
    )));
}

#[test]
fn repeated_native_compaction_carries_the_newer_correction_without_mutating_old_snapshots() {
    let mut session = SessionRuntime::new(16);
    append_earlier_work(&mut session);
    session.append_assistant_history_turn("Correction: use a weekly reporting period.", "accepted");
    session.append_assistant_history_turn("continue", "working");
    session.force_compaction();
    let earlier = session.snapshot_context_history();
    let earlier_copy = earlier.clone();

    let correction = "Correction: use a monthly reporting period instead.";
    session.append_assistant_history_turn(correction, "monthly period accepted");
    session.append_history_entry(tool_turn());
    let canonical = session.snapshot_history();
    session.force_compaction();
    let context = session.snapshot_context_history();

    assert!(
        summary(&context).contains(correction),
        "repeated compaction must carry the latest correction: {}",
        summary(&context)
    );
    assert_eq!(session.snapshot_history(), canonical);
    assert_eq!(earlier, earlier_copy);
}

#[test]
fn a_full_previous_summary_cannot_displace_newly_compacted_corrections() {
    let mut session = SessionRuntime::new(16);
    let old_summary = (0..9)
        .map(|index| format!("Earlier source {index}: {}", "established earlier fact ".repeat(4)))
        .collect::<Vec<_>>()
        .join("\n");
    session.append_history_entry(HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(
        old_summary,
        20,
        1,
    )));
    let correction = "Correction: retain only the published records.";
    session.append_assistant_history_turn(correction, "published records retained");
    session.append_history_entry(tool_turn());
    let canonical = session.snapshot_history();

    session.force_compaction();
    let context = session.snapshot_context_history();

    assert!(
        summary(&context).contains(correction),
        "old derived memory must leave room for the current correction: {}",
        summary(&context)
    );
    assert!(summary(&context).contains("Earlier source 0:"));
    assert_eq!(session.snapshot_history(), canonical);
}
