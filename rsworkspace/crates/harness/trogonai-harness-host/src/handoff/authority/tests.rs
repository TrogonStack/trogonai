use std::num::NonZeroU64;

use crate::handoff::{RecoveryLimit, WorkerId};
use crate::journal::JournalSequence;

use super::*;

fn id() -> JournalId {
    JournalId::new("authority").unwrap()
}

fn request(worker: &str, predecessor: Option<JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: id(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(1_000),
        recovery_limit: RecoveryLimit::default(),
    }
}

fn at(epoch: JournalEpoch) -> JournalCursor {
    JournalCursor {
        epoch,
        sequence: JournalSequence::new(0),
    }
}

fn transaction(id: &JournalId, authority: Authority, epoch: JournalEpoch, now: i64) -> Transaction<'_> {
    Transaction::new(id, authority, at(epoch), None, Some(UnixMillis::new(now)))
}

/// The authority and epoch after one claim by `worker`.
fn claimed(id: &JournalId, worker: &str) -> (Authority, JournalEpoch, WorkerClaim) {
    let mut first = transaction(id, Authority::default(), JournalCursor::INITIAL.epoch, 0);
    let claim = first.claim(request(worker, None), ClaimKind::Execution).unwrap();
    let (authority, epoch, _) = first.into_parts();
    (authority, epoch, claim)
}

#[test]
fn a_claim_advances_the_epoch_and_is_persisted() {
    let id = id();
    let mut first = transaction(&id, Authority::default(), JournalCursor::INITIAL.epoch, 0);
    let claim = first.claim(request("first", None), ClaimKind::Execution).unwrap();
    assert!(first.changed());
    assert_eq!(claim.epoch(), first.epoch());
    assert_eq!(first.epoch().get(), 2);
    let (authority, epoch, _) = first.into_parts();

    let mut retry = transaction(&id, authority, epoch, 0);
    assert_eq!(retry.claim(request("first", None), ClaimKind::Execution), Ok(claim));
    assert!(!retry.changed(), "an exact retry changes nothing");
}

#[test]
fn a_rolled_back_clock_is_refused_without_persisting() {
    let id = id();
    let (authority, epoch, claim) = claimed(&id, "first");
    let mut later = transaction(&id, authority, epoch, 500);
    later.confirm(&claim, ClaimAccess::Journal).unwrap();
    assert!(later.changed(), "a confirm retains the clock it saw");
    let (authority, epoch, _) = later.into_parts();
    let mut rolled_back = transaction(&id, authority, epoch, 100);
    assert_eq!(
        rolled_back.current(&claim, ClaimAccess::Journal),
        Err(HandoffError::Deadline)
    );
    assert!(!rolled_back.changed());
}

#[test]
fn a_clock_floor_from_before_the_transaction_counts_as_movement() {
    let id = id();
    let (authority, epoch, claim) = claimed(&id, "first");
    let mut confirming = transaction(&id, authority, epoch, 300);
    confirming.raise_clock_floor(UnixMillis::new(200));
    confirming.confirm(&claim, ClaimAccess::Journal).unwrap();
    assert!(confirming.changed());

    let (authority, epoch, _) = confirming.into_parts();
    let mut behind = transaction(&id, authority, epoch, 250);
    behind.raise_clock_floor(UnixMillis::new(400));
    assert_eq!(
        behind.current(&claim, ClaimAccess::Journal),
        Err(HandoffError::Deadline)
    );
}

#[test]
fn an_observed_expiry_is_persisted_before_it_is_refused() {
    let id = id();
    let (authority, epoch, claim) = claimed(&id, "first");
    let mut late = transaction(&id, authority, epoch, 1_000);
    assert_eq!(late.current(&claim, ClaimAccess::Journal), Err(HandoffError::Deadline));
    assert!(late.changed());
    assert_eq!(late.authority().last_clock, Some(1_000));
}

#[test]
fn the_authority_round_trips_and_validates() {
    let id = id();
    let (authority, epoch, claim) = claimed(&id, "first");
    let mut targeting = transaction(&id, authority, epoch, 0);
    let target = RecoveryTarget {
        turn_id: NonZeroU64::MIN,
        input: None,
    };
    targeting.recovery_target(&claim, target.clone()).unwrap();
    let (authority, epoch, _) = targeting.into_parts();

    let bytes = serde_json::to_vec(&authority).unwrap();
    let decoded: Authority = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(serde_json::to_vec(&decoded).unwrap(), bytes);
    assert_eq!(decoded.validate(&id, at(epoch)), Ok(()));
    assert_eq!(decoded.bound_recovery_target(&id, &claim), Ok(Some(target)));
}

#[test]
fn an_authority_that_disagrees_with_its_journal_is_refused() {
    let id = id();
    let (authority, epoch, _) = claimed(&id, "first");
    assert_eq!(
        authority.validate(&id, at(JournalCursor::INITIAL.epoch)),
        Err(JournalStoreError::Invalid),
        "the journal's epoch must be the last claim's"
    );
    assert_eq!(
        Authority::default().validate(&id, at(epoch)),
        Err(JournalStoreError::Invalid),
        "an epoch past the first needs a claim"
    );
    let mut forged: serde_json::Value = serde_json::to_value(&authority).unwrap();
    forged["recoveries"] = 99.into();
    let forged: Authority = serde_json::from_value(forged).unwrap();
    assert_eq!(forged.validate(&id, at(epoch)), Err(JournalStoreError::Invalid));
}
