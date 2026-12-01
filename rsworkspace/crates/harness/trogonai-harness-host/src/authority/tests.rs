use std::num::NonZeroU64;

use crate::handoff::{RecoveryLimit, WorkerAdmissionMetadata, WorkerId};
use crate::journal::JournalSequence;
use crate::scope_lifecycle::ScopeChangeId;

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

/// The authority and epoch after one claim bound a repair target.
fn targeted(id: &JournalId) -> (Authority, JournalEpoch, WorkerClaim, RecoveryTarget) {
    let (authority, epoch, claim) = claimed(id, "first");
    let mut targeting = transaction(id, authority, epoch, 0);
    let target = RecoveryTarget {
        turn_id: NonZeroU64::MIN,
        input: None,
    };
    targeting.recovery_target(&claim, target.clone()).unwrap();
    let (authority, epoch, _) = targeting.into_parts();
    (authority, epoch, claim, target)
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
        behind.confirm(&claim, ClaimAccess::Journal),
        Err(HandoffError::Deadline)
    );
    assert!(behind.changed(), "only the raised floor accounts for the write");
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
    let (authority, epoch, claim, target) = targeted(&id);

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
    forged_is_refused(&authority, epoch, "a budget its claims did not spend", |forged| {
        forged["budget"]["recoveries"] = 1.into();
    });
    forged_is_refused(&authority, epoch, "claims without a clock", |forged| {
        forged["last_clock"] = serde_json::Value::Null;
    });
    let skipped = epoch.successor().unwrap();
    forged_is_refused(&authority, skipped, "a first claim past the second epoch", |forged| {
        forged["claims"][0]["epoch"] = skipped.get().into();
    });
}

#[test]
fn a_halt_without_exhausted_terminal_repairs_is_refused() {
    let id = id();
    let (authority, epoch, _) = claimed(&id, "first");
    forged_is_refused(
        &authority,
        epoch.successor().unwrap(),
        "a halt no claim caused",
        |forged| {
            forged["halt"] = "halted".into();
        },
    );
    forged_is_refused(
        &Authority::default(),
        JournalCursor::INITIAL.epoch.successor().unwrap(),
        "a halt without a claim",
        |forged| forged["halt"] = "halted".into(),
    );
}

#[test]
fn an_inherited_repair_target_cannot_be_dropped_or_replaced() {
    let id = id();
    let (authority, epoch, _, _) = targeted(&id);
    let (authority, epoch, claim) = succeeded(&id, (authority, epoch), ClaimKind::Execution, 1);
    assert_eq!(authority.validate(&id, at(epoch)), Ok(()));
    forged_is_refused(&authority, epoch, "a dropped target", |forged| {
        forged["claims"][1]["target"] = serde_json::Value::Null;
    });
    forged_is_refused(&authority, epoch, "a replaced target", |forged| {
        forged["claims"][1]["target"]["turn"] = 2.into();
    });
    forged_is_refused(&authority, epoch, "a targeted claim settled as completed", |forged| {
        forged["claims"][1]["outcome"] = "completed".into();
    });

    let mut settling = transaction(&id, authority, epoch, 0);
    settling.settle(&claim, Settlement::Failed).unwrap();
    let (authority, epoch, _) = settling.into_parts();
    let (authority, epoch, _) = succeeded(&id, (authority, epoch), ClaimKind::Execution, 1);
    assert_eq!(
        authority.validate(&id, at(epoch)),
        Ok(()),
        "a settled target is not inherited"
    );
}

#[test]
fn a_claim_for_another_journal_is_refused() {
    let id = id();
    let foreign = |worker| ClaimRequest {
        journal_id: JournalId::new("another").unwrap(),
        ..request(worker, None)
    };
    let (authority, epoch, _) = claimed(&id, "first");
    for (authority, epoch, worker) in [
        (Authority::default(), JournalCursor::INITIAL.epoch, "fresh"),
        (authority, epoch, "first"),
    ] {
        let mut claiming = transaction(&id, authority, epoch, 0);
        assert_eq!(
            claiming.claim(foreign(worker), ClaimKind::Execution),
            Err(HandoffError::Invalid)
        );
        assert!(!claiming.changed());
        assert_eq!(claiming.epoch(), epoch);
    }
}

fn forged_is_refused(
    authority: &Authority,
    epoch: JournalEpoch,
    reason: &str,
    forge: impl FnOnce(&mut serde_json::Value),
) {
    let mut forged = serde_json::to_value(authority).unwrap();
    forge(&mut forged);
    let forged: Authority = serde_json::from_value(forged).unwrap();
    assert_eq!(
        forged.validate(&id(), at(epoch)),
        Err(JournalStoreError::Invalid),
        "{reason}"
    );
}

/// An unsettled claim, `successors` unresolved claims of `kind` later.
fn succeeded(
    id: &JournalId,
    (mut authority, mut epoch): (Authority, JournalEpoch),
    kind: ClaimKind,
    successors: usize,
) -> (Authority, JournalEpoch, WorkerClaim) {
    let mut claim = None;
    for _ in 0..successors {
        let mut next = transaction(id, authority, epoch, 0);
        let worker = format!("worker-{}", epoch.get());
        let predecessor = (epoch != JournalCursor::INITIAL.epoch).then_some(epoch);
        claim = Some(next.claim(request(&worker, predecessor), kind).unwrap());
        (authority, epoch, _) = next.into_parts();
    }
    (authority, epoch, claim.unwrap())
}

#[test]
fn an_exhausted_and_halted_authority_validates_at_every_step() {
    let id = id();
    let limit = RecoveryLimit::default().get();
    let initial = (Authority::default(), JournalCursor::INITIAL.epoch);
    let (authority, epoch, _) = succeeded(&id, initial, ClaimKind::Execution, limit + 1);
    assert_eq!(authority.validate(&id, at(epoch)), Ok(()));
    let (authority, epoch, claim) = succeeded(&id, (authority, epoch), ClaimKind::Terminal, MAX_TERMINAL_REPAIRS);
    assert_eq!(authority.validate(&id, at(epoch)), Ok(()));

    let mut halting = transaction(&id, authority.clone(), epoch, 0);
    assert_eq!(
        halting.claim(request("too-late", Some(epoch)), ClaimKind::Terminal),
        Err(HandoffError::RecoveryExhausted)
    );
    let (halted, halted_epoch, changed) = halting.into_parts();
    assert!(changed && halted.halt == HaltState::Halted);
    assert_eq!(halted.validate(&id, at(halted_epoch)), Ok(()));

    let mut settling = transaction(&id, authority, epoch, 0);
    settling.settle(&claim, Settlement::Failed).unwrap();
    let (authority, epoch, _) = settling.into_parts();
    let (authority, epoch, _) = succeeded(&id, (authority, epoch), ClaimKind::Execution, 1);
    assert_eq!(authority.budget.recoveries, 0);
    assert_eq!(authority.validate(&id, at(epoch)), Ok(()));
}

/// An admission from `source` over an empty prefix.
fn admission(source: WorkerClaim) -> (JournalLoad, WorkerAdmissionRequest) {
    let load = JournalLoad {
        cursor: at(source.epoch()),
        snapshot: None,
        events: Vec::new(),
    };
    let admission = WorkerAdmissionRequest {
        id: WorkerAdmissionId::new("admission").unwrap(),
        destination: request("destination", Some(source.epoch())),
        source,
        expected: load.cursor,
        prefix_fingerprint: worker_admission_fingerprint(&load),
        metadata: WorkerAdmissionMetadata::new(b"profile".to_vec()).unwrap(),
    };
    (load, admission)
}

#[test]
fn an_admission_from_a_source_that_could_not_execute_is_refused() {
    let id = id();
    let (authority, _, source) = claimed(&id, "first");
    let (load, admission) = admission(source);
    let mut admitting = Transaction::new(&id, authority, load.cursor, Some(&load), Some(UnixMillis::new(0)));
    let prepared = admitting.prepare(&admission).unwrap();
    admitting.admit(&prepared).unwrap();
    for (name, disposition) in [
        ("stop", ScopeDisposition::Stopped),
        ("resume", ScopeDisposition::Active),
    ] {
        let expected = admitting.authority().scope_status().generation;
        admitting
            .change_scope(ScopeChange {
                id: ScopeChangeId::new(name).unwrap(),
                expected,
                disposition,
            })
            .unwrap();
    }
    let (authority, epoch, _) = admitting.into_parts();
    assert_eq!(authority.validate(&id, at(epoch)), Ok(()));

    let resumed = serde_json::to_value(authority.scope_status().generation).unwrap();
    forged_is_refused(&authority, epoch, "a destination in another generation", |forged| {
        forged["claims"][1]["scope_generation"] = resumed;
    });
    forged_is_refused(&authority, epoch, "a settled source", |forged| {
        forged["claims"][0]["outcome"] = "cutoff".into();
    });
    let (targeted, _, _, _) = targeted(&id);
    let target = serde_json::to_value(&targeted.claims[0].target).unwrap();
    forged_is_refused(&authority, epoch, "a targeted source", |forged| {
        forged["claims"][0]["target"] = target.clone();
        forged["claims"][1]["target"] = target;
    });
}

#[test]
fn an_admission_its_budget_cannot_grant_is_never_reserved() {
    let id = id();
    let limit = RecoveryLimit::default().get();
    for (claims, expected) in [(limit, Ok(())), (limit + 1, Err(HandoffError::RecoveryExhausted))] {
        let initial = (Authority::default(), JournalCursor::INITIAL.epoch);
        let (authority, _, source) = succeeded(&id, initial, ClaimKind::Execution, claims);
        let (load, admission) = admission(source);
        let mut late = Transaction::new(
            &id,
            authority.clone(),
            load.cursor,
            Some(&load),
            Some(UnixMillis::new(1_000)),
        );
        assert_eq!(late.prepare(&admission), Err(HandoffError::Deadline));
        assert!(late.changed(), "an expiry is retained before the budget is considered");
        let mut preparing = Transaction::new(&id, authority, load.cursor, Some(&load), Some(UnixMillis::new(0)));
        assert_eq!(preparing.prepare(&admission).map(|_| ()), expected);
        assert_eq!(preparing.changed(), expected.is_ok());
    }
}
