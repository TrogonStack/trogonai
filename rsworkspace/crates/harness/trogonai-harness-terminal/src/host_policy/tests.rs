use super::*;
use std::num::NonZeroU64;

fn exchange(value: u64) -> CorrelationId {
    CorrelationId::new(NonZeroU64::new(value).expect("an exchange"))
}

#[test]
fn a_host_goes_away_only_when_nobody_is_owed_anything() {
    assert!(idle_eligible(IdleFacts::default()));
    for facts in [
        IdleFacts {
            connected_clients: 1,
            ..IdleFacts::default()
        },
        IdleFacts {
            pending_requests: 1,
            ..IdleFacts::default()
        },
        IdleFacts {
            live_work: 1,
            ..IdleFacts::default()
        },
    ] {
        assert!(!idle_eligible(facts), "{facts:?}");
    }
}

#[test]
fn a_queue_is_bounded_and_a_host_on_its_way_out_takes_nothing_on() {
    assert_eq!(
        classify_queue_admission(QueueFacts {
            queued: QUEUE_CAPACITY - 1,
            capacity: QUEUE_CAPACITY,
            run: RunState::Running,
        }),
        QueueAdmission::Admit
    );
    assert_eq!(
        classify_queue_admission(QueueFacts {
            queued: QUEUE_CAPACITY,
            capacity: QUEUE_CAPACITY,
            run: RunState::Running,
        }),
        QueueAdmission::Full
    );
    assert_eq!(
        classify_queue_admission(QueueFacts {
            queued: 0,
            capacity: QUEUE_CAPACITY,
            run: RunState::Stopping,
        }),
        QueueAdmission::Stopping
    );
}

#[test]
fn nothing_is_cleared_away_without_both_the_lock_and_proof_the_last_host_is_gone() {
    for (connection, lock, identity, expected) in [
        (
            ConnectionEvidence::Refused,
            LockEvidence::Held,
            IdentityEvidence::Dead,
            Reconciliation::WaitForAuthority,
        ),
        (
            ConnectionEvidence::Refused,
            LockEvidence::Acquired,
            IdentityEvidence::Live,
            Reconciliation::PreserveIdentityConflict,
        ),
        (
            ConnectionEvidence::Refused,
            LockEvidence::Acquired,
            IdentityEvidence::Unverifiable,
            Reconciliation::PreserveIdentityConflict,
        ),
        (
            ConnectionEvidence::Refused,
            LockEvidence::Acquired,
            IdentityEvidence::Dead,
            Reconciliation::RemoveStaleThenStart,
        ),
        (
            ConnectionEvidence::EndpointMissing,
            LockEvidence::Acquired,
            IdentityEvidence::Absent,
            Reconciliation::StartHost,
        ),
        (
            ConnectionEvidence::Connected,
            LockEvidence::Unavailable,
            IdentityEvidence::Live,
            Reconciliation::ReuseConnected,
        ),
        (
            ConnectionEvidence::Failed,
            LockEvidence::Unavailable,
            IdentityEvidence::Dead,
            Reconciliation::Unavailable,
        ),
    ] {
        assert_eq!(
            classify_reconciliation(connection, lock, identity),
            expected,
            "{connection:?} {lock:?} {identity:?}"
        );
    }
}

#[test]
fn calling_one_exchange_off_leaves_the_others_outstanding() {
    let mut pending = PendingRequests::default();
    pending.add(exchange(1)).expect("one exchange");
    pending.add(exchange(2)).expect("another");
    assert_eq!(
        pending.add(exchange(1)),
        Err(PendingRequestRefusedError::DuplicateCorrelation)
    );
    assert!(pending.cancel(exchange(1)));
    assert!(!pending.contains(exchange(1)));
    assert!(pending.contains(exchange(2)));
    assert!(!pending.cancel(exchange(99)));
    assert!(pending.complete(exchange(2)));
}

#[test]
fn a_host_owes_no_more_answers_than_it_will_hold() {
    let mut pending = PendingRequests::default();
    for value in 1..=OUTCOME_CAPACITY as u64 {
        pending.add(exchange(value)).expect("an exchange it holds");
    }
    assert_eq!(
        pending.add(exchange(OUTCOME_CAPACITY as u64 + 1)),
        Err(PendingRequestRefusedError::CapacityExceeded)
    );
    assert!(pending.complete(exchange(1)));
    pending
        .add(exchange(OUTCOME_CAPACITY as u64 + 1))
        .expect("the room the answered one left");
}
