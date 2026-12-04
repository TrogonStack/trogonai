use super::*;
use trogonai_harness_host::handoff::{ClaimAccess, RecoveryTarget};
use trogonai_harness_host::journal::{JournalCursor, JournalLoad, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::scope_lifecycle::ScopeStatus;

struct CountedStore {
    memory: MemoryJournalStore,
    attempts: Arc<AtomicUsize>,
}

impl CountedStore {
    fn touch(&self) {
        self.attempts.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl JournalStore for CountedStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.touch();
        self.memory.load(id, bounds).await
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.touch();
        self.memory.append(id, expected, bytes).await
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.touch();
        self.memory.checkpoint(id, expected, snapshot).await
    }
}

#[async_trait]
impl HandoffStore for CountedStore {
    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        self.touch();
        self.memory.scope_status(journal).await
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.touch();
        self.memory.claim(request).await
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.touch();
        self.memory.claim_terminal(request).await
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.touch();
        self.memory.start(claim).await
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.touch();
        self.memory.check(claim)
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.touch();
        self.memory.check_journal(claim)
    }

    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        self.touch();
        self.memory.confirm_claim(claim, access).await
    }

    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        self.touch();
        self.memory.load_claimed(claim, access, bounds).await
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        self.touch();
        self.memory.revoked(claim).await;
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.touch();
        self.memory.recovery_target(claim, proposed).await
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.touch();
        self.memory.bound_recovery_target(claim).await
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.touch();
        self.memory.settle(claim, outcome).await
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.touch();
        self.memory.settlement(claim).await
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.touch();
        self.memory.append_claimed(claim, expected, bytes).await
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.touch();
        self.memory.checkpoint_claimed(claim, expected, snapshot).await
    }
}

#[test]
fn stale_subscription_ingress_refuses_before_store_access_even_after_identical_rebinding() {
    block_on(async {
        let memory = Arc::new(MemoryJournalStore::default());
        let fixture = Fixture::seed(memory.clone(), 45).await;
        let source = fixture.source();
        let attempts = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(CountedStore {
            memory: (*memory).clone(),
            attempts: attempts.clone(),
        });
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), store.clone(), source.clone())
                .unwrap(),
        );
        let old = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        let accepted = old
            .accept(
                event(1, SubscriptionEventKind::Trigger, "retained observation"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(accepted.scheduling.unwrap().queued_scopes, 1);
        assert!(
            attempts.load(Ordering::SeqCst) > 0,
            "fresh ingress must exercise the counted store"
        );
        let retained = memory
            .load(&fixture.binding.journal, LoadBounds::default())
            .await
            .unwrap();
        let relationship = fixture.inbox().inspect(&subscription()).await.unwrap();
        service.unregister(&fixture.binding.session).unwrap();
        let absent_stats = service.stats();
        assert_eq!(absent_stats.registered_scopes, 0);
        assert_eq!(absent_stats.ready_scopes, 0);

        let before_absent_accept = attempts.load(Ordering::SeqCst);
        let absent_accept = old
            .accept(
                event(2, SubscriptionEventKind::Trigger, "obsolete absent callback"),
                UnixMillis::new(1),
            )
            .await;
        let after_absent_accept = attempts.load(Ordering::SeqCst);
        let absent_rescan = old.rescan(UnixMillis::new(1)).await;
        let after_absent_rescan = attempts.load(Ordering::SeqCst);
        let absent_durable = memory
            .load(&fixture.binding.journal, LoadBounds::default())
            .await
            .unwrap();
        let after_absent_stats = service.stats();

        drop(
            service
                .register(fixture.binding.clone(), store, source.clone())
                .unwrap(),
        );
        let rebound_stats = service.stats();
        let before_rebound_accept = attempts.load(Ordering::SeqCst);
        let rebound_accept = old
            .accept(
                event(3, SubscriptionEventKind::Trigger, "obsolete rebound callback"),
                UnixMillis::new(1),
            )
            .await;
        let after_rebound_accept = attempts.load(Ordering::SeqCst);
        let rebound_rescan = old.rescan(UnixMillis::new(1)).await;
        let after_rebound_rescan = attempts.load(Ordering::SeqCst);
        let rebound_durable = memory
            .load(&fixture.binding.journal, LoadBounds::default())
            .await
            .unwrap();
        let after_rebound_stats = service.stats();

        let fresh = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        assert_eq!(fresh.rescan(UnixMillis::new(1)).await.unwrap().queued_scopes, 1);
        let before_fresh_accept = attempts.load(Ordering::SeqCst);
        let fresh_accepted = fresh
            .accept(
                event(4, SubscriptionEventKind::Trigger, "current callback"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        fresh_accepted.scheduling.unwrap();
        assert!(attempts.load(Ordering::SeqCst) > before_fresh_accept);

        assert!(
            matches!(absent_accept, Err(SessionHostError::Unregistered)),
            "old accept must refuse at the registration boundary while absent: {absent_accept:?}"
        );
        assert!(
            matches!(absent_rescan, Err(SessionHostError::Unregistered)),
            "old rescan must refuse at the registration boundary while absent: {absent_rescan:?}"
        );
        assert!(
            matches!(rebound_accept, Err(SessionHostError::Unregistered)),
            "identical rebinding must not revive old accept: {rebound_accept:?}"
        );
        assert!(
            matches!(rebound_rescan, Err(SessionHostError::Unregistered)),
            "identical rebinding must not revive old rescan: {rebound_rescan:?}"
        );
        assert_eq!(
            after_absent_accept, before_absent_accept,
            "old accept must not attempt store access while absent"
        );
        assert_eq!(
            after_absent_rescan, after_absent_accept,
            "old rescan must not attempt store access while absent"
        );
        assert_eq!(
            after_rebound_accept, before_rebound_accept,
            "old accept must not attempt store access after rebinding"
        );
        assert_eq!(
            after_rebound_rescan, after_rebound_accept,
            "old rescan must not attempt store access after rebinding"
        );
        assert_eq!(absent_durable, retained);
        assert_eq!(rebound_durable, retained);
        assert_eq!(after_absent_stats, absent_stats);
        assert_eq!(after_rebound_stats, rebound_stats);
        assert_eq!(fixture.inbox().inspect(&subscription()).await.unwrap(), relationship);
        assert_eq!(
            fixture.inbox().pending().await.unwrap(),
            vec![accepted.receipt, fresh_accepted.receipt]
        );
        assert_eq!(source.activations.get(), 0);
        assert!(source.applied.borrow().is_empty());
        assert!(fixture.resumed.requests.lock().unwrap().is_empty());
        assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.watch.live.load(Ordering::SeqCst), 0);
        let state = WorkerInbox::new(memory, fixture.binding.journal.clone())
            .reconnect()
            .await
            .unwrap();
        assert_eq!(state.inputs().len(), 1);
        assert_eq!(state.pending_inputs().count(), 0);
        assert_eq!(service.stats().active_workers, 0);
        service.shutdown().await.unwrap();
    });
}

#[test]
fn surviving_subscription_ingress_does_not_retain_an_unregistered_store_handle() {
    block_on(async {
        let memory = Arc::new(MemoryJournalStore::default());
        let fixture = Fixture::seed(memory.clone(), 46).await;
        let source = fixture.source();
        let owned_store = Arc::new((*memory).clone());
        let weak_store = Arc::downgrade(&owned_store);
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), owned_store, source.clone())
                .unwrap(),
        );
        let old = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        let retained = memory
            .load(&fixture.binding.journal, LoadBounds::default())
            .await
            .unwrap();
        assert!(weak_store.upgrade().is_some());
        service.unregister(&fixture.binding.session).unwrap();
        let released = weak_store.upgrade().is_none();
        let after = memory
            .load(&fixture.binding.journal, LoadBounds::default())
            .await
            .unwrap();
        assert!(
            released,
            "surviving ingress must not retain the removed registration's outer store Arc"
        );
        assert_eq!(after, retained);
        assert_eq!(service.stats().registered_scopes, 0);
        assert_eq!(service.stats().ready_scopes, 0);
        assert_eq!(service.stats().active_workers, 0);
        assert_eq!(source.activations.get(), 0);
        assert!(fixture.resumed.requests.lock().unwrap().is_empty());
        assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
        drop(old);
        service.shutdown().await.unwrap();
    });
}
