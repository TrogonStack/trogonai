use super::*;
use futures_util::task::AtomicWaker;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use trogonai_harness_acp::session_host::SessionHostError;
use trogonai_harness_acp::worker_handoff::WorkerInbox;
use trogonai_harness_acp::worker_scheduler::{RescanReport, SchedulerError, SchedulerStats};
use trogonai_harness_host::handoff::{
    ClaimAccess, HandoffError, HandoffStore, RecoveryTarget, WorkerAdmissionId, WorkerAdmissionReceipt,
    WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim,
};
use trogonai_harness_host::journal::{JournalCursor, JournalLoad, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::scope_lifecycle::ScopeStatus;
use trogonai_harness_types::ContentHash;

struct LoadGate {
    entered: AtomicUsize,
    attempts: AtomicUsize,
    released: AtomicBool,
    waker: AtomicWaker,
}

impl LoadGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: AtomicUsize::new(0),
            attempts: AtomicUsize::new(0),
            released: AtomicBool::new(false),
            waker: AtomicWaker::new(),
        })
    }

    async fn pause(&self) {
        self.entered.fetch_add(1, Ordering::SeqCst);
        futures_util::future::poll_fn(|cx| {
            self.waker.register(cx.waker());
            if self.released.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }

    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.waker.wake();
    }
}

struct GatedStore {
    memory: MemoryJournalStore,
    gate: Arc<LoadGate>,
}

#[async_trait]
impl JournalStore for GatedStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.gate.pause().await;
        self.memory.load(id, bounds).await
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.append(id, expected, bytes).await
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.checkpoint(id, expected, snapshot).await
    }
    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.put_blob(id, digest, bytes).await
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.get_blob(id, digest).await
    }

    async fn put_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.put_blob_at_epoch(id, epoch, digest, bytes).await
    }

    async fn get_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.get_blob_at_epoch(id, epoch, digest).await
    }
}

#[async_trait]
impl HandoffStore for GatedStore {
    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.prepare_worker_admission(request).await
    }

    async fn admit_worker_admission(&self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.admit_worker_admission(admission).await
    }

    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.worker_admission(journal, id).await
    }

    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.scope_status(journal).await
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.claim(request).await
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.claim_terminal(request).await
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.start(claim).await
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.check(claim)
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.check_journal(claim)
    }

    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.confirm_claim(claim, access).await
    }

    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.load_claimed(claim, access, bounds).await
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.revoked(claim).await;
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.recovery_target(claim, proposed).await
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.bound_recovery_target(claim).await
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.settle(claim, outcome).await
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.settlement(claim).await
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.append_claimed(claim, expected, bytes).await
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        self.memory.checkpoint_claimed(claim, expected, snapshot).await
    }
}

async fn remove_a_snapshotted_sibling(complete_scan: bool) {
    let clock = Arc::new(FixedClock::new());
    let durable = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
    let (first_source, first_binding) = Source::registered(1, false, false, clock.clone(), durable.clone()).await;
    let (second_source, second_binding) = Source::registered(2, false, false, clock.clone(), durable.clone()).await;
    let first_source_witness = Rc::downgrade(&first_source);
    let second_source_witness = Rc::downgrade(&second_source);
    let first_model = first_source.model.clone();
    let second_model = second_source.model.clone();

    WorkerInbox::new(durable.clone(), first_binding.journal.clone())
        .enqueue(input("first-snapshot-input"), "retain the first session input", &[])
        .await
        .expect("durable first work exists before host registration");
    WorkerInbox::new(durable.clone(), second_binding.journal.clone())
        .enqueue(input("second-snapshot-input"), "retain the second session input", &[])
        .await
        .expect("durable second work exists before host registration");
    let first_before = WorkerInbox::new(durable.clone(), first_binding.journal.clone())
        .reconnect()
        .await
        .expect("first committed input before host registration");
    let second_before = WorkerInbox::new(durable.clone(), second_binding.journal.clone())
        .reconnect()
        .await
        .expect("second committed input before host registration");
    assert_eq!(first_before.pending_inputs().count(), 1);
    assert_eq!(second_before.pending_inputs().count(), 1);

    let first_gate = LoadGate::new();
    let second_gate = LoadGate::new();
    second_gate.release();
    let first_store = Arc::new(GatedStore {
        memory: durable.as_ref().clone(),
        gate: first_gate.clone(),
    });
    let second_store = Arc::new(GatedStore {
        memory: durable.as_ref().clone(),
        gate: second_gate.clone(),
    });
    let first_store_witness = Arc::downgrade(&first_store);
    let second_store_witness = Arc::downgrade(&second_store);
    let host = Host::new(bounds());
    let first_client = host
        .register(first_binding.clone(), first_store.clone(), first_source.clone())
        .expect("first registration is first in the idle scheduler snapshot");
    let obsolete_second = host
        .register(second_binding.clone(), second_store.clone(), second_source.clone())
        .expect("second registration is later in the idle scheduler snapshot");
    drop(first_store);
    drop(second_store);
    drop(first_source);
    drop(second_source);
    assert_eq!(
        host.stats(),
        SchedulerStats {
            registered_scopes: 2,
            ..SchedulerStats::default()
        }
    );
    assert_eq!(first_gate.attempts.load(Ordering::SeqCst), 0);
    assert_eq!(second_gate.attempts.load(Ordering::SeqCst), 0);

    let mut rescan = Box::pin(host.rescan());
    assert!(
        rescan
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
            .is_pending(),
        "the first actual store load must hold the shared rescan"
    );
    assert_eq!(first_gate.entered.load(Ordering::SeqCst), 1);
    assert_eq!(first_gate.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(second_gate.attempts.load(Ordering::SeqCst), 0);
    let held = host.stats();
    let removal = host.unregister(&first_binding.session);
    assert!(
        matches!(removal, Err(SessionHostError::Scheduler(SchedulerError::Busy))),
        "the registration whose snapshot read is pending must remain busy: {removal:?}"
    );
    assert_eq!(host.stats(), held);
    assert!(host.attach(&first_binding.session).is_ok());
    assert!(first_source_witness.upgrade().is_some());
    assert!(first_store_witness.upgrade().is_some());
    assert_eq!(first_gate.attempts.load(Ordering::SeqCst), 1);

    host.unregister(&second_binding.session)
        .expect("an unread sibling in the same snapshot remains independently removable");
    assert_eq!(
        host.stats(),
        SchedulerStats {
            registered_scopes: 1,
            ..SchedulerStats::default()
        }
    );
    assert!(second_source_witness.upgrade().is_none());
    assert!(second_store_witness.upgrade().is_none());
    assert_eq!(second_gate.attempts.load(Ordering::SeqCst), 0);

    let (replacement_source, replacement_binding) = Source::registered(2, false, false, clock, durable.clone()).await;
    assert_eq!(replacement_binding, second_binding);
    let replacement_source_witness = Rc::downgrade(&replacement_source);
    let replacement_model = replacement_source.model.clone();
    let replacement_gate = LoadGate::new();
    replacement_gate.release();
    let replacement_store = Arc::new(GatedStore {
        memory: durable.as_ref().clone(),
        gate: replacement_gate.clone(),
    });
    let replacement_store_witness = Arc::downgrade(&replacement_store);
    let replacement_client = host
        .register(
            replacement_binding,
            replacement_store.clone(),
            replacement_source.clone(),
        )
        .expect("the same canonical identity receives a new registration");
    drop(replacement_store);
    drop(replacement_source);
    assert_eq!(replacement_client.session_id(), &second_binding.session);
    assert_eq!(host.stats(), held);
    assert_eq!(replacement_gate.attempts.load(Ordering::SeqCst), 0);
    assert!(matches!(
        obsolete_second.reconnect().await,
        Err(SessionHostError::Unregistered)
    ));
    assert_eq!(replacement_gate.attempts.load(Ordering::SeqCst), 0);
    assert_eq!(
        WorkerInbox::new(durable.clone(), first_binding.journal.clone())
            .reconnect()
            .await
            .expect("pending first input is unchanged while its wrapper read waits"),
        first_before
    );
    assert_eq!(
        WorkerInbox::new(durable.clone(), second_binding.journal.clone())
            .reconnect()
            .await
            .expect("source reconstruction and replacement preserve the seeded sibling input"),
        second_before
    );
    assert_eq!(first_gate.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(second_gate.attempts.load(Ordering::SeqCst), 0);
    assert_eq!(replacement_gate.attempts.load(Ordering::SeqCst), 0);

    if complete_scan {
        first_gate.release();
        assert_eq!(
            rescan
                .await
                .expect("rescan must skip a registration removed from its earlier snapshot"),
            RescanReport {
                queued_scopes: 1,
                deferred_scopes: 0,
            }
        );
        assert_eq!(host.stats().ready_scopes, 1);
    } else {
        drop(rescan);
        assert!(!first_gate.released.load(Ordering::SeqCst));
        assert_eq!(host.stats().ready_scopes, 0);
    }
    assert_eq!(first_gate.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(second_gate.attempts.load(Ordering::SeqCst), 0);
    assert_eq!(
        replacement_gate.attempts.load(Ordering::SeqCst),
        0,
        "an old snapshot must not read the replacement of a removed registration"
    );
    assert_eq!(first_model.requests.load(Ordering::SeqCst), 0);
    assert_eq!(second_model.requests.load(Ordering::SeqCst), 0);
    assert_eq!(replacement_model.requests.load(Ordering::SeqCst), 0);
    assert_eq!(host.stats().active_workers, 0);

    host.unregister(&first_binding.session)
        .expect("completion or Drop releases the snapshot read's registration ownership");
    assert!(first_source_witness.upgrade().is_none());
    assert!(first_store_witness.upgrade().is_none());
    assert_eq!(
        host.stats(),
        SchedulerStats {
            registered_scopes: 1,
            ..SchedulerStats::default()
        }
    );
    assert!(matches!(
        first_client.reconnect().await,
        Err(SessionHostError::Unregistered)
    ));
    assert_eq!(first_gate.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(replacement_gate.attempts.load(Ordering::SeqCst), 0);

    assert_eq!(
        host.rescan()
            .await
            .expect("a fresh snapshot may discover the replacement"),
        RescanReport {
            queued_scopes: 1,
            deferred_scopes: 0,
        }
    );
    assert_eq!(replacement_gate.entered.load(Ordering::SeqCst), 1);
    assert_eq!(replacement_gate.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(second_gate.attempts.load(Ordering::SeqCst), 0);
    assert_eq!(first_gate.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        host.stats(),
        SchedulerStats {
            registered_scopes: 1,
            ready_scopes: 1,
            ..SchedulerStats::default()
        }
    );
    assert_eq!(replacement_model.requests.load(Ordering::SeqCst), 0);
    host.unregister(&second_binding.session)
        .expect("fresh snapshot completion releases replacement read ownership");
    assert_eq!(host.stats(), SchedulerStats::default());
    assert!(replacement_source_witness.upgrade().is_none());
    assert!(replacement_store_witness.upgrade().is_none());
    assert!(matches!(
        replacement_client.reconnect().await,
        Err(SessionHostError::Unregistered)
    ));
    assert_eq!(replacement_gate.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        WorkerInbox::new(durable.clone(), first_binding.journal)
            .reconnect()
            .await
            .expect("first durable input outlives the read snapshot"),
        first_before
    );
    assert_eq!(
        WorkerInbox::new(durable, second_binding.journal)
            .reconnect()
            .await
            .expect("second durable input outlives removal and replacement"),
        second_before
    );
}

#[test]
fn a_rescan_skips_removed_snapshot_members_without_reading_their_replacements() {
    block_on(remove_a_snapshotted_sibling(true));
}

#[test]
fn dropping_a_rescan_after_sibling_replacement_releases_only_its_admitted_read() {
    block_on(remove_a_snapshotted_sibling(false));
}
