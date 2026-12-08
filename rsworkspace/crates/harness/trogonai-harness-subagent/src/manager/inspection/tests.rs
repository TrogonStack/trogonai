use trogonai_harness_types::ExecutionMemory;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, LegacyCompactedContext};

use super::*;

fn work_transition(sequence: u64, work_item_id: &str, current: QueueStatus, reason: Option<&str>) -> Event {
    Event {
        sequence,
        revision: sequence,
        id: OperationId::new(format!("e{sequence}")).expect("an id is text"),
        timestamp_ms: UnixMillis::new(sequence.try_into().expect("a small count")),
        kind: EventKind::WorkTransition {
            work_item_id: OperationId::new(work_item_id).expect("an id is text"),
            previous: Some(QueueStatus::Running),
            current,
            reason: reason.map(|text| CancellationReason::new(text).expect("a reason is text")),
        },
    }
}

#[test]
fn a_failure_stops_counting_once_something_later_succeeded() {
    let events = [
        work_transition(1, "r-work", QueueStatus::Failed, Some("read failed")),
        work_transition(2, "s-work", QueueStatus::Completed, None),
    ];
    assert_eq!(latest_work_failure(&events), None);
    assert_eq!(
        latest_work_failure(&events[..1])
            .expect("the first event failed")
            .reason
            .as_str(),
        "read failed"
    );
}

#[test]
fn work_still_in_flight_does_not_hide_the_failure_behind_it() {
    let events = [
        work_transition(1, "r-work", QueueStatus::Failed, Some("read failed")),
        work_transition(2, "s-work", QueueStatus::Running, None),
        work_transition(3, "t-work", QueueStatus::AwaitingApproval, None),
    ];
    assert_eq!(
        latest_work_failure(&events).expect("the failure still stands"),
        WorkFailure {
            work_item_id: OperationId::new("r-work").expect("an id is text"),
            reason: CancellationReason::new("read failed").expect("a reason is text"),
        }
    );
}

#[test]
fn a_failure_with_nothing_to_say_is_not_reported_as_one() {
    let events = [work_transition(1, "r-work", QueueStatus::Failed, None)];
    assert_eq!(latest_work_failure(&events), None);
}

#[test]
fn events_that_are_not_work_transitions_settle_nothing() {
    let created = Event {
        sequence: 2,
        revision: 2,
        id: OperationId::new("e2").expect("an id is text"),
        timestamp_ms: UnixMillis::new(2),
        kind: EventKind::Created,
    };
    let events = [
        work_transition(1, "r-work", QueueStatus::Failed, Some("read failed")),
        created,
    ];
    assert!(latest_work_failure(&events).is_some());
}

#[test]
fn text_longer_than_its_budget_says_that_it_was_cut() {
    let taken = InspectedText::of("abcdef", 3);
    assert_eq!(taken.text, "abc");
    assert!(taken.truncated);
}

#[test]
fn text_that_fits_its_budget_is_not_reported_as_cut() {
    let taken = InspectedText::of("abc", 3);
    assert_eq!(taken.text, "abc");
    assert!(!taken.truncated);
}

#[test]
fn a_budget_is_never_met_by_splitting_a_character() {
    let taken = InspectedText::of("héllo", 2);
    assert_eq!(taken.text, "h");
    assert!(taken.truncated);
}

#[test]
fn a_summary_turn_stands_in_for_turns_nobody_asked() {
    let turn = HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn {
        summary: "what came before".to_owned(),
        removed_turn_count: 3,
        compaction_count: 1,
        legacy: LegacyCompactedContext::default(),
    });
    let view = history_turn_view(&turn);
    assert_eq!(view.kind, InspectedHistoryKind::CompactedSummary);
    assert_eq!(view.user, None);
    assert_eq!(view.assistant, Some("what came before"));
    assert!(view.work_id.is_none());
}

#[test]
fn a_conversation_turn_carries_both_sides_and_its_work() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn {
            text: "ask".to_owned(),
            images: Vec::new(),
            work_id: Some(WorkId::new("w1").expect("an id is text")),
            message_id: None,
            operations: Vec::new(),
        },
        assistant: "answer".to_owned(),
        execution: ExecutionMemory::default(),
        provider_replay: None,
    }));
    let view = history_turn_view(&turn);
    assert_eq!(view.kind, InspectedHistoryKind::Conversation);
    assert_eq!(view.user, Some("ask"));
    assert_eq!(view.assistant, Some("answer"));
    assert_eq!(view.work_id.map(WorkId::as_str), Some("w1"));
}

#[test]
fn a_transcript_that_is_simply_absent_is_not_a_corrupt_one() {
    assert_eq!(
        inspected_history_source_error(&LoadHistoryPageError::SessionNotFound),
        InspectionSourceError::NotFound
    );
    assert_eq!(
        inspected_history_source_error(&LoadHistoryPageError::CorruptSession),
        InspectionSourceError::Invalid
    );
    assert_eq!(
        inspected_history_source_error(&LoadHistoryPageError::SessionStoreUnavailable),
        InspectionSourceError::Unavailable
    );
}
