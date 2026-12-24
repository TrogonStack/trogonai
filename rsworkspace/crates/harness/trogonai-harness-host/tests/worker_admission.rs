//! Atomic worker admission through the public memory host contract.

#![allow(clippy::expect_used, clippy::panic)]
#![cfg(feature = "test-support")]

use std::sync::Arc;
use trogonai_harness_host::handoff::{
    ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, WorkerAdmissionId, WorkerAdmissionMetadata,
    WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerId, worker_admission_fingerprint,
};
use trogonai_harness_host::journal::{JournalId, JournalStoreError, LoadBounds};
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore};
use trogonai_harness_host::test_support::worker_admission as cases;
use trogonai_harness_types::UnixMillis;

struct MemoryFixture {
    clock: Arc<FixedClock>,
    store: Arc<MemoryJournalStore>,
}

impl MemoryFixture {
    fn new() -> Self {
        let clock = Arc::new(FixedClock::new());
        Self {
            store: Arc::new(MemoryJournalStore::with_clock(clock.clone())),
            clock,
        }
    }
}

impl cases::Fixture for MemoryFixture {
    fn store(&self) -> Arc<dyn HandoffStore> {
        self.store.clone()
    }
    fn clock(&self) -> Arc<FixedClock> {
        self.clock.clone()
    }
}

trogonai_harness_host::admission_cases!(MemoryFixture::new());
trogonai_harness_host::claim_cases!(MemoryFixture::new());

#[test]
fn an_internal_claim_reply_loss_cannot_publish_a_claim_without_its_admitted_phase() {
    futures_executor::block_on(async {
        let fixture = MemoryFixture::new();
        let id = JournalId::new("internal-reply-loss").expect("journal identity");
        let request = |worker, predecessor| ClaimRequest {
            journal_id: id.clone(),
            worker: WorkerId::new(worker).expect("worker identity"),
            predecessor,
            deadline: UnixMillis::new(60_000),
            recovery_limit: RecoveryLimit::default(),
        };
        let source = fixture
            .store
            .claim(request("source", None))
            .await
            .expect("actual source authority");
        let load =
            trogonai_harness_host::journal::JournalStore::load(fixture.store.as_ref(), &id, LoadBounds::default())
                .await
                .expect("actual source prefix");
        let receipt = fixture
            .store
            .prepare_worker_admission(WorkerAdmissionRequest {
                id: WorkerAdmissionId::new("admission").expect("admission identity"),
                expected: load.cursor,
                prefix_fingerprint: worker_admission_fingerprint(&load),
                destination: request("destination", Some(source.epoch())),
                source: source.clone(),
                metadata: WorkerAdmissionMetadata::new(b"admitted-host-evidence".to_vec()).expect("bounded metadata"),
            })
            .await
            .expect("atomic preparation");
        fixture.store.fail_next_claim_after_write();
        assert_eq!(
            fixture.store.admit_worker_admission(&receipt).await,
            Err(HandoffError::Storage(JournalStoreError::Unavailable))
        );
        let status = fixture
            .store
            .clone()
            .worker_admission(&id, &receipt.request().id)
            .await
            .expect("actual phase after uncertain acknowledgement");
        let Some(WorkerAdmissionStatus::Admitted { admission, claim }) = status else {
            panic!("indeterminate claim acknowledgement must retain the complete Admitted transaction");
        };
        assert_eq!(admission, receipt);
        assert_eq!(fixture.store.check(&source), Err(HandoffError::Fenced));
        assert_eq!(fixture.store.admit_worker_admission(&receipt).await, Ok(claim.clone()));
        fixture.store.start(&claim).await.expect("one execution start");
        assert_eq!(fixture.store.start(&claim).await, Err(HandoffError::AlreadyRunning));
    });
}
