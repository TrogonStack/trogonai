use trogonai_harness_types::operation::{BoundOperationId, OperationSource};

use super::*;
use crate::lifecycle::Mode;

fn record() -> Record {
    Record {
        child_id: SessionId::new("child-id").expect("a session id"),
        generation: 0,
        parent_id: None,
        mode: Mode::Persistent,
        configuration: Configuration::new(SubagentName::new("child").expect("a subagent name")),
        state: State::Idle,
        archived_from: None,
        queue: Vec::new(),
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

fn bound(invocation: &str, epoch: u64) -> OperationId {
    OperationId::new(BoundOperationId::issued(invocation, OperationSource::Model, epoch).to_string())
        .expect("an operation id")
}

fn asking() -> RequestFingerprint {
    let command = Command::validated(crate::command::CommandInput {
        lifecycle: Some(crate::command::LifecycleInput {
            id: "child-id".to_owned(),
            action: LifecycleAction::Cancel,
        }),
        ..crate::command::CommandInput::default()
    })
    .expect("a lifecycle command");
    RequestFingerprint::of(&OperationRequestFingerprintInput::new(
        &command,
        "parent-id",
        "child-id",
    ))
}

fn identity(id: &OperationId, admitted: bool) -> TrustedOperationIdentity {
    TrustedOperationIdentity::Bound {
        identity: BoundOperationIdentity::of(id).expect("an id that carries a domain"),
        admitted,
    }
}

#[test]
fn an_admitted_older_operation_the_record_never_saw_is_a_first_asking() {
    let id = bound("late-old-call", 3);
    assert_eq!(
        existing_operation(Some(&record()), &id, asking(), None, identity(&id, true),),
        ExistingOperation::Absent
    );
}

#[test]
fn an_operation_its_issuer_no_longer_admits_is_past_replaying() {
    let id = bound("late-old-call", 3);
    assert_eq!(
        existing_operation(None, &id, asking(), None, identity(&id, false),),
        ExistingOperation::Expired
    );
}
