//! Additive asynchronous claim capabilities refuse unsupported backends.

#![allow(clippy::unwrap_used)]
#![cfg(feature = "memory")]

use futures_executor::block_on;
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, RecoveryTarget, Settlement,
    WorkerAdmissionId, WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim, WorkerId,
};
use trogonai_harness_host::journal::{
    JournalCursor, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_host::scope_lifecycle::ScopeStatus;
use trogonai_harness_types::{ContentHash, UnixMillis};

#[derive(Default)]
struct LegacyOnlyHost(MemoryJournalStore);

#[async_trait::async_trait]
impl JournalStore for LegacyOnlyHost {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.0.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.0.append(id, expected, event).await
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.0.checkpoint(id, expected, snapshot).await
    }
    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.0.put_blob(id, digest, bytes).await
    }
    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.0.get_blob(id, digest).await
    }
}

#[async_trait::async_trait]
impl HandoffStore for LegacyOnlyHost {
    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        self.0.scope_status(journal).await
    }
    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.0.prepare_worker_admission(request).await
    }
    async fn admit_worker_admission(&self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        self.0.admit_worker_admission(admission).await
    }
    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.0.worker_admission(journal, id).await
    }
    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.0.claim(request).await
    }
    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.0.claim_terminal(request).await
    }
    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.0.start(claim).await
    }
    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.0.check(claim)
    }
    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.0.check_journal(claim)
    }
    async fn revoked(&self, claim: &WorkerClaim) {
        self.0.revoked(claim).await;
    }
    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.0.recovery_target(claim, proposed).await
    }
    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.0.bound_recovery_target(claim).await
    }
    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.0.settle(claim, outcome).await
    }
    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.0.settlement(claim).await
    }
    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.0.append_claimed(claim, expected, event).await
    }
    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.0.checkpoint_claimed(claim, expected, snapshot).await
    }
}

#[test]
fn default_async_claim_capabilities_refuse_without_changing_existing_authority_or_prefix() {
    block_on(async {
        let store = LegacyOnlyHost::default();
        let id = JournalId::new("default-async-claim").unwrap();
        let claim = store
            .claim(ClaimRequest {
                journal_id: id.clone(),
                worker: WorkerId::new("existing-host").unwrap(),
                predecessor: None,
                deadline: UnixMillis::new(30_000),
                recovery_limit: RecoveryLimit::new(1).unwrap(),
            })
            .await
            .unwrap();
        let before = store.load(&id, LoadBounds::default()).await.unwrap();
        assert_eq!(store.check(&claim), Ok(()));
        for access in [ClaimAccess::Execution, ClaimAccess::Journal] {
            assert_eq!(
                store.confirm_claim(&claim, access).await,
                Err(HandoffError::Unsupported)
            );
            assert_eq!(
                store.load_claimed(&claim, access, LoadBounds::default()).await,
                Err(HandoffError::Unsupported)
            );
        }
        assert_eq!(store.check(&claim), Ok(()));
        assert_eq!(store.load(&id, LoadBounds::default()).await.unwrap(), before);
    });
}
