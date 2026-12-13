//! Public awaited claim capability contracts over real native private storage.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "support/async_claim_capability.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures_executor::block_on;
use std::time::{Duration, Instant};
use support::{Fixture, Operation, Reply, SyncFaults};
use trogonai_harness_host::handoff::{ClaimAccess, HandoffError, HandoffStore, Settlement, WorkerClaim};
use trogonai_harness_host::journal::{JournalId, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::scope_lifecycle::{
    ScopeAdmin, ScopeChange, ScopeChangeId, ScopeDisposition, ScopeGeneration,
};

fn id() -> JournalId {
    JournalId::new("awaited-authority").unwrap()
}
fn current(fixture: &Fixture) -> WorkerClaim {
    block_on(fixture.store().claim(fixture.request(&id(), "original", None))).unwrap()
}

#[test]
fn sync_effect_check_correctly_refuses_a_real_held_lock_then_keeps_the_same_claim() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let claim = current(&fixture);
    assert_eq!(store.check(&claim), Ok(()));
    let before = block_on(store.load(&id(), LoadBounds::default())).unwrap();
    let held = fixture.hold(&id());
    assert_eq!(
        store.check(&claim),
        Err(HandoffError::Storage(JournalStoreError::Unavailable))
    );
    assert_eq!(
        store.check_journal(&claim),
        Err(HandoffError::Storage(JournalStoreError::Unavailable))
    );
    drop(held);
    assert_eq!(store.check(&claim), Ok(()));
    assert_eq!(store.check_journal(&claim), Ok(()));
    assert_eq!(block_on(store.load(&id(), LoadBounds::default())).unwrap(), before);
}

#[test]
fn confirm_claim_waits_for_actual_native_contention_then_confirms_the_current_claim() {
    let fixture = Fixture::new();
    let claim = current(&fixture);
    let held = fixture.hold(&id());
    let waiting = fixture.waiter(claim.clone(), Operation::Confirm(ClaimAccess::Execution));
    waiting.require_real_contention();
    drop(held);
    assert_eq!(waiting.finish(), Ok(Reply::Confirmed));
    assert_eq!(fixture.store().check(&claim), Ok(()));
}

#[test]
fn load_claimed_waits_for_actual_native_contention_and_returns_the_exact_current_prefix() {
    let fixture = Fixture::new();
    let claim = current(&fixture);
    let store = fixture.store();
    let before = block_on(store.load(&id(), LoadBounds::default())).unwrap();
    block_on(store.append_claimed(&claim, before.cursor, b"retained input")).unwrap();
    let expected = block_on(store.load(&id(), LoadBounds::default())).unwrap();
    let held = fixture.hold(&id());
    let waiting = fixture.waiter(
        claim.clone(),
        Operation::Load(ClaimAccess::Journal, LoadBounds::default()),
    );
    waiting.require_real_contention();
    drop(held);
    assert_eq!(waiting.finish(), Ok(Reply::Loaded(expected)));
    assert_eq!(fixture.store().check(&claim), Ok(()));
}

fn waiting_revalidation(change: impl Fn(&Fixture, &WorkerClaim), expected: HandoffError) {
    for operation in [
        Operation::Confirm(ClaimAccess::Execution),
        Operation::Load(ClaimAccess::Journal, LoadBounds::default()),
    ] {
        let fixture = Fixture::new();
        let mut request = fixture.request(&id(), "original", None);
        request.deadline = trogonai_harness_types::UnixMillis::new(1_500);
        let claim = block_on(fixture.store().claim(request)).unwrap();
        assert_eq!(fixture.store().check(&claim), Ok(()));
        let held = fixture.hold(&id());
        let waiting = fixture.waiter(claim.clone(), operation);
        waiting.require_real_contention();
        drop(held);
        change(&fixture, &claim);
        assert_eq!(waiting.finish(), Err(expected));
    }
}

#[test]
fn awaited_claim_revalidates_takeover_after_waiting_for_the_real_lock() {
    waiting_revalidation(
        |fixture, claim| {
            let successor = block_on(
                fixture
                    .store()
                    .claim(fixture.request(&id(), "successor", Some(claim.epoch()))),
            )
            .unwrap();
            assert_ne!(successor.epoch(), claim.epoch());
        },
        HandoffError::Fenced,
    );
}

#[test]
fn awaited_claim_revalidates_settlement_after_waiting_for_the_real_lock() {
    waiting_revalidation(
        |fixture, claim| {
            block_on(fixture.store().settle(claim, Settlement::Completed)).unwrap();
        },
        HandoffError::Fenced,
    );
}

#[test]
fn awaited_claim_does_not_revive_an_old_generation_after_scope_stop_and_resume_while_waiting() {
    waiting_revalidation(
        |fixture, _| {
            let admin = ScopeAdmin::new(fixture.store(), id());
            block_on(admin.change(ScopeChange {
                id: ScopeChangeId::new("stop").unwrap(),
                expected: ScopeGeneration::initial(),
                disposition: ScopeDisposition::Stopped,
            }))
            .unwrap();
            block_on(admin.change(ScopeChange {
                id: ScopeChangeId::new("resume").unwrap(),
                expected: ScopeGeneration::new(2).unwrap(),
                disposition: ScopeDisposition::Active,
            }))
            .unwrap();
        },
        HandoffError::Fenced,
    );
}

#[test]
fn awaited_claim_revalidates_expiry_and_persists_it_before_refusal() {
    waiting_revalidation(
        |fixture, _| {
            fixture.clock.set(2_000);
        },
        HandoffError::Deadline,
    );
    let fixture = Fixture::new();
    let mut request = fixture.request(&id(), "expiry-high-water", None);
    request.deadline = trogonai_harness_types::UnixMillis::new(1_500);
    let claim = block_on(fixture.store().claim(request)).unwrap();
    fixture.clock.set(2_000);
    assert_eq!(
        block_on(fixture.store().confirm_claim(&claim, ClaimAccess::Execution)),
        Err(HandoffError::Deadline)
    );
    fixture.clock.set(1_200);
    assert_eq!(fixture.store().check(&claim), Err(HandoffError::Deadline));
}

#[test]
fn awaited_claim_refuses_a_backward_clock_observed_after_the_real_lock_wait() {
    waiting_revalidation(
        |fixture, _| {
            fixture.clock.set(900);
        },
        HandoffError::Deadline,
    );
}

#[test]
fn successful_async_confirmation_and_claimed_read_retain_the_clock_high_water_across_handles() {
    for load in [false, true] {
        let fixture = Fixture::new();
        let claim = current(&fixture);
        fixture.clock.set(1_400);
        if load {
            block_on(
                fixture
                    .store()
                    .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::default()),
            )
            .expect("awaited claimed read must exist and confirm its authority clock");
        } else {
            block_on(fixture.store().confirm_claim(&claim, ClaimAccess::Execution))
                .expect("awaited confirmation must exist and retain its authority clock");
        }
        fixture.clock.set(1_200);
        assert_eq!(fixture.store().check(&claim), Err(HandoffError::Deadline));
    }
}

#[test]
fn awaited_claim_obeys_host_cancellation_while_waiting_for_the_real_lock() {
    let fixture = Fixture::new();
    let claim = current(&fixture);
    let held = fixture.hold(&id());
    let waiting = fixture.waiter(claim, Operation::Confirm(ClaimAccess::Execution));
    waiting.require_real_contention();
    fixture.cancel.cancel();
    drop(held);
    assert_eq!(
        waiting.finish(),
        Err(HandoffError::Storage(JournalStoreError::Unavailable))
    );
}

#[test]
fn awaited_claim_has_a_finite_native_lock_budget_without_fencing_the_current_claim() {
    let fixture = Fixture::new();
    let claim = current(&fixture);
    let held = fixture.hold(&id());
    let waiting = fixture.waiter(claim.clone(), Operation::Confirm(ClaimAccess::Execution));
    waiting.require_real_contention();
    assert_eq!(
        waiting.finish(),
        Err(HandoffError::Storage(JournalStoreError::Unavailable))
    );
    drop(held);
    assert_eq!(fixture.store().check(&claim), Ok(()));
}

#[test]
fn awaited_claim_refuses_a_forged_invocation_even_with_the_current_epoch() {
    let fixture = Fixture::new();
    let current = current(&fixture);
    let forged = WorkerClaim::confirmed(fixture.request(&id(), "different-invocation", None), current.epoch());
    assert_eq!(fixture.store().check(&forged), Err(HandoffError::Fenced));
    for access in [ClaimAccess::Execution, ClaimAccess::Journal] {
        assert_eq!(
            block_on(fixture.store().confirm_claim(&forged, access)),
            Err(HandoffError::Fenced)
        );
        assert_eq!(
            block_on(fixture.store().load_claimed(&forged, access, LoadBounds::default())),
            Err(HandoffError::Fenced)
        );
    }
}

#[test]
fn claimed_load_enforces_combined_bytes_event_bounds_and_the_claim_epoch() {
    block_on(async {
        let fixture = Fixture::new();
        let store = fixture.store();
        let claim = store.claim(fixture.request(&id(), "original", None)).await.unwrap();
        let empty = store.load(&id(), LoadBounds::default()).await.unwrap();
        let one = store.append_claimed(&claim, empty.cursor, b"alpha").await.unwrap();
        let two = store.append_claimed(&claim, one, b"beta").await.unwrap();
        for bounds in [LoadBounds::new(8, 2).unwrap(), LoadBounds::new(9, 1).unwrap()] {
            assert_eq!(
                store.load_claimed(&claim, ClaimAccess::Journal, bounds).await,
                Err(HandoffError::Storage(JournalStoreError::TooLarge))
            );
        }
        let exact = store
            .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::new(9, 2).unwrap())
            .await
            .expect("exact complete claimed prefix");
        assert_eq!(exact.cursor, two);
        assert_eq!(exact.cursor.epoch, claim.epoch());
        assert_eq!(exact.events, vec![b"alpha".to_vec(), b"beta".to_vec()]);
        store.checkpoint_claimed(&claim, two, b"snapshot").await.unwrap();
        let tail = store.append_claimed(&claim, two, b"x").await.unwrap();
        assert_eq!(
            store
                .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::new(8, 1).unwrap())
                .await,
            Err(HandoffError::Storage(JournalStoreError::TooLarge))
        );
        let exact = store
            .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::new(9, 1).unwrap())
            .await
            .unwrap();
        assert_eq!(exact.cursor, tail);
        assert_eq!(exact.snapshot.as_deref(), Some(b"snapshot".as_slice()));
        assert_eq!(exact.events, vec![b"x".to_vec()]);
    });
}

#[test]
fn claimed_load_cannot_acknowledge_an_uncertain_prefix_without_a_successful_native_barrier() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture
            .store()
            .claim(fixture.request(&id(), "original", None))
            .await
            .unwrap();
        let faults = Arc::new(SyncFaults::default());
        let store = fixture.faulty(faults.clone());
        let before = store.load(&id(), LoadBounds::default()).await.unwrap();
        let renamed_before = faults.renames.load(Ordering::SeqCst);
        faults.failures.store(2, Ordering::SeqCst);
        assert_eq!(
            store.append_claimed(&claim, before.cursor, b"uncertain prefix").await,
            Err(JournalStoreError::Unavailable)
        );
        assert_eq!(
            faults.renames.load(Ordering::SeqCst),
            renamed_before + 1,
            "fault must follow the actual data rename"
        );
        let syncs_after_write = faults.syncs.load(Ordering::SeqCst);
        assert_eq!(
            store
                .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::default())
                .await,
            Err(HandoffError::Storage(JournalStoreError::Unavailable)),
            "visible bytes cannot bypass a failed confirmation barrier"
        );
        assert!(
            faults.syncs.load(Ordering::SeqCst) > syncs_after_write,
            "the claimed read must reach a real native confirmation attempt"
        );
        let confirmed = fixture
            .faulty(faults.clone())
            .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::default())
            .await
            .expect("exact claimed read retry after native confirmation recovers");
        assert_eq!(confirmed.cursor, before.cursor.successor().unwrap());
        assert_eq!(confirmed.cursor.epoch, claim.epoch());
        assert_eq!(confirmed.events, vec![b"uncertain prefix".to_vec()]);
        let exact = fixture
            .faulty(faults)
            .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::default())
            .await
            .unwrap();
        assert_eq!(
            exact, confirmed,
            "exact retry cannot append or duplicate retained journal data"
        );
    });
}

#[test]
fn terminal_only_claim_can_confirm_and_load_journal_without_execution_authority() {
    block_on(async {
        let fixture = Fixture::new();
        let store = fixture.store();
        let first = store.claim(fixture.request(&id(), "original", None)).await.unwrap();
        let second = store
            .claim(fixture.request(&id(), "recovery", Some(first.epoch())))
            .await
            .unwrap();
        let terminal_request = fixture.request(&id(), "terminal-repair", Some(second.epoch()));
        assert_eq!(
            store.claim(terminal_request.clone()).await,
            Err(HandoffError::RecoveryExhausted)
        );
        let terminal = store.claim_terminal(terminal_request).await.unwrap();
        assert!(!terminal.can_execute());
        assert_eq!(store.check(&terminal), Err(HandoffError::RecoveryExhausted));
        assert_eq!(store.check_journal(&terminal), Ok(()));
        assert_eq!(store.confirm_claim(&terminal, ClaimAccess::Journal).await, Ok(()));
        assert_eq!(
            store.confirm_claim(&terminal, ClaimAccess::Execution).await,
            Err(HandoffError::RecoveryExhausted)
        );
        let journal = store
            .load_claimed(&terminal, ClaimAccess::Journal, LoadBounds::default())
            .await
            .unwrap();
        assert_eq!(journal.cursor.epoch, terminal.epoch());
        assert_eq!(
            store
                .load_claimed(&terminal, ClaimAccess::Execution, LoadBounds::default())
                .await,
            Err(HandoffError::RecoveryExhausted)
        );
    });
}

#[test]
fn claim_deadline_caps_real_lock_wait_before_the_longer_host_budget() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let mut request = fixture.request(&id(), "short-deadline", None);
    request.deadline = trogonai_harness_types::UnixMillis::new(1_100);
    let claim = block_on(store.claim(request)).unwrap();
    assert_eq!(store.check(&claim), Ok(()));
    let held = fixture.hold(&id());
    let invoked = Instant::now();
    let waiting = fixture.waiter(claim.clone(), Operation::Confirm(ClaimAccess::Execution));
    waiting.require_real_contention();
    let contention_acknowledged = Instant::now();
    let release_not_before = Instant::now();
    let outcome = waiting.finish();
    let completed = Instant::now();
    println!(
        "claim wait phases: contention_ack_ns={} release_not_before_ns={} completed_ns={}",
        contention_acknowledged.duration_since(invoked).as_nanos(),
        release_not_before.duration_since(invoked).as_nanos(),
        completed.duration_since(invoked).as_nanos()
    );
    assert_eq!(outcome, Err(HandoffError::Storage(JournalStoreError::Unavailable)));
    assert!(
        completed.duration_since(invoked) < Duration::from_secs(1),
        "100ms claim remainder must bound a real held-lock wait before the configured2s host budget; full elapsed {:?}",
        completed.duration_since(invoked)
    );
    drop(held);
    assert_eq!(fixture.store().check(&claim), Ok(()));
}

#[test]
fn acquired_claim_refuses_prelock_clock_rollback_and_durably_retains_the_sampled_floor() {
    let fixture = Fixture::new();
    let claim = current(&fixture);
    let held = fixture.hold(&id());
    fixture.clock.set(1_400);
    let waiting = fixture.waiter(claim.clone(), Operation::Confirm(ClaimAccess::Execution));
    waiting.require_real_contention();
    drop(held);
    fixture.clock.set(1_200);
    assert_eq!(waiting.finish(), Err(HandoffError::Deadline));
    fixture.clock.set(1_300);
    assert_eq!(
        fixture.store().check(&claim),
        Err(HandoffError::Deadline),
        "a pre-lock1400 observation must remain durable after rejecting acquired-clock1200"
    );
}

#[test]
fn awaited_claim_accepts_another_handle_advancing_the_high_water_while_it_waits() {
    for operation in [
        Operation::Confirm(ClaimAccess::Execution),
        Operation::Load(ClaimAccess::Journal, LoadBounds::default()),
    ] {
        let fixture = Fixture::new();
        let claim = current(&fixture);
        let held = fixture.hold(&id());
        let waiting = fixture.waiter(claim.clone(), operation);
        waiting.require_real_contention();
        drop(held);
        fixture.clock.set(1_400);
        block_on(fixture.store().confirm_claim(&claim, ClaimAccess::Execution))
            .expect("independent current handle durably advances authority high-water");
        let expected = block_on(fixture.store().load(&id(), LoadBounds::default())).unwrap();
        assert_eq!(
            waiting.finish(),
            Ok(match operation {
                Operation::Confirm(_) => Reply::Confirmed,
                Operation::Load(_, _) => Reply::Loaded(expected),
            })
        );
        assert_eq!(fixture.store().check(&claim), Ok(()));
    }
}

#[test]
fn awaited_claim_rejects_a_live_clock_below_another_handles_durable_high_water() {
    for operation in [
        Operation::Confirm(ClaimAccess::Execution),
        Operation::Load(ClaimAccess::Journal, LoadBounds::default()),
    ] {
        let fixture = Fixture::new();
        let claim = current(&fixture);
        assert_eq!(fixture.clock.millis(), 1_000);
        let held = fixture.hold(&id());
        let waiting = fixture.waiter(claim.clone(), operation);
        waiting.require_real_contention();
        drop(held);
        fixture.clock.set(1_400);
        block_on(fixture.store().confirm_claim(&claim, ClaimAccess::Execution))
            .expect("separate handle persists 1400 while the waiter stays paused");
        fixture.clock.set(1_200);
        assert_eq!(waiting.finish(), Err(HandoffError::Deadline));
        fixture.clock.set(1_300);
        assert_eq!(
            fixture.store().check(&claim),
            Err(HandoffError::Deadline),
            "durable high water 1400 must not roll back to a slower live clock"
        );
        fixture.clock.set(1_400);
        assert_eq!(fixture.store().check(&claim), Ok(()));
    }
}

#[test]
fn awaited_claim_revalidates_after_a_delayed_native_lock_retry() {
    waiting_revalidation(
        |fixture, claim| {
            let successor = block_on(fixture.store().claim(fixture.request(
                &id(),
                "delayed-successor",
                Some(claim.epoch()),
            )))
            .unwrap();
            assert_ne!(successor.epoch(), claim.epoch());
            let delayed = std::time::Instant::now();
            std::thread::sleep(std::time::Duration::from_millis(600));
            assert!(delayed.elapsed() >= std::time::Duration::from_millis(600));
        },
        HandoffError::Fenced,
    );
}

#[test]
fn a_delayed_native_lock_retry_still_refuses_a_lock_that_remains_held() {
    let fixture = Fixture::new();
    let mut request = fixture.request(&id(), "delayed-held-lock", None);
    request.deadline = trogonai_harness_types::UnixMillis::new(1_500);
    let claim = block_on(fixture.store().claim(request)).unwrap();
    let held = fixture.hold(&id());
    let waiting = fixture.waiter(claim.clone(), Operation::Confirm(ClaimAccess::Execution));
    waiting.require_real_contention();
    let delayed = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert!(delayed.elapsed() >= std::time::Duration::from_millis(600));
    assert_eq!(
        waiting.finish(),
        Err(HandoffError::Storage(JournalStoreError::Unavailable))
    );
    drop(held);
    assert_eq!(fixture.store().check(&claim), Ok(()));
}
