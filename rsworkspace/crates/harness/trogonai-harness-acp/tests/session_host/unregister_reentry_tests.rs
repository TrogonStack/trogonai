use super::*;
use std::rc::Weak;
use trogonai_harness_acp::session_host::{SessionClient, SessionHostError};
use trogonai_harness_acp::worker_handoff::WorkerInbox;
use trogonai_harness_acp::worker_scheduler::SchedulerStats;
use trogonai_harness_host::handoff::{
    ClaimAccess, HandoffError, HandoffStore, RecoveryTarget, WorkerAdmissionId, WorkerAdmissionReceipt,
    WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim,
};
use trogonai_harness_host::journal::{JournalCursor, JournalLoad, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::scope_lifecycle::ScopeStatus;
use trogonai_harness_types::ContentHash;

struct ReentryProbe {
    host: Weak<Host>,
    binding: WorkerBinding,
    store: Arc<MemoryJournalStore>,
    source: Rc<Source>,
    replacement: Rc<RefCell<Option<SessionClient<OfflineTransport>>>>,
    calls: Rc<Cell<usize>>,
}

impl ReentryProbe {
    fn run(self) {
        let host = self.host.upgrade().expect("live host during final resource Drop");
        assert_eq!(
            host.stats(),
            SchedulerStats::default(),
            "scheduler state is revoked before arbitrary Drop"
        );
        assert!(
            matches!(host.attach(&self.binding.session), Err(SessionHostError::Unregistered)),
            "host map is revoked before arbitrary Drop"
        );
        assert!(
            matches!(
                host.unregister(&self.binding.session),
                Err(SessionHostError::Unregistered)
            ),
            "reentrant unregister observes absence without a retained map borrow"
        );
        let replacement = host
            .register(self.binding.clone(), self.store.clone(), self.source.clone())
            .expect("same-identity replacement fits capacity one during final resource Drop");
        assert_eq!(host.stats().registered_scopes, 1);
        assert_eq!(host.stats().ready_scopes, 0);
        assert_eq!(host.stats().hint_bytes, 0);
        assert_eq!(host.stats().active_workers, 0);
        assert!(host.attach(&self.binding.session).is_ok());
        assert!(self.replacement.borrow_mut().replace(replacement).is_none());
        self.calls.set(self.calls.get() + 1);
    }
}

struct ReentrantSource {
    inner: Rc<Source>,
    probe: Option<ReentryProbe>,
}

#[async_trait(?Send)]
impl WorkerActivationSource<OfflineTransport> for ReentrantSource {
    async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<OfflineTransport>, WorkerError> {
        self.inner.activate(binding).await
    }
}

impl Drop for ReentrantSource {
    fn drop(&mut self) {
        if let Some(probe) = self.probe.take()
            && !std::thread::panicking()
        {
            probe.run();
        }
    }
}

thread_local! {
    // The store is Send + Sync, while host reentry must remain on its owning thread.
    static STORE_DROP_PROBE: RefCell<Option<ReentryProbe>> = const { RefCell::new(None) };
}

struct StoreProbeGuard;

impl StoreProbeGuard {
    fn install(probe: ReentryProbe) -> Self {
        STORE_DROP_PROBE.with(|slot| {
            assert!(
                slot.borrow_mut().replace(probe).is_none(),
                "one store probe per test thread"
            );
        });
        Self
    }
}

impl Drop for StoreProbeGuard {
    fn drop(&mut self) {
        let unused = STORE_DROP_PROBE.with(|slot| slot.borrow_mut().take());
        drop(unused);
    }
}

struct ReentrantStore {
    memory: MemoryJournalStore,
}

impl Drop for ReentrantStore {
    fn drop(&mut self) {
        let probe = STORE_DROP_PROBE.with(|slot| slot.borrow_mut().take());
        if !std::thread::panicking() {
            probe.expect("final store Drop consumes the installed probe").run();
        }
    }
}

#[async_trait]
impl JournalStore for ReentrantStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.memory.load(id, bounds).await
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.memory.append(id, expected, bytes).await
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.memory.checkpoint(id, expected, snapshot).await
    }

    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.memory.put_blob(id, digest, bytes).await
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.memory.get_blob(id, digest).await
    }

    async fn put_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.memory.put_blob_at_epoch(id, epoch, digest, bytes).await
    }

    async fn get_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.memory.get_blob_at_epoch(id, epoch, digest).await
    }
}

#[async_trait]
impl HandoffStore for ReentrantStore {
    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.memory.prepare_worker_admission(request).await
    }

    async fn admit_worker_admission(&self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        self.memory.admit_worker_admission(admission).await
    }

    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.memory.worker_admission(journal, id).await
    }

    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        self.memory.scope_status(journal).await
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.memory.claim(request).await
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.memory.claim_terminal(request).await
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.memory.start(claim).await
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.memory.check(claim)
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.memory.check_journal(claim)
    }

    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        self.memory.confirm_claim(claim, access).await
    }

    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        self.memory.load_claimed(claim, access, bounds).await
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        self.memory.revoked(claim).await;
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.memory.recovery_target(claim, proposed).await
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.memory.bound_recovery_target(claim).await
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.memory.settle(claim, outcome).await
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.memory.settlement(claim).await
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.memory.append_claimed(claim, expected, bytes).await
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.memory.checkpoint_claimed(claim, expected, snapshot).await
    }
}

#[derive(Clone, Copy)]
enum Owner {
    Source,
    Store,
}

enum Witness {
    Source(Weak<ReentrantSource>),
    Store(std::sync::Weak<ReentrantStore>),
}

impl Witness {
    fn is_released(&self) -> bool {
        match self {
            Self::Source(weak) => weak.upgrade().is_none(),
            Self::Store(weak) => weak.upgrade().is_none(),
        }
    }
}

async fn exercise(owner: Owner, identity: usize) {
    let clock = Arc::new(FixedClock::new());
    let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
    let (source, binding) = Source::registered(identity, false, false, clock, store.clone()).await;
    let mut capacity = bounds();
    capacity.registered_scopes = NonZeroUsize::new(1).unwrap();
    capacity.ready_scopes = NonZeroUsize::new(1).unwrap();
    capacity.active_workers = NonZeroUsize::new(1).unwrap();
    let host = Rc::new(Host::new(capacity));
    let calls = Rc::new(Cell::new(0));
    let replacement = Rc::new(RefCell::new(None));
    let probe = ReentryProbe {
        host: Rc::downgrade(&host),
        binding: binding.clone(),
        store: store.clone(),
        source: source.clone(),
        replacement: replacement.clone(),
        calls: calls.clone(),
    };
    let _store_probe_guard;
    let (old, witness) = match owner {
        Owner::Source => {
            _store_probe_guard = None;
            let owned_source = Rc::new(ReentrantSource {
                inner: source.clone(),
                probe: Some(probe),
            });
            let witness = Witness::Source(Rc::downgrade(&owned_source));
            let client = host
                .register(binding.clone(), store.clone(), owned_source)
                .expect("trusted source registration");
            (client, witness)
        }
        Owner::Store => {
            _store_probe_guard = Some(StoreProbeGuard::install(probe));
            let owned_store = Arc::new(ReentrantStore {
                memory: (*store).clone(),
            });
            let witness = Witness::Store(Arc::downgrade(&owned_store));
            let client = host
                .register(binding.clone(), owned_store, source.clone())
                .expect("trusted store registration");
            (client, witness)
        }
    };
    old.enqueue(
        input("destructor-pending"),
        "retain input through final resource Drop",
        &[],
    )
    .await
    .expect("durable old input")
    .scheduling
    .expect("old ready hint");
    let before = old.reconnect().await.expect("old durable state");
    assert_eq!(before.pending_inputs().count(), 1);
    assert_eq!(host.stats().registered_scopes, 1);
    assert_eq!(host.stats().ready_scopes, 1);
    assert!(host.stats().hint_bytes > 0);
    assert_eq!(host.stats().active_workers, 0);
    assert_eq!(calls.get(), 0);
    assert!(!witness.is_released());

    host.unregister(&binding.session)
        .expect("quiescent removal completes through destructor reentry");

    assert_eq!(calls.get(), 1, "one final resource destructor reentered");
    assert!(
        witness.is_released(),
        "old registration was the final owner of the probed wrapper"
    );
    assert_eq!(
        host.stats().registered_scopes,
        1,
        "old cleanup must not erase the replacement"
    );
    assert_eq!(host.stats().ready_scopes, 0);
    assert_eq!(host.stats().hint_bytes, 0);
    assert_eq!(host.stats().active_workers, 0);
    assert!(
        matches!(old.reconnect().await, Err(SessionHostError::Unregistered)),
        "old client remains revoked after same-identity reentrant replacement"
    );
    let fresh = replacement
        .borrow_mut()
        .take()
        .expect("destructor published its replacement client");
    assert_eq!(fresh.reconnect().await.expect("replacement durable state"), before);
    let attached = host
        .attach(&binding.session)
        .expect("replacement remains attached after old cleanup");
    assert_eq!(
        attached
            .reconnect()
            .await
            .expect("reattached replacement durable state"),
        before
    );
    fresh
        .enqueue(input("after-destructor"), "use the reentrant replacement", &[])
        .await
        .expect("replacement admits durable input")
        .scheduling
        .expect("replacement owns current scheduling scope");
    let after = fresh.reconnect().await.expect("both durable inputs");
    assert_eq!(after.inputs().len(), 2);
    assert_eq!(after.pending_inputs().count(), 2);
    assert_eq!(host.stats().registered_scopes, 1);
    assert_eq!(host.stats().ready_scopes, 1);
    assert_eq!(source.activations.get(), 0);
    assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
    assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
    host.unregister(&binding.session)
        .expect("ordinary removal of the replacement");
    assert_eq!(host.stats(), SchedulerStats::default());
    assert_eq!(
        calls.get(),
        1,
        "old destructor is never replayed for replacement cleanup"
    );
    assert_eq!(
        WorkerInbox::new(store, binding.journal)
            .reconnect()
            .await
            .expect("durability after both removals"),
        after
    );
}

#[test]
fn source_final_drop_can_reenter_unregistration_and_replace_the_same_identity() {
    block_on(exercise(Owner::Source, 47));
}

#[test]
fn store_final_drop_can_reenter_unregistration_and_replace_the_same_identity() {
    block_on(exercise(Owner::Store, 48));
}
