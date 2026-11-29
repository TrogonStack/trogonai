//! Worker claim cases every [`HandoffStore`] implementation must pass.
//!
//! A store's own test file implements [`Fixture`] and invokes
//! [`claim_cases!`](crate::claim_cases) to declare one test per case. Each
//! [`Fixture::store`] call may open an independent handle, as a restarted
//! host would, and every handle must see the others' acknowledged writes.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_types::UnixMillis;

use crate::handoff::{
    ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, RecoveryTarget, Settlement, WorkerClaim, WorkerId,
};
use crate::journal::{JournalCursor, JournalEpoch, JournalId, JournalStoreError, LoadBounds};
use crate::memory::FixedClock;

/// A store under test and the host clock its claims are checked against.
pub trait Fixture {
    /// A handle on the store under test.
    fn store(&self) -> Arc<dyn HandoffStore>;
    /// The host authority clock the store reads, starting at the Unix epoch.
    fn clock(&self) -> Arc<FixedClock>;
}

fn id() -> JournalId {
    JournalId::new("claimed-session").unwrap()
}

fn request(worker: &str, predecessor: Option<JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: id(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(1_000),
        recovery_limit: RecoveryLimit::new(2).unwrap(),
    }
}

fn limited(worker: &str, predecessor: Option<JournalEpoch>, limit: usize) -> ClaimRequest {
    ClaimRequest {
        recovery_limit: RecoveryLimit::new(limit).unwrap(),
        ..request(worker, predecessor)
    }
}

async fn cursor(store: &dyn HandoffStore) -> JournalCursor {
    store.load(&id(), LoadBounds::default()).await.unwrap().cursor
}

fn targets() -> (RecoveryTarget, RecoveryTarget) {
    (
        RecoveryTarget {
            turn_id: NonZeroU64::MIN,
            input: Some(JournalId::new("original input").unwrap()),
        },
        RecoveryTarget {
            turn_id: NonZeroU64::new(2).unwrap(),
            input: Some(JournalId::new("next input").unwrap()),
        },
    )
}

pub fn successor_atomically_fences_predecessor_writes(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let first = store.claim(request("first", None)).await.unwrap();
        let before = cursor(store.as_ref()).await;
        let successor = fixture
            .store()
            .claim(request("second", Some(first.epoch())))
            .await
            .unwrap();
        assert_eq!(store.check(&first), Err(HandoffError::Fenced));
        assert_eq!(
            store.append_claimed(&first, before, b"stale").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            store.checkpoint_claimed(&first, before, b"stale").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            store.append(&id(), before, b"stale").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(store.check(&successor), Ok(()));
        store.revoked(&first).await;
        assert!(
            store
                .load(&id(), LoadBounds::default())
                .await
                .unwrap()
                .events
                .is_empty()
        );
    });
}

pub fn claims_compare_their_predecessor_exactly(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let first = store.claim(request("first", None)).await.unwrap();
        assert_eq!(first.epoch().get(), 2);
        assert_eq!(store.claim(request("other", None)).await, Err(HandoffError::Fenced));
        let stale = JournalEpoch::new(NonZeroU64::MIN);
        assert_eq!(
            store.claim(request("other", Some(stale))).await,
            Err(HandoffError::Fenced)
        );
        assert_eq!(fixture.store().claim(request("first", None)).await.unwrap(), first);
        assert_eq!(store.check(&first), Ok(()));
    });
}

pub fn forged_claim_with_the_same_epoch_cannot_write_or_settle(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let actual = store.claim(request("actual", None)).await.unwrap();
        let forged = WorkerClaim::confirmed(request("forged", None), actual.epoch());
        let cursor = cursor(store.as_ref()).await;
        assert_eq!(store.check(&forged), Err(HandoffError::Fenced));
        assert_eq!(
            store.append_claimed(&forged, cursor, b"forged").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            store.settle(&forged, Settlement::Failed).await,
            Err(HandoffError::Fenced)
        );
        assert_eq!(store.settlement(&forged).await.unwrap(), None);
        assert_eq!(store.bound_recovery_target(&forged).await, Err(HandoffError::Fenced));
        assert_eq!(store.check(&actual), Ok(()));
    });
}

pub fn the_deadline_fences_claimed_writes_but_admits_queued_input(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let claim = store.claim(request("first", None)).await.unwrap();
        let cursor = cursor(store.as_ref()).await;
        let appended = store.append_claimed(&claim, cursor, b"in time").await.unwrap();
        fixture.clock().advance(Duration::from_millis(1_000));
        assert_eq!(store.check(&claim), Err(HandoffError::Deadline));
        assert_eq!(
            store.append_claimed(&claim, appended, b"late").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            store.checkpoint_claimed(&claim, appended, b"late").await,
            Err(JournalStoreError::Fenced)
        );
        let admitted = store.append(&id(), appended, b"queued input").await.unwrap();
        let reopened = fixture.store().load(&id(), LoadBounds::default()).await.unwrap();
        assert_eq!(reopened.cursor, admitted);
        assert_eq!(reopened.events, [b"in time".to_vec(), b"queued input".to_vec()]);
        assert_eq!(
            store.settle(&claim, Settlement::Completed).await,
            Err(HandoffError::Deadline)
        );
        store.settle(&claim, Settlement::Cutoff).await.unwrap();
    });
}

pub fn an_interrupted_turn_budget_survives_appends_checkpoints_and_larger_limits(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let first = store.claim(limited("first", None, 1)).await.unwrap();
        store.settle(&first, Settlement::Cutoff).await.unwrap();
        let cursor = cursor(store.as_ref()).await;
        let cursor = store.append(&id(), cursor, b"another queued input").await.unwrap();
        store.checkpoint(&id(), cursor, b"unchanged open turn").await.unwrap();
        let second = fixture
            .store()
            .claim(limited("second", Some(first.epoch()), 64))
            .await
            .unwrap();
        store.settle(&second, Settlement::EngineStopped).await.unwrap();
        assert_eq!(
            store.claim(request("third", Some(second.epoch()))).await,
            Err(HandoffError::RecoveryExhausted)
        );
    });
}

pub fn a_completed_turn_resets_the_recovery_budget(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let first = store.claim(limited("first", None, 1)).await.unwrap();
        let second = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        store.settle(&second, Settlement::Completed).await.unwrap();
        let third = store.claim(request("third", Some(second.epoch()))).await.unwrap();
        let fourth = store.claim(request("fourth", Some(third.epoch()))).await.unwrap();
        assert_eq!(store.check(&fourth), Ok(()));
    });
}

pub fn a_settlement_receipt_stays_readable_after_takeover(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let first = store.claim(request("first", None)).await.unwrap();
        store.settle(&first, Settlement::Failed).await.unwrap();
        store.revoked(&first).await;
        let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        let reopened = fixture.store();
        assert_eq!(reopened.settlement(&first).await.unwrap(), Some(Settlement::Failed));
        assert_eq!(reopened.settle(&first, Settlement::Failed).await, Ok(()));
        assert_eq!(
            reopened.settle(&first, Settlement::Completed).await,
            Err(HandoffError::Invalid)
        );
        assert_eq!(reopened.settlement(&successor).await.unwrap(), None);
        assert_eq!(reopened.check(&successor), Ok(()));
    });
}

pub fn an_exhausted_terminal_claim_cannot_execute_and_its_cleanup_allows_later_work(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        assert_eq!(
            store.claim_terminal(request("early", None)).await,
            Err(HandoffError::Invalid)
        );
        let first = store.claim(limited("first", None, 1)).await.unwrap();
        store.settle(&first, Settlement::Cutoff).await.unwrap();
        let second = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        store.settle(&second, Settlement::EngineStopped).await.unwrap();
        let exhausted = request("terminal", Some(second.epoch()));
        assert_eq!(
            store.claim(exhausted.clone()).await,
            Err(HandoffError::RecoveryExhausted)
        );
        let terminal = store.claim_terminal(exhausted.clone()).await.unwrap();
        assert!(!terminal.can_execute());
        assert_eq!(store.check(&terminal), Err(HandoffError::RecoveryExhausted));
        assert_eq!(store.check_journal(&terminal), Ok(()));
        assert_eq!(fixture.store().claim_terminal(exhausted).await.unwrap(), terminal);
        let forged = WorkerClaim::confirmed(request("terminal", Some(second.epoch())), terminal.epoch());
        assert_eq!(store.check(&forged), Err(HandoffError::Fenced));
        let cursor = cursor(store.as_ref()).await;
        store
            .append_claimed(&terminal, cursor, b"native terminal repair")
            .await
            .unwrap();
        assert_eq!(
            store.settle(&terminal, Settlement::Completed).await,
            Err(HandoffError::Invalid)
        );
        store.settle(&terminal, Settlement::Failed).await.unwrap();
        let next = store.claim(request("next turn", Some(terminal.epoch()))).await.unwrap();
        assert!(next.can_execute());
        assert_eq!(store.check(&next), Ok(()));
        assert_eq!(store.settlement(&terminal).await.unwrap(), Some(Settlement::Failed));
    });
}

pub fn repeated_terminal_repairs_halt_authority_and_keep_queued_input(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let first = store.claim(limited("first", None, 1)).await.unwrap();
        let second = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        let terminal = store
            .claim_terminal(request("repair one", Some(second.epoch())))
            .await
            .unwrap();
        let terminal = fixture
            .store()
            .claim_terminal(request("repair two", Some(terminal.epoch())))
            .await
            .unwrap();
        let before = cursor(store.as_ref()).await;
        assert_eq!(
            store
                .claim_terminal(request("repair three", Some(terminal.epoch())))
                .await,
            Err(HandoffError::RecoveryExhausted)
        );
        assert_eq!(store.check_journal(&terminal), Err(HandoffError::RecoveryExhausted));
        assert_eq!(
            store.append_claimed(&terminal, before, b"stale repair").await,
            Err(JournalStoreError::Fenced)
        );
        let reopened = fixture.store();
        assert_eq!(
            reopened.claim(request("new worker", Some(terminal.epoch()))).await,
            Err(HandoffError::RecoveryExhausted)
        );
        assert_eq!(
            reopened
                .claim_terminal(request("new repair", Some(terminal.epoch())))
                .await,
            Err(HandoffError::RecoveryExhausted)
        );
        let after = cursor(reopened.as_ref()).await;
        assert!(after.epoch > before.epoch, "a halt fences the last repair");
        reopened.append(&id(), after, b"queued during halt").await.unwrap();
        assert_eq!(
            store.load(&id(), LoadBounds::default()).await.unwrap().events,
            [b"queued during halt".to_vec()]
        );
    });
}

pub fn an_expired_superseded_retry_returns_its_original_receipt_without_authority(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let original = request("first", None);
        let first = store.claim(original.clone()).await.unwrap();
        store.settle(&first, Settlement::Failed).await.unwrap();
        fixture.clock().advance(Duration::from_millis(1_000));
        let successor = ClaimRequest {
            deadline: UnixMillis::new(2_000),
            ..request("second", Some(first.epoch()))
        };
        let second = store.claim(successor).await.unwrap();
        let recovered = fixture.store().claim(original).await.unwrap();
        assert_eq!(recovered, first);
        assert_eq!(store.settlement(&recovered).await.unwrap(), Some(Settlement::Failed));
        assert_eq!(store.check(&recovered), Err(HandoffError::Fenced));
        assert_eq!(store.check(&second), Ok(()));
    });
}

pub fn an_exact_claim_retry_cannot_start_a_second_execution(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let first = store.claim(request("first", None)).await.unwrap();
        store.start(&first).await.unwrap();
        let retry = fixture.store().claim(request("first", None)).await.unwrap();
        assert_eq!(retry, first);
        assert_eq!(store.start(&retry).await, Err(HandoffError::AlreadyRunning));
        let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        assert_eq!(store.start(&first).await, Err(HandoffError::Fenced));
        store.start(&successor).await.unwrap();
    });
}

pub fn a_repair_target_binds_once_and_stays_readable_after_takeover(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let (original, next) = targets();
        let first = store.claim(request("first", None)).await.unwrap();
        assert_eq!(store.bound_recovery_target(&first).await.unwrap(), None);
        assert_eq!(store.recovery_target(&first, original.clone()).await.unwrap(), original);
        assert_eq!(
            fixture.store().recovery_target(&first, next.clone()).await.unwrap(),
            original,
            "a retry cannot redirect cleanup"
        );
        store.settle(&first, Settlement::Failed).await.unwrap();
        let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        assert_eq!(store.recovery_target(&first, next.clone()).await.unwrap(), original);
        assert_eq!(store.bound_recovery_target(&first).await.unwrap(), Some(original));
        assert_eq!(store.bound_recovery_target(&successor).await.unwrap(), None);
        assert_eq!(store.recovery_target(&successor, next.clone()).await.unwrap(), next);
    });
}

pub fn a_successor_inherits_an_unsettled_repair_target(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let (original, next) = targets();
        let first = store.claim(request("first", None)).await.unwrap();
        store.recovery_target(&first, original.clone()).await.unwrap();
        let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        assert_eq!(
            store.bound_recovery_target(&successor).await.unwrap(),
            Some(original.clone())
        );
        assert_eq!(store.check(&successor), Err(HandoffError::RecoveryRequired));
        assert_eq!(store.start(&successor).await, Err(HandoffError::RecoveryRequired));
        assert_eq!(store.check_journal(&successor), Ok(()));
        assert_eq!(store.recovery_target(&successor, next).await.unwrap(), original);
        assert_eq!(
            store.settle(&successor, Settlement::Completed).await,
            Err(HandoffError::Invalid)
        );
        store.settle(&successor, Settlement::Failed).await.unwrap();
        let next_turn = store.claim(request("third", Some(successor.epoch()))).await.unwrap();
        assert_eq!(store.bound_recovery_target(&next_turn).await.unwrap(), None);
    });
}

/// Declares one test per case for `$fixture`, a fresh [`Fixture`] per test.
#[macro_export]
macro_rules! claim_cases {
    ($fixture:expr) => {
        $crate::claim_cases!(@cases $fixture;
            successor_atomically_fences_predecessor_writes,
            claims_compare_their_predecessor_exactly,
            forged_claim_with_the_same_epoch_cannot_write_or_settle,
            the_deadline_fences_claimed_writes_but_admits_queued_input,
            an_interrupted_turn_budget_survives_appends_checkpoints_and_larger_limits,
            a_completed_turn_resets_the_recovery_budget,
            a_settlement_receipt_stays_readable_after_takeover,
            an_exhausted_terminal_claim_cannot_execute_and_its_cleanup_allows_later_work,
            repeated_terminal_repairs_halt_authority_and_keep_queued_input,
            an_expired_superseded_retry_returns_its_original_receipt_without_authority,
            an_exact_claim_retry_cannot_start_a_second_execution,
            a_repair_target_binds_once_and_stays_readable_after_takeover,
            a_successor_inherits_an_unsettled_repair_target,
        );
    };
    (@cases $fixture:expr; $($case:ident,)+) => {
        $(
            #[test]
            fn $case() {
                $crate::test_support::claims::$case($fixture);
            }
        )+
    };
}
