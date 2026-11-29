use std::num::NonZeroU64;

use trogonai_harness_host::handoff::{RecoveryLimit, WorkerId};
use trogonai_harness_host::journal::JournalSequence;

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

fn transaction<'a>(id: &'a JournalId, authority: Authority, epoch: JournalEpoch, now: i64) -> Transaction<'a> {
    Transaction {
        id,
        authority,
        epoch,
        cursor: JournalCursor {
            epoch,
            sequence: JournalSequence::new(0),
        },
        prefix: None,
        sampled: Some(UnixMillis::new(now)),
        write: false,
    }
}

#[test]
fn a_claim_advances_the_epoch_and_is_published() {
    let id = id();
    let mut first = transaction(&id, Authority::default(), JournalCursor::INITIAL.epoch, 0);
    let claim = first.claim(request("first", None), false, false).unwrap();
    assert!(first.write);
    assert_eq!(claim.epoch(), first.epoch);
    assert_eq!(first.epoch.get(), 2);

    let mut retry = transaction(&id, first.authority.clone(), first.epoch, 0);
    assert_eq!(retry.claim(request("first", None), false, false), Ok(claim));
    assert!(!retry.write, "an exact retry writes nothing");
}

#[test]
fn a_rolled_back_clock_is_refused_without_writing() {
    let id = id();
    let authority = Authority {
        last_clock: Some(500),
        ..Authority::default()
    };
    let mut rolled_back = transaction(&id, authority, JournalCursor::INITIAL.epoch, 100);
    assert_eq!(rolled_back.now(), Err(HandoffError::Deadline));
    assert!(!rolled_back.write);
}

#[test]
fn an_observed_expiry_is_retained_before_it_is_refused() {
    let id = id();
    let mut claiming = transaction(&id, Authority::default(), JournalCursor::INITIAL.epoch, 0);
    let claim = claiming.claim(request("first", None), false, false).unwrap();
    let mut late = transaction(&id, claiming.authority, claiming.epoch, 1_000);
    assert_eq!(late.authority(&claim), Err(HandoffError::Deadline));
    assert!(late.write);
    assert_eq!(late.authority.last_clock, Some(1_000));
}

#[test]
fn the_authority_round_trips_through_its_record() {
    let id = id();
    let mut claiming = transaction(&id, Authority::default(), JournalCursor::INITIAL.epoch, 0);
    let claim = claiming.claim(request("first", None), false, false).unwrap();
    claiming.current_mut(&claim).unwrap().target = Some(
        RecoveryTargetFixture {
            turn_id: NonZeroU64::MIN,
        }
        .into(),
    );
    let bytes = serde_json::to_vec(&claiming.authority).unwrap();
    let decoded: Authority = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(decoded.receipt(&id, &claim).unwrap().epoch, claim.epoch());
    assert!(decoded.claims[0].target.is_some());
}

struct RecoveryTargetFixture {
    turn_id: NonZeroU64,
}

impl From<RecoveryTargetFixture> for records::Target {
    fn from(fixture: RecoveryTargetFixture) -> Self {
        trogonai_harness_host::handoff::RecoveryTarget {
            turn_id: fixture.turn_id,
            input: None,
        }
        .into()
    }
}
