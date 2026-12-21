use super::*;
use crate::configuration::Configuration;
use crate::name::SubagentName;
use crate::notification::{NotificationPolicy, NotificationPolicyInput};
use trogonai_harness_types::SessionId;

fn message(status: QueueStatus) -> QueuedMessage {
    let mut message = QueuedMessage::new(
        OperationId::new("m1").expect("an id is text"),
        SessionId::new("child-1").expect("an id is a name"),
        "do it",
        UnixMillis::new(1),
    );
    message.status = status;
    message
}

fn test_record(mode: Mode, ids: &[&str]) -> Record {
    let queue = ids
        .iter()
        .map(|id| {
            QueuedMessage::new(
                OperationId::new(*id).expect("an id is text"),
                SessionId::new("parent").expect("a session id"),
                "do it",
                UnixMillis::new(1),
            )
        })
        .collect();
    Record {
        child_id: SessionId::new("child").expect("a session id"),
        generation: 0,
        parent_id: Some(SessionId::new("parent").expect("a session id")),
        mode,
        configuration: Configuration {
            name: SubagentName::new("child").expect("a subagent name"),
            model: None,
            effort: None,
            permission_mode: trogonai_harness_contracts::permission::PermissionMode::Yolo,
            notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
                .expect("a notification policy"),
            access: crate::configuration::ChildAccess::Full,
            isolation: crate::configuration::ChildIsolation::Shared,
        },
        state: State::Idle,
        archived_from: None,
        queue,
        events: Vec::new(),
        operations: Vec::new(),
        next_event_sequence: 1,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(1),
        worktree: None,
    }
}

fn work(raw: &str) -> OperationId {
    OperationId::new(raw).expect("an operation id")
}

#[test]
fn a_pending_item_runs_before_anything_after_it() {
    let queue = [message(QueueStatus::Completed), message(QueueStatus::Pending)];
    assert_eq!(next_runnable_index(&queue, false), Some(1));
}

#[test]
fn a_running_item_blocks_everything_queued_behind_it() {
    let queue = [message(QueueStatus::Running), message(QueueStatus::Pending)];
    assert_eq!(next_runnable_index(&queue, false), None);
}

#[test]
fn interrupted_and_awaiting_approval_are_skipped_without_an_explicit_retry() {
    let queue = [message(QueueStatus::Interrupted)];
    assert_eq!(next_runnable_index(&queue, false), None);
    assert_eq!(next_runnable_index(&queue, true), Some(0));

    let queue = [message(QueueStatus::AwaitingApproval)];
    assert_eq!(next_runnable_index(&queue, false), None);
    assert_eq!(next_runnable_index(&queue, true), Some(0));
}

#[test]
fn terminal_statuses_are_never_runnable() {
    let queue = [
        message(QueueStatus::Completed),
        message(QueueStatus::Failed),
        message(QueueStatus::Cancelled),
    ];
    assert_eq!(next_runnable_index(&queue, true), None);
}

#[test]
fn an_empty_queue_has_nothing_runnable() {
    let queue: [QueuedMessage; 0] = [];
    assert_eq!(next_runnable_index(&queue, true), None);
}

#[test]
fn fifo_admission_and_completion_cycle_through_the_queue() {
    let mut record = test_record(Mode::Persistent, &["a", "b"]);
    let index = next_runnable_index(&record.queue, false).expect("a is runnable");
    admit_work(&mut record, index, UnixMillis::new(2)).expect("a admits");
    assert_eq!(record.state, State::Running);
    assert_eq!(record.queue[0].status, QueueStatus::Running);

    assert_eq!(
        finish_work(&mut record, &work("a"), WorkOutcome::Completed, UnixMillis::new(3)),
        Ok(CompletionDecision::Committed)
    );
    assert_eq!(record.queue[0].status, QueueStatus::Completed);
    assert_eq!(record.state, State::Queued);

    let index = next_runnable_index(&record.queue, false).expect("b is runnable");
    admit_work(&mut record, index, UnixMillis::new(4)).expect("b admits");
    assert_eq!(
        finish_work(&mut record, &work("b"), WorkOutcome::Completed, UnixMillis::new(5)),
        Ok(CompletionDecision::Committed)
    );
    assert_eq!(record.state, State::Idle);
}

#[test]
fn a_cancellation_beats_a_late_completion_for_the_same_turn() {
    let mut record = test_record(Mode::Persistent, &["a"]);
    admit_work(&mut record, 0, UnixMillis::new(2)).expect("a admits");
    assert_eq!(cancel_work(&mut record, "stop", UnixMillis::new(3)), Ok(1));
    assert_eq!(
        finish_work(&mut record, &work("a"), WorkOutcome::Completed, UnixMillis::new(4)),
        Ok(CompletionDecision::CancellationWon)
    );
    let last_event = record.events.last().expect("a cancellation event landed");
    match &last_event.kind {
        crate::event::EventKind::WorkTransition { reason, .. } => {
            assert_eq!(reason.as_ref().map(CancellationReason::as_str), Some("stop"));
        }
        other => panic!("expected a work transition event, got {other:?}"),
    }
}

#[test]
fn an_awaiting_approval_outcome_holds_the_queue_open() {
    let mut record = test_record(Mode::Persistent, &["a"]);
    admit_work(&mut record, 0, UnixMillis::new(2)).expect("a admits");
    assert_eq!(
        finish_work(
            &mut record,
            &work("a"),
            WorkOutcome::AwaitingApproval,
            UnixMillis::new(3)
        ),
        Ok(CompletionDecision::Committed)
    );
    assert_eq!(record.queue[0].status, QueueStatus::AwaitingApproval);
    assert_eq!(record.state, State::AwaitingApproval);
}

#[test]
fn a_paused_outcome_records_the_recovery_reason_on_a_one_off_child() {
    let mut record = test_record(Mode::OneOff, &["a"]);
    admit_work(&mut record, 0, UnixMillis::new(2)).expect("a admits");
    assert_eq!(
        finish_work(&mut record, &work("a"), WorkOutcome::Paused, UnixMillis::new(3)),
        Ok(CompletionDecision::Committed)
    );
    assert_eq!(record.queue[0].status, QueueStatus::Interrupted);
    assert_eq!(
        record.queue[0]
            .cancellation_reason
            .as_ref()
            .map(CancellationReason::as_str),
        Some(RECOVERY_PAUSED_REASON)
    );
    assert_eq!(record.state, State::Interrupted);
    let last_event = record.events.last().expect("a pause event landed");
    match &last_event.kind {
        crate::event::EventKind::WorkTransition { reason, .. } => {
            assert_eq!(
                reason.as_ref().map(CancellationReason::as_str),
                Some(RECOVERY_PAUSED_REASON)
            );
        }
        other => panic!("expected a work transition event, got {other:?}"),
    }
}

#[test]
fn restart_recovery_interrupts_queued_and_running_work() {
    let mut record = test_record(Mode::Persistent, &["a", "b"]);
    admit_work(&mut record, 0, UnixMillis::new(2)).expect("a admits");
    let recovery = recover_after_restart(&mut record, None, UnixMillis::new(3)).expect("recovers");
    assert_eq!(
        recovery,
        RestartRecovery {
            interrupted: 2,
            completed: 0
        }
    );
    assert!(
        record
            .queue
            .iter()
            .all(|message| message.status == QueueStatus::Interrupted)
    );
    assert_eq!(record.state, State::Interrupted);
    assert!(record.events.iter().all(|event| match &event.kind {
        crate::event::EventKind::WorkTransition { current, reason, .. } if *current == QueueStatus::Interrupted =>
            reason.as_ref().map(CancellationReason::as_str) == Some(RESTART_INTERRUPTED_REASON),
        _ => true,
    }));
}

#[test]
fn restart_recovery_promotes_the_committed_turn_to_completed() {
    let mut record = test_record(Mode::Persistent, &["a", "b"]);
    admit_work(&mut record, 0, UnixMillis::new(2)).expect("a admits");
    let recovery = recover_after_restart(&mut record, Some(&work("a")), UnixMillis::new(3)).expect("recovers");
    assert_eq!(
        recovery,
        RestartRecovery {
            interrupted: 1,
            completed: 1
        }
    );
    assert_eq!(record.queue[0].status, QueueStatus::Completed);
    assert_eq!(record.queue[1].status, QueueStatus::Interrupted);
}

#[test]
fn restart_then_admit_then_cancel_settle_the_record_state_correctly() {
    // Cancellation never touches interrupted work (only pending, running or
    // awaiting-approval items are cancellable), so a single-item queue is
    // what exercises the full restart, retry-admit, cancel, idle cycle.
    let mut record = test_record(Mode::Persistent, &["a"]);
    admit_work(&mut record, 0, UnixMillis::new(2)).expect("a admits");
    recover_after_restart(&mut record, None, UnixMillis::new(3)).expect("recovers");
    assert_eq!(record.state, State::Interrupted);

    let index = next_runnable_index(&record.queue, true).expect("interrupted work is retryable");
    admit_work(&mut record, index, UnixMillis::new(4)).expect("re-admits");
    assert_eq!(record.state, State::Running);

    let count = cancel_work(&mut record, "cleanup", UnixMillis::new(5)).expect("cancels");
    assert_eq!(count, 1);
    assert_eq!(record.state, State::Idle);
}

#[test]
fn a_one_off_child_whose_turn_is_refused_ends_failed() {
    let mut record = test_record(Mode::OneOff, &["a"]);
    fail_admission(&mut record, 0, UnixMillis::new(2)).expect("the turn is refused");
    assert_eq!(record.queue[0].status, QueueStatus::Failed);
    assert_eq!(record.state, State::Failed);
}

#[test]
fn a_persistent_child_refused_one_turn_still_holds_the_next() {
    let mut record = test_record(Mode::Persistent, &["a", "b"]);
    fail_admission(&mut record, 0, UnixMillis::new(2)).expect("the turn is refused");
    assert_eq!(record.queue[0].status, QueueStatus::Failed);
    assert_eq!(record.queue[1].status, QueueStatus::Pending);
    assert_eq!(record.state, State::Queued);

    fail_admission(&mut record, 1, UnixMillis::new(3)).expect("the next is refused too");
    assert_eq!(record.state, State::Idle);
}

#[test]
fn a_refused_turn_is_never_offered_for_running_again() {
    let mut record = test_record(Mode::Persistent, &["a", "b"]);
    fail_admission(&mut record, 0, UnixMillis::new(2)).expect("the turn is refused");
    assert_eq!(next_runnable_index(&record.queue, false), Some(1));
    assert_eq!(next_runnable_index(&record.queue, true), Some(1));
}

#[test]
fn a_refused_turn_records_what_it_was_and_why_it_stopped() {
    let mut record = test_record(Mode::Persistent, &["a"]);
    fail_admission(&mut record, 0, UnixMillis::new(2)).expect("the turn is refused");
    assert_eq!(record.updated_at_ms, UnixMillis::new(2));
    let last_event = record.events.last().expect("a refusal event landed");
    match &last_event.kind {
        crate::event::EventKind::WorkTransition {
            previous,
            current,
            reason,
            ..
        } => {
            assert_eq!(*previous, Some(QueueStatus::Pending));
            assert_eq!(*current, QueueStatus::Failed);
            assert_eq!(
                reason.as_ref().map(CancellationReason::as_str),
                Some(ADMISSION_FAILED_REASON)
            );
        }
        other => panic!("expected a work transition event, got {other:?}"),
    }
}

#[test]
fn a_refusal_naming_no_turn_commits_nothing_at_all() {
    let mut record = test_record(Mode::Persistent, &["a"]);
    assert_eq!(
        fail_admission(&mut record, 1, UnixMillis::new(2)),
        Err(TransitionError::InvalidWorkState)
    );
    assert_eq!(record.state, State::Idle);
    assert_eq!(record.updated_at_ms, UnixMillis::new(1));
    assert!(record.events.is_empty());
}

#[test]
fn a_refusal_after_admission_reports_the_turn_was_running() {
    let mut record = test_record(Mode::Persistent, &["a"]);
    admit_work(&mut record, 0, UnixMillis::new(2)).expect("a admits");
    fail_admission(&mut record, 0, UnixMillis::new(3)).expect("the turn is refused");
    assert_eq!(record.queue[0].status, QueueStatus::Failed);
    assert_eq!(record.state, State::Idle);
    let last_event = record.events.last().expect("a refusal event landed");
    match &last_event.kind {
        crate::event::EventKind::WorkTransition { previous, current, .. } => {
            assert_eq!(*previous, Some(QueueStatus::Running));
            assert_eq!(*current, QueueStatus::Failed);
        }
        other => panic!("expected a work transition event, got {other:?}"),
    }
}
