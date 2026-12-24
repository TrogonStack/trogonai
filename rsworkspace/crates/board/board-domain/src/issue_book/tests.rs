use super::*;
use crate::{
    board::ChannelPath,
    issue::{IssueStatus, NewIssue},
};

fn issue(id: &str, number: u64, revision: u64) -> Issue {
    Issue {
        silent_mentions: Default::default(),
        attachments: Vec::new(),
        attachment_origin: None,
        id: id.to_owned(),
        thread_id: crate::board::issue_thread_id(id).unwrap(),
        number,
        revision,
        pinned: false,
        author: "owner".to_owned(),
        created_at_ms: 10,
        updated_at_ms: 20,
        reopened_at_ms: None,
        data: NewIssue {
            tenant: Default::default(),
            channel: "dev".parse::<ChannelPath>().unwrap(),
            title: "Transfer me".to_owned(),
            body: String::new(),
            status: IssueStatus::Todo,
            assignees: Default::default(),
            labels: Default::default(),
            issue_type: None,
            milestone: None,
            fields: Default::default(),
        },
        workflow_step_id: None,
        started_at_ms: None,
    }
}

fn identity(actor: &str, key: &str) -> TransferIdentity {
    TransferIdentity::new(
        IssueLocation {
            board: "brd_01jd0000000000000000000001".to_owned(),
            id: "iss_01jd0000000000000000000001".to_owned(),
            number: 7,
        },
        "brd_01jd0000000000000000000002",
        actor,
        key,
        Some(3),
    )
    .unwrap()
}

fn lock(actor: &str, key: &str) -> TransferLock {
    TransferLock::new(
        identity(actor, key),
        issue("iss_01jd0000000000000000000001", 7, 3),
        "brd_01jd0000000000000000000001",
        7,
        1_000,
    )
    .unwrap()
}

fn competing_lock() -> TransferLock {
    let identity = TransferIdentity::new(
        IssueLocation {
            board: "brd_01jd0000000000000000000003".to_owned(),
            id: "iss_01jd0000000000000000000002".to_owned(),
            number: 8,
        },
        "brd_01jd0000000000000000000002",
        "actor",
        "key",
        Some(3),
    )
    .unwrap();
    TransferLock::new(
        identity,
        issue("iss_01jd0000000000000000000002", 8, 3),
        "brd_01jd0000000000000000000003",
        8,
        1_000,
    )
    .unwrap()
}

fn arrival(lock: &TransferLock) -> TransferArrival {
    let mut accepted = lock.issue.clone();
    accepted.number = 11;
    accepted.revision = 4;
    let receipt = TransferReceipt {
        transfer_id: lock.id.clone(),
        source: lock.identity.source.clone(),
        destination: IssueLocation {
            board: lock.identity.destination_board.clone(),
            id: accepted.id.clone(),
            number: accepted.number,
        },
        revision: accepted.revision,
    };
    TransferArrival::new(Transfer::from_lock(lock, receipt).unwrap(), accepted).unwrap()
}

fn apply(saga: &mut TransferSaga, command: TransferCommand) -> bool {
    match saga.decide(command).unwrap() {
        Some(event) => saga.apply(&event).unwrap(),
        None => false,
    }
}

#[test]
fn transfer_ids_require_canonical_board_and_issue_ids() {
    let mut transfer = identity("actor", "key");
    let source = transfer.source.clone();
    transfer.source.board = "source".into();
    assert!(transfer.validate().is_err());
    transfer.source = source.clone();
    transfer.source.id = "thr_01jd0000000000000000000001".into();
    assert!(transfer.validate().is_err());
    transfer.source = source;
    transfer.destination_board = "brd_invalid".into();
    assert!(transfer.validate().is_err());

    let mut lock = lock("actor", "key");
    let mut moved = arrival(&lock).transfer;
    lock.home = "home".into();
    assert!(lock.validate().is_err());
    moved.home = "home".into();
    assert!(moved.validate().is_err());
}

#[test]
fn lock_retains_the_issue_for_retry_and_fences_reads_and_mutations() {
    let mut saga = TransferSaga::default();
    let lock = lock("actor", "key");

    assert!(apply(&mut saga, TransferCommand::Lock(lock.clone())));
    assert_eq!(saga.lock_for_issue("iss_01jd0000000000000000000001"), Some(&lock));
    assert_eq!(saga.lock_for_number(7), Some(&lock));
    assert_eq!(
        saga.ensure_unlocked("iss_01jd0000000000000000000001"),
        Err(TransferSagaError::IssueLocked {
            transfer_id: lock.id.to_string()
        })
    );
    assert_eq!(saga.retry("actor", "key"), Some(TransferRetry::Pending(lock.clone())));

    assert!(!apply(&mut saga, TransferCommand::Lock(lock)));
}

#[test]
fn lock_identity_is_stable_and_key_reuse_conflicts() {
    let mut saga = TransferSaga::default();
    let original = lock("actor", "key");
    let mut changed = original.clone();
    changed.home = "brd_01jd0000000000000000000004".to_owned();

    apply(&mut saga, TransferCommand::Lock(original.clone()));
    assert_eq!(original.id, identity("actor", "key").id());
    assert_eq!(
        saga.decide(TransferCommand::Lock(changed)),
        Err(TransferSagaError::IdentityConflict)
    );

    let other_identity = TransferIdentity::new(
        IssueLocation {
            board: "brd_01jd0000000000000000000001".to_owned(),
            id: "iss_01jd0000000000000000000002".to_owned(),
            number: 8,
        },
        "brd_01jd0000000000000000000002",
        "actor",
        "key",
        Some(3),
    )
    .unwrap();
    let other = TransferLock::new(
        other_identity,
        issue("iss_01jd0000000000000000000002", 8, 3),
        "brd_01jd0000000000000000000001",
        8,
        1_000,
    )
    .unwrap();
    assert_eq!(
        saga.decide(TransferCommand::Lock(other)),
        Err(TransferSagaError::KeyConflict)
    );
}

#[test]
fn deadlines_distinguish_live_requests_from_abandoned_locks_without_unlocking() {
    let mut saga = TransferSaga::default();
    let lock = lock("actor", "key");
    let id = lock.id.clone();
    apply(&mut saga, TransferCommand::Lock(lock));

    assert_eq!(saga.lock_status(&id, 999), TransferLockStatus::Live);
    assert_eq!(saga.lock_status(&id, 1_000), TransferLockStatus::Abandoned);
    assert_eq!(saga.live_locks(999).count(), 1);
    assert_eq!(saga.abandoned_locks(1_000).count(), 1);
    assert!(saga.ensure_unlocked("iss_01jd0000000000000000000001").is_err());
}

#[test]
fn arrival_records_one_durable_decision_and_ignores_exact_duplicates() {
    let lock = lock("actor", "key");
    let arrival = arrival(&lock);
    let mut destination = TransferSaga::default();

    assert!(apply(
        &mut destination,
        TransferCommand::Arrive {
            source_lock: Box::new(lock.clone()),
            arrival: arrival.clone()
        }
    ));
    assert_eq!(
        destination.decision(&arrival.id()),
        Some(&TransferDecision::Accepted(arrival.clone()))
    );
    assert_eq!(
        destination.retry("actor", "key"),
        Some(TransferRetry::Accepted(arrival.transfer.clone()))
    );
    assert!(!apply(
        &mut destination,
        TransferCommand::Arrive {
            source_lock: Box::new(lock.clone()),
            arrival: arrival.clone()
        }
    ));

    let mut conflicting = arrival.clone();
    conflicting.issue.data.title = "Different".to_owned();
    assert_eq!(
        destination.decide(TransferCommand::Arrive {
            source_lock: Box::new(lock.clone()),
            arrival: conflicting
        }),
        Err(TransferSagaError::DecisionConflict)
    );
}

#[test]
fn source_unlock_requires_the_exact_durable_rejection() {
    let mut saga = TransferSaga::default();
    let lock = lock("actor", "key");
    let rejection = TransferRejection::new(lock.identity.clone(), "destination conflict").unwrap();
    apply(&mut saga, TransferCommand::Lock(lock.clone()));

    assert_eq!(
        saga.decide(TransferCommand::Unlock(rejection.clone())),
        Err(TransferSagaError::RejectionNotDurable)
    );

    assert!(apply(&mut saga, TransferCommand::Reject(rejection.clone())));
    assert!(apply(&mut saga, TransferCommand::Unlock(rejection.clone())));
    assert!(saga.lock_for_issue("iss_01jd0000000000000000000001").is_none());
    assert_eq!(
        saga.retry("actor", "key"),
        Some(TransferRetry::Unlocked(rejection.clone()))
    );
    assert_eq!(saga.lock_status(&lock.id, 0), TransferLockStatus::Settled);
    assert!(!apply(&mut saga, TransferCommand::Unlock(rejection)));
}

#[test]
fn departed_requires_the_lock_and_is_idempotent_after_completion() {
    let mut saga = TransferSaga::default();
    let lock = lock("actor", "key");
    let arrival = arrival(&lock);
    let transfer = arrival.transfer.clone();

    assert_eq!(
        saga.decide(TransferCommand::Depart(transfer.clone())),
        Err(TransferSagaError::MissingLock)
    );

    apply(&mut saga, TransferCommand::Lock(lock));
    assert!(apply(&mut saga, TransferCommand::Depart(transfer.clone())));
    assert!(saga.lock_for_issue("iss_01jd0000000000000000000001").is_none());
    assert_eq!(
        saga.retry("actor", "key"),
        Some(TransferRetry::Departed(transfer.clone()))
    );
    assert!(!apply(&mut saga, TransferCommand::Depart(transfer)));
}

#[test]
fn a_stale_lock_or_rejection_cannot_replace_a_settled_request() {
    let mut saga = TransferSaga::default();
    let lock = lock("actor", "key");
    let rejection = TransferRejection::new(lock.identity.clone(), "rejected").unwrap();
    apply(&mut saga, TransferCommand::Lock(lock.clone()));
    apply(&mut saga, TransferCommand::Reject(rejection.clone()));
    apply(&mut saga, TransferCommand::Unlock(rejection.clone()));

    assert!(!apply(&mut saga, TransferCommand::Lock(lock)));
    assert!(saga.lock_for_issue("iss_01jd0000000000000000000001").is_none());
    assert!(!apply(&mut saga, TransferCommand::Reject(rejection)));
}

#[test]
fn snapshot_parts_restore_indexes_and_reject_mismatched_entries() {
    let mut saga = TransferSaga::default();
    let lock = lock("actor", "key");
    let rejection = TransferRejection::new(lock.identity.clone(), "rejected").unwrap();
    apply(&mut saga, TransferCommand::Lock(lock.clone()));
    apply(&mut saga, TransferCommand::Reject(rejection));

    let restored = TransferSaga::from_parts(saga.to_parts()).unwrap();
    assert_eq!(restored, saga);

    let mut parts = saga.to_parts();
    parts.requests[0].1 = TransferId::parse("00".repeat(32)).unwrap();
    assert_eq!(
        TransferSaga::from_parts(parts),
        Err(TransferSagaError::IdentityConflict)
    );
}

#[test]
fn a_losing_rejection_preserves_the_winning_request_claim() {
    let winner_lock = lock("actor", "key");
    let loser_lock = competing_lock();
    let winner = arrival(&winner_lock);
    let rejection = TransferRejection::new(loser_lock.identity.clone(), "key_conflict").unwrap();
    let mut saga = TransferSaga::default();

    assert!(apply(
        &mut saga,
        TransferCommand::Arrive {
            source_lock: Box::new(winner_lock.clone()),
            arrival: winner.clone()
        }
    ));
    assert_eq!(
        saga.decide(TransferCommand::Reject(rejection.clone())),
        Err(TransferSagaError::KeyConflict)
    );
    assert!(apply(&mut saga, TransferCommand::RejectKeyConflict(rejection.clone())));
    assert_eq!(
        saga.retry("actor", "key"),
        Some(TransferRetry::Accepted(winner.transfer.clone()))
    );
    assert_eq!(
        saga.decision(&loser_lock.id),
        Some(&TransferDecision::Rejected(rejection))
    );
    assert_eq!(
        saga.decide(TransferCommand::Arrive {
            source_lock: Box::new(loser_lock.clone()),
            arrival: arrival(&loser_lock)
        }),
        Err(TransferSagaError::DecisionConflict)
    );

    let restored = TransferSaga::from_parts(saga.to_parts()).unwrap();
    assert_eq!(restored, saga);
    assert_eq!(
        restored.retry("actor", "key"),
        Some(TransferRetry::Accepted(winner.transfer))
    );
}

#[test]
fn a_losing_rejection_requires_an_existing_request_claim() {
    let loser = competing_lock();
    let rejection = TransferRejection::new(loser.identity, "key_conflict").unwrap();
    let saga = TransferSaga::default();

    assert_eq!(
        saga.decide(TransferCommand::RejectKeyConflict(rejection)),
        Err(TransferSagaError::KeyConflict)
    );
}

#[test]
fn snapshots_preserve_an_explicit_rejected_request_owner() {
    let winner = TransferRejection::new(lock("actor", "key").identity, "access_denied").unwrap();
    let loser = TransferRejection::new(competing_lock().identity, "key_conflict").unwrap();
    let key = winner.identity.request_key();
    let parts = TransferSagaParts {
        locks: Vec::new(),
        decisions: vec![
            (winner.id.clone(), TransferDecision::Rejected(winner.clone())),
            (loser.id.clone(), TransferDecision::Rejected(loser.clone())),
        ],
        completions: Vec::new(),
        requests: vec![(key, winner.id.clone())],
    };

    let restored = TransferSaga::from_parts(parts).unwrap();
    assert_eq!(restored.retry("actor", "key"), Some(TransferRetry::Rejected(winner)));
    assert_eq!(restored.decision(&loser.id), Some(&TransferDecision::Rejected(loser)));
}

#[test]
fn snapshots_reject_ambiguous_rejected_request_ownership() {
    let winner = TransferRejection::new(lock("actor", "key").identity, "access_denied").unwrap();
    let loser = TransferRejection::new(competing_lock().identity, "key_conflict").unwrap();
    let parts = TransferSagaParts {
        locks: Vec::new(),
        decisions: vec![
            (winner.id.clone(), TransferDecision::Rejected(winner)),
            (loser.id.clone(), TransferDecision::Rejected(loser)),
        ],
        completions: Vec::new(),
        requests: Vec::new(),
    };

    assert_eq!(
        TransferSaga::from_parts(parts),
        Err(TransferSagaError::IdentityConflict)
    );
}

#[test]
fn snapshots_reject_two_accepted_decisions_for_one_request_key() {
    let winner = arrival(&lock("actor", "key"));
    let loser = arrival(&competing_lock());
    let key = winner.transfer.identity().request_key();
    let parts = TransferSagaParts {
        locks: Vec::new(),
        decisions: vec![
            (winner.id(), TransferDecision::Accepted(winner.clone())),
            (loser.id(), TransferDecision::Accepted(loser)),
        ],
        completions: Vec::new(),
        requests: vec![(key, winner.id())],
    };

    assert_eq!(
        TransferSaga::from_parts(parts),
        Err(TransferSagaError::IdentityConflict)
    );
}

#[test]
fn arrival_command_rejects_a_different_source_lock() {
    let source = lock("actor", "key");
    let command = TransferCommand::Arrive {
        source_lock: Box::new(competing_lock()),
        arrival: arrival(&source),
    };
    assert_eq!(
        TransferSaga::default().decide(command),
        Err(TransferSagaError::IdentityConflict)
    );
}
