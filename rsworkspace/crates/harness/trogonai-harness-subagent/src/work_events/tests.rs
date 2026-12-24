use trogonai_harness_types::SessionId;

use crate::configuration::Configuration;
use crate::lifecycle::Mode;
use crate::name::SubagentName;
use crate::notification::{NotificationPolicy, NotificationPolicyInput};

use super::*;

fn work(raw: &str) -> OperationId {
    OperationId::new(raw).expect("an operation id")
}

fn running_record() -> Record {
    Record {
        child_id: SessionId::new("child").expect("a session id"),
        generation: 0,
        parent_id: Some(SessionId::new("parent").expect("a session id")),
        mode: Mode::Persistent,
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
        state: State::Running,
        archived_from: None,
        queue: vec![QueuedMessage {
            status: QueueStatus::Running,
            ..QueuedMessage::new(
                work("work"),
                SessionId::new("parent").expect("a session id"),
                "work",
                UnixMillis::new(1),
            )
        }],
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

#[test]
fn approval_transitions_are_idempotent_and_cancellation_wins() {
    let mut record = running_record();
    let id = work("work");
    assert_eq!(
        await_approval(&mut record, &id, UnixMillis::new(2)),
        Ok(ApprovalTransition::Changed)
    );
    assert_eq!(record.state, State::AwaitingApproval);
    assert_eq!(record.generation, 1);
    assert_eq!(
        await_approval(&mut record, &id, UnixMillis::new(3)),
        Ok(ApprovalTransition::AlreadyInState)
    );
    assert_eq!(record.generation, 1);
    assert_eq!(
        resume_approval(&mut record, &id, UnixMillis::new(4)),
        Ok(ApprovalTransition::Changed)
    );
    assert_eq!(record.state, State::Running);
    assert_eq!(
        resume_approval(&mut record, &id, UnixMillis::new(5)),
        Ok(ApprovalTransition::AlreadyInState)
    );
    record.queue[0].status = QueueStatus::Cancelled;
    record.state = State::Idle;
    assert_eq!(
        resume_approval(&mut record, &id, UnixMillis::new(6)),
        Ok(ApprovalTransition::CancellationWon)
    );
}

#[test]
fn work_nobody_is_holding_is_stale() {
    let mut record = running_record();
    assert_eq!(
        await_approval(&mut record, &work("other"), UnixMillis::new(2)),
        Ok(ApprovalTransition::StaleWork)
    );
    record.queue[0].status = QueueStatus::Pending;
    assert_eq!(
        await_approval(&mut record, &work("work"), UnixMillis::new(2)),
        Ok(ApprovalTransition::StaleWork)
    );
    assert!(record.events.is_empty());
}

#[test]
fn a_revision_lands_whole_and_carries_every_transition_under_one_number() {
    let mut record = running_record();
    let transitions = [
        TransitionInput {
            work_item_id: work("work"),
            previous: Some(QueueStatus::Running),
            current: QueueStatus::Interrupted,
            reason: Some(CancellationReason::new("host exited").expect("a cancellation reason")),
        },
        TransitionInput {
            work_item_id: work("work"),
            previous: Some(QueueStatus::Interrupted),
            current: QueueStatus::Running,
            reason: None,
        },
    ];
    append_revision(&mut record, &transitions, UnixMillis::new(9)).expect("a revision");
    assert_eq!(record.generation, 1);
    assert_eq!(record.next_event_sequence, 3);
    assert_eq!(record.updated_at_ms, UnixMillis::new(9));
    assert!(record.events.iter().all(|event| event.revision == 1));
    assert_eq!(
        record.events.iter().map(|event| event.sequence).collect::<Vec<_>>(),
        vec![1, 2]
    );
}

#[test]
fn no_transitions_is_not_a_revision() {
    let mut record = running_record();
    append_revision(&mut record, &[], UnixMillis::new(9)).expect("nothing to do");
    assert_eq!(record.generation, 0);
    assert_eq!(record.updated_at_ms, UnixMillis::new(1));
    assert!(record.events.is_empty());
}

#[test]
fn a_child_that_has_run_out_of_revisions_is_left_alone() {
    let mut record = running_record();
    record.generation = u64::MAX;
    let transitions = [TransitionInput {
        work_item_id: work("work"),
        previous: Some(QueueStatus::Running),
        current: QueueStatus::Completed,
        reason: None,
    }];
    assert_eq!(
        append_revision(&mut record, &transitions, UnixMillis::new(9)),
        Err(GenerationExhaustedError)
    );
    assert!(record.events.is_empty());

    record.generation = 0;
    record.next_event_sequence = u64::MAX;
    assert_eq!(
        append_revision(&mut record, &transitions, UnixMillis::new(9)),
        Err(GenerationExhaustedError)
    );
    assert!(record.events.is_empty());
}
