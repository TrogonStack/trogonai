//! A store that is busy once has not ended the claim, so neither host nor guest may say it did.

use super::*;
use trogonai_harness_host::handoff::{ClaimAccess, HandoffError, RecoveryTarget, Settlement};
use trogonai_harness_host::journal::{JournalCursor, JournalLoad, JournalStoreError};
use wasmtime::component::HasSelf;

/// The native store, except that the next armed questions find its lock busy.
struct BusyStore {
    inner: Arc<DurableJournalStore>,
    claim: AtomicUsize,
    start: AtomicUsize,
}

impl BusyStore {
    fn new(inner: Arc<DurableJournalStore>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            claim: AtomicUsize::new(0),
            start: AtomicUsize::new(0),
        })
    }
}

fn answer(busy: &AtomicUsize) -> Result<(), HandoffError> {
    let left = busy.load(Ordering::SeqCst);
    if left == 0 {
        return Ok(());
    }
    busy.store(left - 1, Ordering::SeqCst);
    Err(JournalStoreError::Unavailable.into())
}

#[async_trait]
impl JournalStore for BusyStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.inner.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.inner.append(id, expected, event).await
    }
    async fn checkpoint(&self, id: &JournalId, expected: JournalCursor, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.inner.checkpoint(id, expected, bytes).await
    }
    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.inner.put_blob(id, digest, bytes).await
    }
    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.inner.get_blob(id, digest).await
    }
}

#[async_trait]
impl HandoffStore for BusyStore {
    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.inner.claim(request).await
    }
    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.inner.claim_terminal(request).await
    }
    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        answer(&self.start)?;
        self.inner.start(claim).await
    }
    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        answer(&self.claim)?;
        self.inner.check(claim)
    }
    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        answer(&self.claim)?;
        self.inner.check_journal(claim)
    }
    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        answer(&self.claim)?;
        self.inner.confirm_claim(claim, access).await
    }
    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        self.inner.load_claimed(claim, access, bounds).await
    }
    async fn revoked(&self, claim: &WorkerClaim) {
        self.inner.revoked(claim).await;
    }
    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        target: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.inner.recovery_target(claim, target).await
    }
    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.inner.bound_recovery_target(claim).await
    }
    async fn settle(&self, claim: &WorkerClaim, settlement: Settlement) -> Result<(), HandoffError> {
        self.inner.settle(claim, settlement).await
    }
    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.inner.settlement(claim).await
    }
    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.inner.append_claimed(claim, expected, event).await
    }
    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.inner.checkpoint_claimed(claim, expected, bytes).await
    }
}

fn grant(harness: &mut Harness, storage: &StoreFixture, store: Arc<BusyStore>, id: SessionId, claim: WorkerClaim) {
    let grant = JournalGrant::new(store, harness.scope.clone(), id, journal_id(), claim)
        .unwrap()
        .with_wait_context(storage.clock.clone(), storage.timer.clone());
    harness.store.data_mut().grant_durable_journal(grant).unwrap();
}

async fn start_binding(
    harness: &mut Harness,
    binding: &Resource<journal::Binding>,
) -> Result<(), journal::BindingError> {
    harness
        .store
        .run_concurrent(async |accessor| {
            <HasSelf<HostState> as journal::HostBindingWithStore<HostState>>::start(
                accessor,
                Resource::new_borrow(binding.rep()),
            )
            .await
        })
        .await
        .unwrap()
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn host_binding_reports_a_busy_store_as_unavailable_and_keeps_the_claim() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let store = BusyStore::new(storage.store.clone());
    let mut harness = Harness::new(None, false).await;
    let (_, id) = harness.open().await;

    store.claim.store(1, Ordering::SeqCst);
    assert!(
        matches!(
            JournalGrant::new(
                store.clone(),
                harness.scope.clone(),
                id.clone(),
                journal_id(),
                first.clone()
            ),
            Err(journal::BindingError::Unavailable)
        ),
        "a busy store does not refuse the grant as stale"
    );
    grant(&mut harness, &storage, store.clone(), id.clone(), first.clone());
    let binding = journal::Host::open(harness.store.data_mut(), id.as_str().to_owned()).unwrap();

    store.claim.store(1, Ordering::SeqCst);
    assert!(matches!(
        journal::HostBinding::check(harness.store.data_mut(), Resource::new_borrow(binding.rep())),
        Err(journal::BindingError::Unavailable)
    ));
    journal::HostBinding::check(harness.store.data_mut(), Resource::new_borrow(binding.rep()))
        .expect("the claim outlives one busy answer");

    store.start.store(1, Ordering::SeqCst);
    assert!(matches!(
        start_binding(&mut harness, &binding).await,
        Err(journal::BindingError::Unavailable)
    ));
    start_binding(&mut harness, &binding)
        .await
        .expect("the same claim starts once the store answers");

    storage.check(&first).expect("no busy answer ended the claim");
    journal::HostBinding::drop(harness.store.data_mut(), binding).unwrap();
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-durable-bound-embed.wasm"
)]
#[tokio::test]
async fn guest_worker_keeps_its_claim_through_a_store_that_is_busy_once_at_each_step() {
    let artifact = support::required_component(durable_bound_lifecycle::ARTIFACT)
        .expect("official trogonai-durable-bound-embed.wasm");
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let store = BusyStore::new(storage.store.clone());
    let mut harness = Harness::new_bound(Some((storage.store.clone(), first.clone())), false, &artifact).await;
    let (session, id) = harness.open().await;
    grant(&mut harness, &storage, store.clone(), id, first.clone());

    store.claim.store(1, Ordering::SeqCst);
    let worker = harness.attach(session).await.expect("attach asks the busy store again");
    assert_eq!(store.claim.load(Ordering::SeqCst), 0, "attach met the busy store");

    store.start.store(1, Ordering::SeqCst);
    harness.prompt(session).await;
    harness.pending(session).await;
    harness
        .wait_for_activity(session, |activity| activity.admitted.load(Ordering::SeqCst) == 1)
        .await;
    assert_eq!(store.start.load(Ordering::SeqCst), 0, "the prompt met the busy store");

    store.claim.store(1, Ordering::SeqCst);
    let lifecycle = harness.instance.trogonstack_trogonai_durable_worker_v1();
    let suspension = harness
        .store
        .run_concurrent(async |accessor| lifecycle.worker().call_suspend(accessor, worker).await)
        .await
        .unwrap()
        .unwrap()
        .expect("suspension asks the busy store again");
    assert_eq!(suspension.pending.len(), 1);
    assert_eq!(
        storage.settlement(&first).await.unwrap(),
        Some(Settlement::Cutoff),
        "the claim was still current when the worker settled it"
    );
    worker.resource_drop_async(&mut harness.store).await.unwrap();
    session.resource_drop_async(&mut harness.store).await.unwrap();
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn guest_attach_reports_unavailable_when_the_store_stays_busy() {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let store = BusyStore::new(storage.store.clone());
    let mut harness = Harness::new(None, false).await;
    let (session, id) = harness.open().await;
    grant(&mut harness, &storage, store.clone(), id, first);

    store.claim.store(usize::MAX, Ordering::SeqCst);
    assert!(matches!(
        harness.attach(session).await,
        Err(LifecycleError::Unavailable)
    ));
    assert_eq!(
        usize::MAX - store.claim.load(Ordering::SeqCst),
        3,
        "the guest asks a bounded number of times"
    );

    store.claim.store(0, Ordering::SeqCst);
    let worker = harness
        .attach(session)
        .await
        .expect("the same claim attaches once the store answers");
    worker.resource_drop_async(&mut harness.store).await.unwrap();
    session.resource_drop_async(&mut harness.store).await.unwrap();
}
