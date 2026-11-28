use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[derive(Debug, Default)]
struct CountingHold {
    transfers: AtomicUsize,
}

impl SnapshotFileHold for CountingHold {
    fn transfer(&self) {
        self.transfers.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn a_compaction_has_no_user_behind_it_and_says_so() {
    let compacted: HistoryTurn = CompactedSummaryHistoryTurn::new("they refactored", 12, 1).into();

    assert!(compacted.user().is_none());
    assert!(compacted.assistant_text().is_none());
    assert!(compacted.execution().is_none());
}

#[test]
fn an_interrupted_turn_keeps_the_text_the_model_got_out_before_stopping() {
    let turn: HistoryTurn = InterruptedHistoryTurn {
        assistant: Some("starting on it".to_owned()),
        ..InterruptedHistoryTurn::cancelled(UserTurn::new("refactor this"))
    }
    .into();

    assert_eq!(turn.assistant_text(), Some("starting on it"));
    assert_eq!(turn.user().map(|user| user.text.as_str()), Some("refactor this"));
}

#[test]
fn legacy_compacted_context_defaults_to_complete_so_an_old_file_is_not_read_as_truncated() {
    let legacy = LegacyCompactedContext::default();

    assert!(legacy.root_user_messages_complete);
    assert!(legacy.permission_feedback_complete);
    assert!(legacy.permission_feedback.is_empty());
}

#[test]
fn interrupted_chat_projection_defaults_to_closed() {
    assert_eq!(InterruptedChatProjection::default(), InterruptedChatProjection::Closed);
}

#[test]
fn retained_history_tail_starts_empty() {
    assert_eq!(RetainedHistoryTail::default().turn_count, 0);
    assert_eq!(RetainedHistoryTail::default().message_count, 0);
}

#[test]
fn history_taking_a_turn_hands_over_the_snapshot_files_it_was_holding() {
    let hold = Arc::new(CountingHold::default());
    let finished = FinishedPrompt::new(AssistantHistoryTurn::new(UserTurn::new("check the build"), "it builds").into())
        .holding(hold.clone());

    finished.accept_snapshot_files();
    assert_eq!(hold.transfers.load(Ordering::Relaxed), 1);

    FinishedPrompt::new(CompactedSummaryHistoryTurn::new("summary", 1, 1).into()).accept_snapshot_files();
    assert_eq!(
        hold.transfers.load(Ordering::Relaxed),
        1,
        "a turn holding nothing hands nothing over"
    );
}

#[test]
fn latest_compaction_count_reads_the_highest_summary_marker() {
    let history: Vec<HistoryTurn> = vec![
        CompactedSummaryHistoryTurn::new("first", 3, 1).into(),
        CompactedSummaryHistoryTurn::new("second", 2, 4).into(),
    ];
    assert_eq!(latest_compaction_count(&history), 4);
    assert_eq!(latest_compaction_count(&[]), 0);
}
