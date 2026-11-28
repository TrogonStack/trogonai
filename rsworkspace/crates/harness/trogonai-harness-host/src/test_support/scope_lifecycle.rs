//! Scope lifecycle cases every store implementation must pass.
//!
//! A store's own test file implements [`Fixture`] and invokes
//! [`scope_cases!`](crate::scope_cases) to declare one test per case.

use std::future::Future;
use std::sync::Arc;

use crate::handoff::{ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, Settlement, WorkerClaim, WorkerId};
use crate::journal::{JournalId, JournalStoreError, LoadBounds};
use crate::scope_lifecycle::{
    MAX_SCOPE_CHANGES, ScopeAdmin, ScopeAdminError, ScopeAdminStore, ScopeChange, ScopeChangeId, ScopeDisposition,
    ScopeGeneration, ScopeStatus,
};
use futures_executor::block_on;
use trogonai_harness_types::UnixMillis;

pub trait Fixture {
    fn store(&self) -> Arc<dyn HandoffStore>;
    fn admin_store(&self) -> Arc<dyn ScopeAdminStore>;
}

fn id() -> JournalId {
    JournalId::new("durable-scope").unwrap()
}

fn admin(fixture: &impl Fixture) -> ScopeAdmin {
    ScopeAdmin::new(fixture.admin_store(), id())
}

fn change(name: &str, expected: u64, disposition: ScopeDisposition) -> ScopeChange {
    ScopeChange {
        id: ScopeChangeId::new(name).unwrap(),
        expected: ScopeGeneration::new(expected).unwrap(),
        disposition,
    }
}

fn request(worker: &str, predecessor: Option<crate::journal::JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: id(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(60_000),
        recovery_limit: RecoveryLimit::default(),
    }
}

async fn claim(fixture: &impl Fixture) -> WorkerClaim {
    fixture.store().claim(request("first-worker", None)).await.unwrap()
}

pub fn legacy_absence_is_read_only(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let before = store.load(&id(), LoadBounds::default()).await.unwrap();
        assert_eq!(
            store.scope_status(&id()).await,
            Ok(ScopeStatus {
                disposition: ScopeDisposition::Active,
                generation: ScopeGeneration::initial()
            })
        );
        assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap(), before);
        let current = claim(&fixture).await;
        store.start(&current).await.unwrap();
        assert_eq!(store.check(&current), Ok(()));
    });
}

pub fn stop_retains_input_and_fences_effects(fixture: impl Fixture) {
    block_on(async {
        let store = fixture.store();
        let current = claim(&fixture).await;
        let prefix = store.load(&id(), LoadBounds::default()).await.unwrap();
        let accepted = store
            .append(&id(), prefix.cursor, b"acknowledged pending input")
            .await
            .unwrap();
        let before = store.load(&id(), LoadBounds::default()).await.unwrap();
        store.start(&current).await.unwrap();
        let mut revoked = Box::pin(store.revoked(&current));
        let receipt = admin(&fixture)
            .change(change("host-stop", 1, ScopeDisposition::Stopped))
            .await
            .expect("durably stop under separate host-admin authority");
        assert_eq!(receipt.journal, id());
        assert_eq!(
            receipt.status,
            ScopeStatus {
                disposition: ScopeDisposition::Stopped,
                generation: ScopeGeneration::new(2).unwrap()
            }
        );
        assert!(
            revoked
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_ready()
        );
        assert_eq!(store.check(&current), Err(HandoffError::Fenced));
        assert_eq!(store.check_journal(&current), Err(HandoffError::Fenced));
        assert!(store.start(&current).await.is_err());
        assert_eq!(
            store.append_claimed(&current, accepted, b"stale effect receipt").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            store.checkpoint_claimed(&current, accepted, b"stale checkpoint").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap(), before);
        assert!(
            store
                .claim(request("callback-reconstructed-worker", Some(current.epoch())))
                .await
                .is_err()
        );
        let late = store.append(&id(), accepted, b"late accepted callback").await.unwrap();
        drop(revoked);
        drop(store);
        let fresh = fixture.store();
        assert_eq!(fresh.scope_status(&id()).await.unwrap(), receipt.status);
        assert_eq!(fresh.load(&id(), LoadBounds::default()).await.unwrap().cursor, late);
        assert!(
            fresh
                .claim(request("restart-default-active", Some(current.epoch())))
                .await
                .is_err()
        );
    });
}

pub fn explicit_resume_never_revives_old_claims(fixture: impl Fixture) {
    block_on(async {
        let current = claim(&fixture).await;
        admin(&fixture)
            .change(change("stop", 1, ScopeDisposition::Stopped))
            .await
            .unwrap();
        let resumed = admin(&fixture)
            .change(change("explicit-host-resume", 2, ScopeDisposition::Active))
            .await
            .unwrap();
        assert_eq!(resumed.status.generation.get(), 3);
        assert_eq!(fixture.store().check(&current), Err(HandoffError::Fenced));
        assert_eq!(fixture.store().check_journal(&current), Err(HandoffError::Fenced));
        assert!(fixture.store().start(&current).await.is_err());
        let successor = fixture
            .store()
            .claim(request("new-host-invocation", Some(current.epoch())))
            .await
            .expect("fresh invocation after explicit trusted resume");
        fixture.store().start(&successor).await.unwrap();
        assert_eq!(fixture.store().check(&successor), Ok(()));
        assert_eq!(fixture.store().check(&current), Err(HandoffError::Fenced));
    });
}

pub fn closed_is_final_with_exact_receipts(fixture: impl Fixture) {
    block_on(async {
        let current = claim(&fixture).await;
        let closed = change("close-once", 1, ScopeDisposition::Closed);
        let receipt = admin(&fixture).change(closed.clone()).await.unwrap();
        assert_eq!(admin(&fixture).change(closed.clone()).await.unwrap(), receipt);
        assert_eq!(fixture.store().scope_status(&id()).await.unwrap(), receipt.status);
        assert_eq!(
            admin(&fixture)
                .change(change("cannot-resume", 2, ScopeDisposition::Active))
                .await,
            Err(ScopeAdminError::Closed)
        );
        assert_eq!(
            admin(&fixture)
                .change(change("cannot-reopen-stopped", 2, ScopeDisposition::Stopped))
                .await,
            Err(ScopeAdminError::Closed)
        );
        assert!(
            fixture
                .store()
                .claim(request("restart", Some(current.epoch())))
                .await
                .is_err()
        );
        assert_eq!(fixture.store().check(&current), Err(HandoffError::Fenced));
        assert_eq!(
            admin(&fixture)
                .change(change("close-once", 1, ScopeDisposition::Stopped))
                .await,
            Err(ScopeAdminError::Conflict)
        );
    });
}

pub fn exact_retry_and_conflicting_identities(fixture: impl Fixture) {
    block_on(async {
        let original = change("stable-host-change", 1, ScopeDisposition::Stopped);
        let receipt = admin(&fixture).change(original.clone()).await.unwrap();
        admin(&fixture)
            .change(change("later-resume", 2, ScopeDisposition::Active))
            .await
            .unwrap();
        assert_eq!(
            admin(&fixture).change(original).await.unwrap(),
            receipt,
            "retry returns its original result after a later transition"
        );
        assert_eq!(fixture.store().scope_status(&id()).await.unwrap().generation.get(), 3);
        assert_eq!(
            admin(&fixture)
                .change(change("stable-host-change", 1, ScopeDisposition::Closed))
                .await,
            Err(ScopeAdminError::Conflict)
        );
        assert_eq!(
            admin(&fixture)
                .change(change("new-stale-request", 1, ScopeDisposition::Stopped))
                .await,
            Err(ScopeAdminError::GenerationConflict)
        );
    });
}

pub fn lost_acknowledgement_recovers_one_mutation(fixture: impl Fixture) {
    block_on(async {
        let original = change("lost-host-ack", 1, ScopeDisposition::Stopped);
        let mut lost = true;
        let send = admin(&fixture)
            .change(original.clone())
            .await
            .map(|receipt| {
                if std::mem::take(&mut lost) {
                    Err(ScopeAdminError::Storage(JournalStoreError::Unavailable))
                } else {
                    Ok(receipt)
                }
            })
            .and_then(std::convert::identity);
        assert_eq!(
            send,
            Err(ScopeAdminError::Storage(JournalStoreError::Unavailable)),
            "fixture drops only an actual successful backend reply"
        );
        let fresh = fixture.store();
        assert_eq!(fresh.scope_status(&id()).await.unwrap().generation.get(), 2);
        let receipt = admin(&fixture).change(original.clone()).await.unwrap();
        assert_eq!(receipt.change, original);
        assert_eq!(receipt.status.generation.get(), 2);
        assert_eq!(fresh.scope_status(&id()).await.unwrap(), receipt.status);
    });
}

pub fn stop_and_claim_are_serialized(fixture: impl Fixture) {
    block_on(async {
        let first = claim(&fixture).await;
        let store = fixture.store();
        let capability = admin(&fixture);
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let stop_barrier = barrier.clone();
        let stop_thread = std::thread::spawn(move || {
            stop_barrier.wait();
            block_on(capability.change(change("stop-race", 1, ScopeDisposition::Stopped)))
        });
        let claim_store = store.clone();
        let predecessor = first.epoch();
        let claim_thread = std::thread::spawn(move || {
            barrier.wait();
            block_on(claim_store.claim(request("racing-successor", Some(predecessor))))
        });
        let stop = stop_thread.join().unwrap();
        let acquired = claim_thread.join().unwrap();
        stop.expect("host policy transaction must serialize with a competing claim");
        if let Ok(acquired) = acquired {
            assert_eq!(store.check(&acquired), Err(HandoffError::Fenced));
        }
        assert_eq!(
            store.scope_status(&id()).await.unwrap().disposition,
            ScopeDisposition::Stopped
        );
        assert_eq!(store.check(&first), Err(HandoffError::Fenced));
        assert!(store.claim(request("after-stop", Some(first.epoch()))).await.is_err());
    });
}

pub fn engine_stop_is_release_not_host_revocation(fixture: impl Fixture) {
    block_on(async {
        let first = claim(&fixture).await;
        fixture.store().settle(&first, Settlement::EngineStopped).await.unwrap();
        assert_eq!(
            fixture.store().scope_status(&id()).await.unwrap().disposition,
            ScopeDisposition::Active
        );
        let next = fixture
            .store()
            .claim(request("engine-recovery", Some(first.epoch())))
            .await
            .unwrap();
        assert_eq!(fixture.store().check(&next), Ok(()));
        assert_eq!(
            fixture.store().settlement(&first).await.unwrap(),
            Some(Settlement::EngineStopped)
        );
    });
}

pub fn finite_receipts_do_not_evict_terminal_evidence(fixture: impl Fixture) {
    block_on(async {
        let original = claim(&fixture).await;
        let store = fixture.store();
        let initial = store.load(&id(), LoadBounds::default()).await.unwrap();
        store
            .append(&id(), initial.cursor, b"retained under receipt pressure")
            .await
            .unwrap();
        let retained = store.load(&id(), LoadBounds::default()).await.unwrap();
        let first = change("bounded-change-1", 1, ScopeDisposition::Stopped);
        let receipt = admin(&fixture).change(first.clone()).await.unwrap();
        for index in 2..MAX_SCOPE_CHANGES {
            admin(&fixture)
                .change(change(
                    &format!("bounded-change-{index}"),
                    index as u64,
                    if index % 2 == 0 {
                        ScopeDisposition::Active
                    } else {
                        ScopeDisposition::Stopped
                    },
                ))
                .await
                .unwrap();
        }
        assert_eq!(
            admin(&fixture)
                .change(change(
                    "reserved-slot-cannot-resume",
                    MAX_SCOPE_CHANGES as u64,
                    ScopeDisposition::Active
                ))
                .await,
            Err(ScopeAdminError::Capacity)
        );
        assert_eq!(
            fixture.store().scope_status(&id()).await.unwrap().disposition,
            ScopeDisposition::Stopped
        );
        assert_eq!(store.check(&original), Err(HandoffError::Fenced));
        assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap(), retained);
        let terminal = admin(&fixture)
            .change(change(
                "reserved-close",
                MAX_SCOPE_CHANGES as u64,
                ScopeDisposition::Closed,
            ))
            .await
            .expect("receipt bound reserves room for final host revocation");
        assert_eq!(terminal.status.disposition, ScopeDisposition::Closed);
        assert_eq!(store.check(&original), Err(HandoffError::Fenced));
        assert_eq!(store.load(&id(), LoadBounds::default()).await.unwrap(), retained);
        assert_eq!(
            admin(&fixture)
                .change(change(
                    "beyond-bound",
                    MAX_SCOPE_CHANGES as u64 + 1,
                    ScopeDisposition::Active
                ))
                .await,
            Err(ScopeAdminError::Closed)
        );
        assert_eq!(admin(&fixture).change(first).await.unwrap(), receipt);
        assert_eq!(
            fixture.store().scope_status(&id()).await.unwrap().generation.get(),
            MAX_SCOPE_CHANGES as u64 + 1
        );
    });
}

pub fn unchanged_dispositions_cannot_reauthorize_or_consume_generations(fixture: impl Fixture) {
    block_on(async {
        let original = claim(&fixture).await;
        assert_eq!(
            admin(&fixture)
                .change(change("gratuitous-active", 1, ScopeDisposition::Active))
                .await,
            Err(ScopeAdminError::Invalid)
        );
        assert_eq!(
            fixture.store().scope_status(&id()).await.unwrap(),
            ScopeStatus {
                disposition: ScopeDisposition::Active,
                generation: ScopeGeneration::initial()
            }
        );
        assert_eq!(fixture.store().check(&original), Ok(()));
        let stopped = admin(&fixture)
            .change(change("real-stop", 1, ScopeDisposition::Stopped))
            .await
            .unwrap();
        assert_eq!(
            admin(&fixture)
                .change(change("gratuitous-stop", 2, ScopeDisposition::Stopped))
                .await,
            Err(ScopeAdminError::Invalid)
        );
        assert_eq!(fixture.store().scope_status(&id()).await.unwrap(), stopped.status);
        assert_eq!(fixture.store().check(&original), Err(HandoffError::Fenced));
    });
}

pub fn prepared_admission_cannot_revive_its_source_generation_after_resume(fixture: impl Fixture) {
    use crate::handoff::{
        WorkerAdmissionId, WorkerAdmissionMetadata, WorkerAdmissionRequest, WorkerAdmissionStatus,
        worker_admission_fingerprint,
    };
    block_on(async {
        let source = claim(&fixture).await;
        let store = fixture.store();
        let prefix = store.load(&id(), LoadBounds::default()).await.unwrap();
        let admission = store
            .prepare_worker_admission(WorkerAdmissionRequest {
                id: WorkerAdmissionId::new("reserved-before-stop").unwrap(),
                source: source.clone(),
                expected: prefix.cursor,
                prefix_fingerprint: worker_admission_fingerprint(&prefix),
                destination: request("reserved-destination", Some(source.epoch())),
                metadata: WorkerAdmissionMetadata::new(b"host-owned immutable transfer evidence".to_vec()).unwrap(),
            })
            .await
            .expect("actual atomic preparation before host revocation");
        admin(&fixture)
            .change(change("stop-prepared-source", 1, ScopeDisposition::Stopped))
            .await
            .unwrap();
        assert!(store.admit_worker_admission(&admission).await.is_err());
        admin(&fixture)
            .change(change("resume-policy-only", 2, ScopeDisposition::Active))
            .await
            .unwrap();
        assert_eq!(store.check(&source), Err(HandoffError::Fenced));
        assert!(
            store.admit_worker_admission(&admission).await.is_err(),
            "host resume cannot reactivate an old prepared source generation"
        );
        assert_eq!(
            store.worker_admission(&id(), &admission.request().id).await.unwrap(),
            Some(WorkerAdmissionStatus::Prepared(admission))
        );
    });
}

#[macro_export]
macro_rules! scope_cases {
    ($fixture:expr) => {
        #[test]
        fn prepared_admission_cannot_revive_its_source_generation_after_resume() {
            $crate::test_support::scope_lifecycle::prepared_admission_cannot_revive_its_source_generation_after_resume(
                $fixture,
            );
        }
        #[test]
        fn unchanged_dispositions_cannot_reauthorize_or_consume_generations() {
            $crate::test_support::scope_lifecycle::unchanged_dispositions_cannot_reauthorize_or_consume_generations(
                $fixture,
            );
        }
        #[test]
        fn legacy_absence_is_read_only() {
            $crate::test_support::scope_lifecycle::legacy_absence_is_read_only($fixture);
        }
        #[test]
        fn stop_retains_input_and_fences_effects() {
            $crate::test_support::scope_lifecycle::stop_retains_input_and_fences_effects($fixture);
        }
        #[test]
        fn explicit_resume_never_revives_old_claims() {
            $crate::test_support::scope_lifecycle::explicit_resume_never_revives_old_claims($fixture);
        }
        #[test]
        fn closed_is_final_with_exact_receipts() {
            $crate::test_support::scope_lifecycle::closed_is_final_with_exact_receipts($fixture);
        }
        #[test]
        fn exact_retry_and_conflicting_identities() {
            $crate::test_support::scope_lifecycle::exact_retry_and_conflicting_identities($fixture);
        }
        #[test]
        fn lost_acknowledgement_recovers_one_mutation() {
            $crate::test_support::scope_lifecycle::lost_acknowledgement_recovers_one_mutation($fixture);
        }
        #[test]
        fn stop_and_claim_are_serialized() {
            $crate::test_support::scope_lifecycle::stop_and_claim_are_serialized($fixture);
        }
        #[test]
        fn engine_stop_is_release_not_host_revocation() {
            $crate::test_support::scope_lifecycle::engine_stop_is_release_not_host_revocation($fixture);
        }
        #[test]
        fn finite_receipts_do_not_evict_terminal_evidence() {
            $crate::test_support::scope_lifecycle::finite_receipts_do_not_evict_terminal_evidence($fixture);
        }
    };
}
