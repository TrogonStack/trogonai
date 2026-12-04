use std::future::Future;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use futures_executor::block_on;
use futures_util::task::noop_waker;
use std::num::NonZeroU64;

use super::*;
use crate::handoff::{RecoveryLimit, WorkerAdmissionMetadata, WorkerId, worker_admission_fingerprint};
use crate::memory::FixedClock;

fn request(worker: &str, predecessor: Option<JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: JournalId::new("session").unwrap(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(1_000),
        recovery_limit: RecoveryLimit::new(2).unwrap(),
    }
}

#[test]
fn successor_atomically_fences_predecessor_writes_before_announcement() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let first = store.claim(request("first", None)).await.unwrap();
        let before = store.load(first.journal_id(), LoadBounds::default()).await.unwrap();
        let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        assert_eq!(store.check(&first), Err(HandoffError::Fenced));
        assert_eq!(
            store.append_claimed(&first, before.cursor, b"stale").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            store.checkpoint_claimed(&first, before.cursor, b"stale").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            store.append(first.journal_id(), before.cursor, b"stale").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(store.check(&successor), Ok(()));
        assert!(
            store
                .load(first.journal_id(), LoadBounds::default())
                .await
                .unwrap()
                .events
                .is_empty()
        );
    });
}

#[test]
fn forged_claim_with_same_epoch_cannot_write_or_settle() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let actual = store.claim(request("actual", None)).await.unwrap();
        let forged = WorkerClaim::confirmed(request("forged", None), actual.epoch());
        let cursor = store
            .load(actual.journal_id(), LoadBounds::default())
            .await
            .unwrap()
            .cursor;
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
    });
}

#[test]
fn deadline_boundary_fences_claimed_writes_but_admits_outage_input() {
    block_on(async {
        let clock = FixedClock::new();
        let store = MemoryJournalStore::with_clock(Arc::new(clock.clone()));
        let claim = store.claim(request("first", None)).await.unwrap();
        let cursor = store
            .load(claim.journal_id(), LoadBounds::default())
            .await
            .unwrap()
            .cursor;
        clock.advance(Duration::from_millis(1_000));
        assert_eq!(store.check(&claim), Err(HandoffError::Deadline));
        assert_eq!(
            store.append_claimed(&claim, cursor, b"late").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            store.checkpoint_claimed(&claim, cursor, b"late").await,
            Err(JournalStoreError::Fenced)
        );
        let admitted = store.append(claim.journal_id(), cursor, b"queued input").await.unwrap();
        let reopened = store
            .clone()
            .load(claim.journal_id(), LoadBounds::default())
            .await
            .unwrap();
        assert_eq!(reopened.cursor, admitted);
        assert_eq!(reopened.events, vec![b"queued input".to_vec()]);
        assert_eq!(
            store.settle(&claim, Settlement::Completed).await,
            Err(HandoffError::Deadline)
        );
        store.settle(&claim, Settlement::Cutoff).await.unwrap();
    });
}

#[test]
fn uncertain_claim_ack_retries_the_original_epoch_without_authorizing_a_different_worker() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let wanted = request("first", None);
        store.fail_next_claim_after_write();
        assert_eq!(
            store.claim(wanted.clone()).await,
            Err(HandoffError::Storage(JournalStoreError::Unavailable))
        );
        assert_eq!(store.claim(request("other", None)).await, Err(HandoffError::Fenced));
        let confirmed = store.claim(wanted.clone()).await.unwrap();
        assert_eq!(store.claim(wanted).await.unwrap(), confirmed);
        assert_eq!(confirmed.epoch().get(), 2);
        assert_eq!(store.check(&confirmed), Ok(()));
    });
}

#[test]
fn claim_failure_before_write_preserves_the_predecessor() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let first = store.claim(request("first", None)).await.unwrap();
        store.fail_next_claim();
        assert_eq!(
            store.claim(request("second", Some(first.epoch()))).await,
            Err(HandoffError::Storage(JournalStoreError::Unavailable))
        );
        assert_eq!(store.check(&first), Ok(()));
    });
}

#[test]
fn successor_claim_wakes_a_waiter_without_waiting_for_deadline() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let first = store.claim(request("first", None)).await.unwrap();
        let mut waiter = Box::pin(store.revoked(&first));
        let waker = noop_waker();
        let mut context = Context::from_waker(&waker);
        assert_eq!(waiter.as_mut().poll(&mut context), Poll::Pending);
        store.claim(request("second", Some(first.epoch()))).await.unwrap();
        assert_eq!(waiter.as_mut().poll(&mut context), Poll::Ready(()));
    });
}

#[test]
fn interrupted_turn_budget_survives_queue_appends_checkpoint_and_larger_successor_limit() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let mut initial = request("first", None);
        initial.recovery_limit = RecoveryLimit::new(1).unwrap();
        let first = store.claim(initial).await.unwrap();
        store.settle(&first, Settlement::Cutoff).await.unwrap();
        let cursor = store
            .load(first.journal_id(), LoadBounds::default())
            .await
            .unwrap()
            .cursor;
        let cursor = store
            .append(first.journal_id(), cursor, b"another queued input")
            .await
            .unwrap();
        store
            .checkpoint(first.journal_id(), cursor, b"unchanged open turn")
            .await
            .unwrap();
        let mut next = request("second", Some(first.epoch()));
        next.recovery_limit = RecoveryLimit::new(64).unwrap();
        let second = store.clone().claim(next).await.unwrap();
        store.settle(&second, Settlement::EngineStopped).await.unwrap();
        assert_eq!(
            store.claim(request("third", Some(second.epoch()))).await,
            Err(HandoffError::RecoveryExhausted)
        );
    });
}

#[test]
fn completed_turn_resets_the_recovery_budget_for_the_next_turn() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let mut initial = request("first", None);
        initial.recovery_limit = RecoveryLimit::new(1).unwrap();
        let first = store.claim(initial).await.unwrap();
        let second = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        store.settle(&second, Settlement::Completed).await.unwrap();
        let third = store.claim(request("third", Some(second.epoch()))).await.unwrap();
        let fourth = store.claim(request("fourth", Some(third.epoch()))).await.unwrap();
        assert_eq!(store.check(&fourth), Ok(()));
    });
}

#[test]
fn failed_settlement_ack_retry_reads_a_receipt_after_takeover_without_a_stream() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let first = store.claim(request("first", None)).await.unwrap();
        store.fail_next_settlement_after_write();
        assert_eq!(
            store.settle(&first, Settlement::Failed).await,
            Err(HandoffError::Storage(JournalStoreError::Unavailable))
        );
        let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        assert_eq!(
            store.clone().settlement(&first).await.unwrap(),
            Some(Settlement::Failed)
        );
        assert_eq!(store.settle(&first, Settlement::Failed).await, Ok(()));
        assert_eq!(
            store.settle(&first, Settlement::Completed).await,
            Err(HandoffError::Invalid)
        );
        assert_eq!(store.settlement(&successor).await.unwrap(), None);
        assert_eq!(store.check(&successor), Ok(()));
    });
}

#[test]
fn exhausted_terminal_claim_cannot_execute_and_failure_cleanup_allows_later_work() {
    block_on(async {
        let store = MemoryJournalStore::default();
        assert_eq!(
            store.claim_terminal(request("early", None)).await,
            Err(HandoffError::Invalid)
        );
        let mut initial = request("first", None);
        initial.recovery_limit = RecoveryLimit::new(1).unwrap();
        let first = store.claim(initial).await.unwrap();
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
        assert_eq!(store.claim_terminal(exhausted).await.unwrap(), terminal);
        let forged_execution = WorkerClaim::confirmed(request("terminal", Some(second.epoch())), terminal.epoch());
        assert_eq!(store.check(&forged_execution), Err(HandoffError::Fenced));
        let cursor = store
            .load(terminal.journal_id(), LoadBounds::default())
            .await
            .unwrap()
            .cursor;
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

#[test]
fn repeated_terminal_repair_crashes_durably_halt_authority_and_retain_queued_input() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let mut initial = request("first", None);
        initial.recovery_limit = RecoveryLimit::new(1).unwrap();
        let first = store.claim(initial).await.unwrap();
        let second = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        let terminal = store
            .claim_terminal(request("repair one", Some(second.epoch())))
            .await
            .unwrap();
        let terminal = store
            .clone()
            .claim_terminal(request("repair two", Some(terminal.epoch())))
            .await
            .unwrap();
        assert!(!terminal.can_execute());
        let before = store
            .load(terminal.journal_id(), LoadBounds::default())
            .await
            .unwrap()
            .cursor;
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
        let reopened = store.clone();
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
        let after = reopened
            .load(terminal.journal_id(), LoadBounds::default())
            .await
            .unwrap()
            .cursor;
        assert!(after.epoch.get() > before.epoch.get());
        reopened
            .append(terminal.journal_id(), after, b"queued during halt")
            .await
            .unwrap();
        assert_eq!(
            store
                .load(terminal.journal_id(), LoadBounds::default())
                .await
                .unwrap()
                .events,
            vec![b"queued during halt".to_vec()]
        );
    });
}

#[test]
fn expired_superseded_failure_retry_returns_original_receipt_without_new_authority() {
    block_on(async {
        let clock = FixedClock::new();
        let store = MemoryJournalStore::with_clock(Arc::new(clock.clone()));
        let original = request("first", None);
        let first = store.claim(original.clone()).await.unwrap();
        store.settle(&first, Settlement::Failed).await.unwrap();
        clock.advance(Duration::from_millis(1_000));
        let mut successor = request("second", Some(first.epoch()));
        successor.deadline = UnixMillis::new(2_000);
        let second = store.claim(successor).await.unwrap();
        let recovered = store.claim(original).await.unwrap();
        assert_eq!(recovered, first);
        assert_eq!(store.settlement(&recovered).await.unwrap(), Some(Settlement::Failed));
        assert_eq!(store.check(&recovered), Err(HandoffError::Fenced));
        assert_eq!(store.check(&second), Ok(()));
    });
}

#[test]
fn exact_claim_retry_cannot_start_a_second_execution_in_the_same_epoch() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let request = request("first", None);
        let first = store.claim(request.clone()).await.unwrap();
        store.start(&first).await.unwrap();
        let retry = store.clone().claim(request).await.unwrap();
        assert_eq!(retry, first);
        assert_eq!(store.start(&retry).await, Err(HandoffError::AlreadyRunning));
    });
}

#[test]
fn uncertain_start_ack_forbids_execution_retry_until_a_successor_claims() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let first = store.claim(request("first", None)).await.unwrap();
        store.fail_next_start();
        assert_eq!(
            store.start(&first).await,
            Err(HandoffError::Storage(JournalStoreError::Unavailable))
        );
        store.fail_next_start_after_write();
        assert_eq!(
            store.start(&first).await,
            Err(HandoffError::Storage(JournalStoreError::Unavailable))
        );
        assert_eq!(store.clone().start(&first).await, Err(HandoffError::AlreadyRunning));
        let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        assert_eq!(store.start(&first).await, Err(HandoffError::Fenced));
        store.start(&successor).await.unwrap();
    });
}

#[test]
fn repair_target_ack_loss_cannot_redirect_cleanup_to_the_next_input_after_takeover() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let first = store.claim(request("first", None)).await.unwrap();
        let original = RecoveryTarget {
            turn_id: NonZeroU64::MIN,
            input: Some(JournalId::new("original input").unwrap()),
        };
        let proposed_next = RecoveryTarget {
            turn_id: NonZeroU64::new(2).unwrap(),
            input: Some(JournalId::new("next input").unwrap()),
        };
        assert_eq!(store.bound_recovery_target(&first).await.unwrap(), None);
        store.fail_next_recovery_target_after_write();
        assert_eq!(
            store.recovery_target(&first, original.clone()).await,
            Err(HandoffError::Storage(JournalStoreError::Unavailable))
        );
        assert_eq!(
            store
                .clone()
                .recovery_target(&first, proposed_next.clone())
                .await
                .unwrap(),
            original
        );
        store.settle(&first, Settlement::Failed).await.unwrap();
        let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        assert_eq!(
            store.recovery_target(&first, proposed_next.clone()).await.unwrap(),
            original
        );
        assert_eq!(
            store.bound_recovery_target(&first).await.unwrap(),
            Some(original.clone())
        );
        assert_eq!(store.bound_recovery_target(&successor).await.unwrap(), None);
        assert_eq!(
            store.recovery_target(&successor, proposed_next.clone()).await.unwrap(),
            proposed_next
        );
    });
}

#[test]
fn successor_inherits_unsettled_repair_target_without_retargeting_the_next_prompt() {
    block_on(async {
        let store = MemoryJournalStore::default();
        let first = store.claim(request("first", None)).await.unwrap();
        let original = RecoveryTarget {
            turn_id: NonZeroU64::MIN,
            input: Some(JournalId::new("original input").unwrap()),
        };
        let proposed_next = RecoveryTarget {
            turn_id: NonZeroU64::new(2).unwrap(),
            input: Some(JournalId::new("next input").unwrap()),
        };
        store.recovery_target(&first, original.clone()).await.unwrap();
        let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        assert_eq!(
            store.bound_recovery_target(&successor).await.unwrap(),
            Some(original.clone())
        );
        assert_eq!(store.check(&successor), Err(HandoffError::RecoveryRequired));
        assert_eq!(store.start(&successor).await, Err(HandoffError::RecoveryRequired));
        assert_eq!(store.check_journal(&successor), Ok(()));
        assert_eq!(
            store.recovery_target(&successor, proposed_next).await.unwrap(),
            original
        );
        assert_eq!(
            store.settle(&successor, Settlement::Completed).await,
            Err(HandoffError::Invalid)
        );
        store.settle(&successor, Settlement::Failed).await.unwrap();
        let next_turn = store.claim(request("third", Some(successor.epoch()))).await.unwrap();
        assert_eq!(store.bound_recovery_target(&next_turn).await.unwrap(), None);
    });
}

#[test]
fn clock_rollback_cannot_restore_expired_authority() {
    #[derive(Default)]
    struct ReversibleClock(Mutex<Duration>);
    impl Clock for ReversibleClock {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH + *self.0.lock().unwrap()
        }
        fn elapsed(&self) -> Duration {
            *self.0.lock().unwrap()
        }
    }
    block_on(async {
        let clock = Arc::new(ReversibleClock::default());
        let store = MemoryJournalStore::with_clock(clock.clone());
        let first = store.claim(request("first", None)).await.unwrap();
        *clock.0.lock().unwrap() = Duration::from_millis(1_000);
        assert_eq!(store.check(&first), Err(HandoffError::Deadline));
        *clock.0.lock().unwrap() = Duration::from_millis(100);
        assert_eq!(store.check(&first), Err(HandoffError::Deadline));
        assert_eq!(
            store.settle(&first, Settlement::Cutoff).await,
            Err(HandoffError::Deadline)
        );
        assert_eq!(
            store.claim(request("second", Some(first.epoch()))).await,
            Err(HandoffError::Deadline)
        );
    });
}

#[test]
fn an_expiry_during_an_exhausted_preparation_cannot_be_rolled_back() {
    struct ScriptedClock(Mutex<std::vec::IntoIter<u64>>);
    impl Clock for ScriptedClock {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH + self.elapsed()
        }
        fn elapsed(&self) -> Duration {
            Duration::from_millis(self.0.lock().unwrap().next().expect("a scripted sample"))
        }
    }
    block_on(async {
        // Two claims, the preparation's one sample, and a rolled-back check.
        let samples = vec![0, 0, 1_000, 950];
        let store = MemoryJournalStore::with_clock(Arc::new(ScriptedClock(Mutex::new(samples.into_iter()))));
        let first = store.claim(request("first", None)).await.unwrap();
        let source = store.claim(request("second", Some(first.epoch()))).await.unwrap();
        let load = store.load(source.journal_id(), LoadBounds::default()).await.unwrap();
        let admission = WorkerAdmissionRequest {
            id: WorkerAdmissionId::new("admission").unwrap(),
            destination: ClaimRequest {
                deadline: UnixMillis::new(2_000),
                recovery_limit: RecoveryLimit::new(1).unwrap(),
                ..request("destination", Some(source.epoch()))
            },
            source: source.clone(),
            expected: load.cursor,
            prefix_fingerprint: worker_admission_fingerprint(&load),
            metadata: WorkerAdmissionMetadata::new(b"profile".to_vec()).unwrap(),
        };
        assert_eq!(
            store.prepare_worker_admission(admission).await,
            Err(HandoffError::Deadline)
        );
        assert_eq!(store.check(&source), Err(HandoffError::Deadline));
    });
}
