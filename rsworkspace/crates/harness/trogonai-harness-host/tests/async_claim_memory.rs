//! Explicit memory support for awaited authority, separate from legacy defaults.

#![allow(clippy::expect_used, clippy::unwrap_used)]
#![cfg(feature = "memory")]

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use futures_executor::block_on;
use trogonai_harness_host::Clock;
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, RecoveryTarget, Settlement, WorkerClaim,
    WorkerId,
};
use trogonai_harness_host::journal::{
    JournalEpoch, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_host::scope_lifecycle::{
    ScopeAdmin, ScopeChange, ScopeChangeId, ScopeDisposition, ScopeGeneration,
};
use trogonai_harness_types::UnixMillis;

struct TestClock {
    millis: AtomicU64,
    started: Instant,
}
impl TestClock {
    fn set(&self, value: u64) {
        self.millis.store(value, Ordering::SeqCst);
    }
}
impl Clock for TestClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(self.millis.load(Ordering::SeqCst))
    }
    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}
struct Fixture {
    store: MemoryJournalStore,
    clock: Arc<TestClock>,
}
impl Fixture {
    fn new() -> Self {
        let clock = Arc::new(TestClock {
            millis: AtomicU64::new(1_000),
            started: Instant::now(),
        });
        Self {
            store: MemoryJournalStore::with_clock(clock.clone()),
            clock,
        }
    }
    fn request(&self, id: &JournalId, worker: &str, predecessor: Option<JournalEpoch>) -> ClaimRequest {
        ClaimRequest {
            journal_id: id.clone(),
            worker: WorkerId::new(worker).unwrap(),
            predecessor,
            deadline: UnixMillis::new(30_000),
            recovery_limit: RecoveryLimit::new(1).unwrap(),
        }
    }
    async fn claim(&self) -> WorkerClaim {
        self.store.claim(self.request(&id(), "original", None)).await.unwrap()
    }
}
fn id() -> JournalId {
    JournalId::new("awaited-memory").unwrap()
}
async fn refused(store: &MemoryJournalStore, claim: &WorkerClaim, expected: HandoffError) {
    for access in [ClaimAccess::Execution, ClaimAccess::Journal] {
        assert_eq!(store.confirm_claim(claim, access).await, Err(expected));
        assert_eq!(
            store.load_claimed(claim, access, LoadBounds::default()).await,
            Err(expected)
        );
    }
}
async fn exact(store: &MemoryJournalStore, claim: &WorkerClaim) -> JournalLoad {
    store
        .load_claimed(claim, ClaimAccess::Journal, LoadBounds::default())
        .await
        .expect("explicit memory claimed-read capability")
}

#[test]
fn explicit_memory_confirmation_accepts_each_current_access_mode_without_minting_a_claim() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture.claim().await;
        let prefix = fixture.store.load(&id(), LoadBounds::default()).await.unwrap();
        for access in [ClaimAccess::Execution, ClaimAccess::Journal] {
            fixture
                .store
                .confirm_claim(&claim, access)
                .await
                .expect("explicit memory confirmation capability");
        }
        assert_eq!(fixture.store.check(&claim), Ok(()));
        assert_eq!(fixture.store.load(&id(), LoadBounds::default()).await.unwrap(), prefix);
    });
}

#[test]
fn explicit_memory_claimed_read_returns_complete_snapshot_tail_and_exact_epoch() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture.claim().await;
        let empty = fixture.store.load(&id(), LoadBounds::default()).await.unwrap();
        let first = fixture
            .store
            .append_claimed(&claim, empty.cursor, b"head")
            .await
            .unwrap();
        fixture
            .store
            .checkpoint_claimed(&claim, first, b"snapshot")
            .await
            .unwrap();
        let tail = fixture.store.append_claimed(&claim, first, b"tail").await.unwrap();
        for access in [ClaimAccess::Execution, ClaimAccess::Journal] {
            let loaded = fixture
                .store
                .load_claimed(&claim, access, LoadBounds::default())
                .await
                .expect("explicit memory claimed prefix");
            assert_eq!(loaded.cursor, tail);
            assert_eq!(loaded.cursor.epoch, claim.epoch());
            assert_eq!(loaded.snapshot.as_deref(), Some(b"snapshot".as_slice()));
            assert_eq!(loaded.events, vec![b"tail".to_vec()]);
        }
    });
}

#[test]
fn memory_claimed_read_refuses_oversize_bytes_and_events_without_returning_a_truncated_prefix() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture.claim().await;
        let empty = fixture.store.load(&id(), LoadBounds::default()).await.unwrap();
        let first = fixture
            .store
            .append_claimed(&claim, empty.cursor, b"alpha")
            .await
            .unwrap();
        let tail = fixture.store.append_claimed(&claim, first, b"beta").await.unwrap();
        for bounds in [LoadBounds::new(8, 2).unwrap(), LoadBounds::new(9, 1).unwrap()] {
            assert_eq!(
                fixture.store.load_claimed(&claim, ClaimAccess::Journal, bounds).await,
                Err(HandoffError::Storage(JournalStoreError::TooLarge))
            );
        }
        let loaded = fixture
            .store
            .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::new(9, 2).unwrap())
            .await
            .unwrap();
        assert_eq!(loaded.cursor, tail);
        assert_eq!(loaded.events, vec![b"alpha".to_vec(), b"beta".to_vec()]);
        fixture
            .store
            .checkpoint_claimed(&claim, tail, b"snapshot")
            .await
            .unwrap();
        fixture.store.append_claimed(&claim, tail, b"x").await.unwrap();
        assert_eq!(
            fixture
                .store
                .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::new(8, 1).unwrap())
                .await,
            Err(HandoffError::Storage(JournalStoreError::TooLarge))
        );
        assert_eq!(
            fixture
                .store
                .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::new(9, 1).unwrap())
                .await
                .unwrap()
                .events,
            vec![b"x".to_vec()]
        );
    });
}

#[test]
fn awaited_memory_capabilities_refuse_the_old_claim_after_takeover_and_do_not_make_a_read_a_permit() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture.claim().await;
        let prefix = exact(&fixture.store, &claim).await;
        let successor = fixture
            .store
            .claim(fixture.request(&id(), "successor", Some(claim.epoch())))
            .await
            .unwrap();
        assert_ne!(successor.epoch(), claim.epoch());
        refused(&fixture.store, &claim, HandoffError::Fenced).await;
        assert_eq!(
            fixture
                .store
                .append_claimed(&claim, prefix.cursor, b"stale effect")
                .await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            fixture.store.load(&id(), LoadBounds::default()).await.unwrap().events,
            prefix.events
        );
    });
}

#[test]
fn awaited_memory_capabilities_refuse_settled_claims_while_retaining_their_prefix() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture.claim().await;
        fixture.store.settle(&claim, Settlement::Completed).await.unwrap();
        assert_eq!(fixture.store.check(&claim), Err(HandoffError::Fenced));
        refused(&fixture.store, &claim, HandoffError::Fenced).await;
        assert_eq!(fixture.store.settlement(&claim).await, Ok(Some(Settlement::Completed)));
    });
}

#[test]
fn awaited_memory_capabilities_refuse_old_generation_after_scope_stop_and_resume() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture.claim().await;
        let admin = ScopeAdmin::new(Arc::new(fixture.store.clone()), id());
        admin
            .change(ScopeChange {
                id: ScopeChangeId::new("stop").unwrap(),
                expected: ScopeGeneration::initial(),
                disposition: ScopeDisposition::Stopped,
            })
            .await
            .unwrap();
        admin
            .change(ScopeChange {
                id: ScopeChangeId::new("resume").unwrap(),
                expected: ScopeGeneration::new(2).unwrap(),
                disposition: ScopeDisposition::Active,
            })
            .await
            .unwrap();
        assert_eq!(fixture.store.check(&claim), Err(HandoffError::Fenced));
        refused(&fixture.store, &claim, HandoffError::Fenced).await;
    });
}

#[test]
fn awaited_memory_capabilities_retain_successful_clock_high_water_across_store_clones() {
    block_on(async {
        for load in [false, true] {
            let fixture = Fixture::new();
            let claim = fixture.claim().await;
            fixture.clock.set(1_400);
            if load {
                exact(&fixture.store, &claim).await;
            } else {
                fixture
                    .store
                    .confirm_claim(&claim, ClaimAccess::Execution)
                    .await
                    .expect("memory authority confirmation");
            }
            fixture.clock.set(1_200);
            assert_eq!(fixture.store.clone().check(&claim), Err(HandoffError::Deadline));
        }
    });
}

#[test]
fn awaited_memory_capabilities_retain_observed_expiry_and_refuse_clock_rollback() {
    block_on(async {
        for load in [false, true] {
            let fixture = Fixture::new();
            let mut request = fixture.request(&id(), "expiring", None);
            request.deadline = UnixMillis::new(1_500);
            let claim = fixture.store.claim(request).await.unwrap();
            fixture.clock.set(2_000);
            if load {
                assert_eq!(
                    fixture
                        .store
                        .load_claimed(&claim, ClaimAccess::Journal, LoadBounds::default())
                        .await,
                    Err(HandoffError::Deadline)
                );
            } else {
                assert_eq!(
                    fixture.store.confirm_claim(&claim, ClaimAccess::Execution).await,
                    Err(HandoffError::Deadline)
                );
            }
            fixture.clock.set(1_200);
            assert_eq!(fixture.store.clone().check(&claim), Err(HandoffError::Deadline));
        }
    });
}

#[test]
fn awaited_memory_capabilities_refuse_changed_invocation_and_wrong_journal_receipts() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture.claim().await;
        let forged = WorkerClaim::confirmed(fixture.request(&id(), "forged", None), claim.epoch());
        assert_eq!(fixture.store.check(&forged), Err(HandoffError::Fenced));
        refused(&fixture.store, &forged, HandoffError::Fenced).await;
        let foreign = JournalId::new("foreign-memory-journal").unwrap();
        let other = fixture
            .store
            .claim(fixture.request(&foreign, "other", None))
            .await
            .unwrap();
        let wrong = WorkerClaim::confirmed(fixture.request(&foreign, "original", None), other.epoch());
        assert_eq!(fixture.store.check(&wrong), Err(HandoffError::Fenced));
        refused(&fixture.store, &wrong, HandoffError::Fenced).await;
    });
}

#[test]
fn bound_repair_target_allows_memory_journal_access_but_refuses_execution() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture.claim().await;
        fixture
            .store
            .recovery_target(
                &claim,
                RecoveryTarget {
                    turn_id: NonZeroU64::MIN,
                    input: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(fixture.store.check(&claim), Err(HandoffError::RecoveryRequired));
        assert_eq!(fixture.store.check_journal(&claim), Ok(()));
        assert_eq!(
            fixture.store.confirm_claim(&claim, ClaimAccess::Execution).await,
            Err(HandoffError::RecoveryRequired)
        );
        assert_eq!(
            fixture
                .store
                .load_claimed(&claim, ClaimAccess::Execution, LoadBounds::default())
                .await,
            Err(HandoffError::RecoveryRequired)
        );
        assert_eq!(fixture.store.confirm_claim(&claim, ClaimAccess::Journal).await, Ok(()));
        exact(&fixture.store, &claim).await;
    });
}

#[test]
fn memory_terminal_only_receipt_remains_journal_only_for_both_async_capabilities() {
    block_on(async {
        let fixture = Fixture::new();
        let first = fixture.claim().await;
        fixture.store.settle(&first, Settlement::Cutoff).await.unwrap();
        let second = fixture
            .store
            .claim(fixture.request(&id(), "recovery", Some(first.epoch())))
            .await
            .unwrap();
        fixture.store.settle(&second, Settlement::EngineStopped).await.unwrap();
        let request = fixture.request(&id(), "terminal", Some(second.epoch()));
        assert_eq!(
            fixture.store.claim(request.clone()).await,
            Err(HandoffError::RecoveryExhausted)
        );
        let terminal = fixture.store.claim_terminal(request).await.unwrap();
        assert_eq!(fixture.store.check_journal(&terminal), Ok(()));
        assert_eq!(fixture.store.check(&terminal), Err(HandoffError::RecoveryExhausted));
        fixture
            .store
            .confirm_claim(&terminal, ClaimAccess::Journal)
            .await
            .expect("memory terminal journal confirmation");
        assert_eq!(exact(&fixture.store, &terminal).await.cursor.epoch, terminal.epoch());
        assert_eq!(
            fixture.store.confirm_claim(&terminal, ClaimAccess::Execution).await,
            Err(HandoffError::RecoveryExhausted)
        );
        assert_eq!(
            fixture
                .store
                .load_claimed(&terminal, ClaimAccess::Execution, LoadBounds::default())
                .await,
            Err(HandoffError::RecoveryExhausted)
        );
    });
}

#[test]
fn uncertain_memory_append_is_read_back_once_without_replaying_or_changing_its_prefix() {
    block_on(async {
        let fixture = Fixture::new();
        let claim = fixture.claim().await;
        let before = fixture.store.load(&id(), LoadBounds::default()).await.unwrap();
        fixture.store.fail_next_append_after_write();
        assert_eq!(
            fixture
                .store
                .append(&id(), before.cursor, b"uncertain retained input")
                .await,
            Err(JournalStoreError::Unavailable)
        );
        let confirmed = exact(&fixture.store, &claim).await;
        assert_eq!(confirmed.cursor, before.cursor.successor().unwrap());
        assert_eq!(confirmed.events, vec![b"uncertain retained input".to_vec()]);
        assert_eq!(exact(&fixture.store, &claim).await, confirmed);
    });
}
