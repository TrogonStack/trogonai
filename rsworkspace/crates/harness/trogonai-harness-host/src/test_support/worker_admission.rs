//! Worker admission cases every store implementation must pass.
//!
//! A store's own test file implements [`Fixture`] and invokes
//! [`admission_cases!`](crate::admission_cases) to declare one test per case.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::handoff::{
    ClaimRequest, HandoffError, HandoffStore, MAX_WORKER_ADMISSIONS, RecoveryLimit, RecoveryTarget, Settlement,
    WorkerAdmissionId, WorkerAdmissionMetadata, WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus,
    WorkerClaim, WorkerId, worker_admission_fingerprint,
};
use crate::journal::{JournalCursor, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds};
use crate::memory::FixedClock;
use async_trait::async_trait;
use trogonai_harness_types::{ContentHash, UnixMillis};

pub trait Fixture {
    fn store(&self) -> Arc<dyn HandoffStore>;
    fn clock(&self) -> Arc<FixedClock>;
}

pub enum Case {
    PrepareWins,
    ClaimWins,
    RetryConflict,
    ForgedReceipt,
    WrongFingerprint,
    ChangedBeforePrepare,
    ChangedBeforeAdmit,
    ExpiredSource,
    SourceExpiresAfterPrepare,
    DestinationExpires,
    ExhaustedBudget,
    ExistingWorker,
    HistoricalWorker,
    LostPrepareReply,
    LostAdmitReply,
    RetentionBound,
}

fn journal() -> JournalId {
    JournalId::new("atomic-worker-admission").expect("fixture journal")
}

fn request(worker: &str, predecessor: Option<crate::journal::JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: journal(),
        worker: WorkerId::new(worker).expect("worker identity"),
        predecessor,
        deadline: UnixMillis::new(60_000),
        recovery_limit: RecoveryLimit::default(),
    }
}

async fn seed(fixture: &impl Fixture) -> WorkerAdmissionRequest {
    let store = fixture.store();
    let load = store
        .load(&journal(), LoadBounds::default())
        .await
        .expect("real empty store");
    store
        .append(&journal(), load.cursor, b"acknowledged-input")
        .await
        .expect("real durable input");
    let source = store
        .claim(request("source", None))
        .await
        .expect("real current source claim");
    admission(&store, source, "transfer", "destination").await
}

async fn admission(
    store: &Arc<dyn HandoffStore>,
    source: WorkerClaim,
    id: &str,
    worker: &str,
) -> WorkerAdmissionRequest {
    let load = store
        .load(&journal(), LoadBounds::default())
        .await
        .expect("actual acknowledged prefix");
    WorkerAdmissionRequest {
        id: WorkerAdmissionId::new(id).expect("admission identity"),
        destination: request(worker, Some(source.epoch())),
        source,
        expected: load.cursor,
        prefix_fingerprint: worker_admission_fingerprint(&load),
        metadata: WorkerAdmissionMetadata::new(b"admitted-host-profile-and-endpoint".to_vec())
            .expect("bounded metadata"),
    }
}

async fn prepared(store: &Arc<dyn HandoffStore>, request: &WorkerAdmissionRequest) -> WorkerAdmissionReceipt {
    let receipt = store
        .prepare_worker_admission(request.clone())
        .await
        .expect("atomic preparation must acknowledge supported storage");
    assert_eq!(receipt.request(), request);
    assert_eq!(
        store
            .worker_admission(&journal(), &request.id)
            .await
            .expect("retained preparation lookup"),
        Some(WorkerAdmissionStatus::Prepared(receipt.clone()))
    );
    receipt
}

async fn append_input(store: &Arc<dyn HandoffStore>) {
    let load = store
        .load(&journal(), LoadBounds::default())
        .await
        .expect("current prefix");
    store
        .append(&journal(), load.cursor, b"later-acknowledged-input")
        .await
        .expect("actual concurrent native input");
}

async fn effect_once(store: &Arc<dyn HandoffStore>, claim: &WorkerClaim) {
    store.start(claim).await.expect("one durable execution start");
    let load = store
        .load(&journal(), LoadBounds::default())
        .await
        .expect("claimed prefix");
    store
        .append_claimed(claim, load.cursor, b"one-admitted-effect")
        .await
        .expect("actual fenced effect receipt");
    assert_eq!(store.start(claim).await, Err(HandoffError::AlreadyRunning));
    let load = store
        .load(&journal(), LoadBounds::default())
        .await
        .expect("durable effect readback");
    assert_eq!(
        load.events
            .iter()
            .filter(|event| event.as_slice() == b"one-admitted-effect")
            .count(),
        1
    );
}

pub async fn run(case: Case, fixture: &impl Fixture) {
    let mut bound = seed(fixture).await;
    let store = fixture.store();
    match case {
        Case::PrepareWins => {
            let receipt = prepared(&store, &bound).await;
            assert_eq!(
                fixture.store().claim(bound.destination.clone()).await,
                Err(HandoffError::AdmissionRequired)
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
            let destination = fixture
                .store()
                .admit_worker_admission(&receipt)
                .await
                .expect("atomic admitted claim");
            assert_eq!(destination.predecessor(), Some(bound.source.epoch()));
            assert_eq!(fixture.store().check(&bound.source), Err(HandoffError::Fenced));
            assert_eq!(
                fixture
                    .store()
                    .worker_admission(&journal(), &bound.id)
                    .await
                    .expect("admitted readback"),
                Some(WorkerAdmissionStatus::Admitted {
                    admission: receipt,
                    claim: destination.clone()
                })
            );
            effect_once(&fixture.store(), &destination).await;
        }
        Case::ClaimWins => {
            let owner = store
                .claim(bound.destination.clone())
                .await
                .expect("ordinary claim wins serialization");
            assert_eq!(
                fixture.store().prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::Fenced)
            );
            assert_eq!(
                fixture
                    .store()
                    .worker_admission(&journal(), &bound.id)
                    .await
                    .expect("refused late preparation has no authority"),
                None
            );
            assert_eq!(fixture.store().check(&owner), Ok(()));
            effect_once(&fixture.store(), &owner).await;
        }
        Case::RetryConflict => {
            let receipt = prepared(&store, &bound).await;
            assert_eq!(
                fixture.store().prepare_worker_admission(bound.clone()).await,
                Ok(receipt.clone())
            );
            let mut conflict = bound.clone();
            conflict.metadata =
                WorkerAdmissionMetadata::new(b"changed-host-profile".to_vec()).expect("changed metadata");
            assert_eq!(
                fixture.store().prepare_worker_admission(conflict).await,
                Err(HandoffError::AdmissionConflict)
            );
            let mut invocation_conflict = bound.clone();
            invocation_conflict.id = WorkerAdmissionId::new("other-transfer").expect("other transfer identity");
            assert_eq!(
                fixture.store().prepare_worker_admission(invocation_conflict).await,
                Err(HandoffError::AdmissionConflict)
            );
            let owner = fixture
                .store()
                .admit_worker_admission(&receipt)
                .await
                .expect("one atomic destination claim");
            assert_eq!(
                fixture.store().prepare_worker_admission(bound).await,
                Ok(receipt.clone())
            );
            assert_eq!(
                fixture.store().admit_worker_admission(&receipt).await,
                Ok(owner.clone())
            );
            effect_once(&fixture.store(), &owner).await;
        }
        Case::ForgedReceipt => {
            assert_eq!(
                store
                    .admit_worker_admission(&WorkerAdmissionReceipt::confirmed(bound.clone()))
                    .await,
                Err(HandoffError::AdmissionConflict)
            );
            assert_eq!(
                fixture
                    .store()
                    .worker_admission(&journal(), &bound.id)
                    .await
                    .expect("no fabricated admission record"),
                None
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
        }
        Case::WrongFingerprint => {
            bound.prefix_fingerprint = ContentHash::of(b"self-reported-prefix");
            assert_eq!(
                store.prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::AdmissionConflict)
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
            assert_eq!(
                fixture
                    .store()
                    .worker_admission(&journal(), &bound.id)
                    .await
                    .expect("no unverified prefix record"),
                None
            );
        }
        Case::ChangedBeforePrepare => {
            append_input(&store).await;
            assert_eq!(
                store.prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::Fenced)
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
            assert_eq!(
                fixture
                    .store()
                    .load(&journal(), LoadBounds::default())
                    .await
                    .expect("both retained inputs")
                    .events
                    .len(),
                2
            );
        }
        Case::ChangedBeforeAdmit => {
            let receipt = prepared(&store, &bound).await;
            append_input(&fixture.store()).await;
            assert_eq!(
                fixture.store().admit_worker_admission(&receipt).await,
                Err(HandoffError::AdmissionConflict)
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
            assert_eq!(
                fixture.store().claim(bound.destination).await,
                Err(HandoffError::AdmissionRequired)
            );
            assert_eq!(
                fixture
                    .store()
                    .load(&journal(), LoadBounds::default())
                    .await
                    .expect("retained changed prefix")
                    .events
                    .len(),
                2
            );
        }
        Case::ExpiredSource => {
            fixture.clock().advance(Duration::from_millis(60_001));
            assert_eq!(
                store.prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::Deadline)
            );
            assert_eq!(
                fixture
                    .store()
                    .worker_admission(&journal(), &bound.id)
                    .await
                    .expect("no expired preparation"),
                None
            );
        }
        Case::SourceExpiresAfterPrepare => {
            bound.destination.deadline = UnixMillis::new(120_000);
            let receipt = prepared(&store, &bound).await;
            fixture.clock().advance(Duration::from_millis(60_001));
            assert_eq!(
                fixture.store().admit_worker_admission(&receipt).await,
                Err(HandoffError::Deadline)
            );
            assert_eq!(
                fixture
                    .store()
                    .load(&journal(), LoadBounds::default())
                    .await
                    .expect("source epoch retained")
                    .cursor
                    .epoch,
                bound.source.epoch()
            );
        }
        Case::DestinationExpires => {
            bound.destination.deadline = UnixMillis::new(5);
            let receipt = prepared(&store, &bound).await;
            fixture.clock().advance(Duration::from_millis(10));
            assert_eq!(
                fixture.store().admit_worker_admission(&receipt).await,
                Err(HandoffError::Deadline)
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
        }
        Case::ExhaustedBudget => {
            let source = store
                .claim(request("recovered", Some(bound.source.epoch())))
                .await
                .expect("one recovery spent");
            bound = admission(&store, source, "transfer", "destination").await;
            bound.destination.recovery_limit = RecoveryLimit::new(1).expect("one recovery");
            assert_eq!(
                store.prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::RecoveryExhausted)
            );
            bound.destination.deadline = UnixMillis::new(5);
            fixture.clock().advance(Duration::from_millis(10));
            assert_eq!(
                store.prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::Deadline)
            );
            assert_eq!(
                fixture
                    .store()
                    .worker_admission(&journal(), &bound.id)
                    .await
                    .expect("nothing reserved"),
                None
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
        }
        Case::ExistingWorker => {
            bound.destination.worker = bound.source.worker().clone();
            assert_eq!(
                store.prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::AdmissionConflict)
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
        }
        Case::HistoricalWorker => {
            let historical = store
                .claim(request("historical", Some(bound.source.epoch())))
                .await
                .expect("actual retained historical worker identity");
            let source = store
                .claim(request("new-source", Some(historical.epoch())))
                .await
                .expect("new current source");
            bound = admission(&store, source, "transfer", "historical").await;
            assert_eq!(
                store.prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::AdmissionConflict)
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
        }
        Case::LostPrepareReply => {
            let lost = ReplyLoss::new(store.clone());
            lost.prepare.store(true, Ordering::SeqCst);
            assert_eq!(
                lost.prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::Storage(JournalStoreError::Unavailable))
            );
            let retained = fixture
                .store()
                .prepare_worker_admission(bound)
                .await
                .expect("reconcile actual durable preparation after lost reply");
            assert!(!lost.prepare.load(Ordering::SeqCst));
            let owner = fixture
                .store()
                .admit_worker_admission(&retained)
                .await
                .expect("reconciled admission");
            effect_once(&fixture.store(), &owner).await;
        }
        Case::LostAdmitReply => {
            let receipt = prepared(&store, &bound).await;
            let lost = ReplyLoss::new(store.clone());
            lost.admit.store(true, Ordering::SeqCst);
            assert_eq!(
                lost.admit_worker_admission(&receipt).await,
                Err(HandoffError::Storage(JournalStoreError::Unavailable))
            );
            assert_eq!(fixture.store().check(&bound.source), Err(HandoffError::Fenced));
            let owner = fixture
                .store()
                .admit_worker_admission(&receipt)
                .await
                .expect("original admitted epoch after lost reply");
            assert!(!lost.admit.load(Ordering::SeqCst));
            assert_eq!(
                fixture.store().admit_worker_admission(&receipt).await,
                Ok(owner.clone())
            );
            effect_once(&fixture.store(), &owner).await;
        }
        Case::RetentionBound => {
            let first_id = bound.id.clone();
            for index in 0..MAX_WORKER_ADMISSIONS {
                let receipt = prepared(&store, &bound).await;
                let owner = store
                    .admit_worker_admission(&receipt)
                    .await
                    .expect("bounded retained admission");
                store
                    .settle(&owner, Settlement::Completed)
                    .await
                    .expect("completed admission does not discard its identity");
                let source = store
                    .claim(request(&format!("source-{index}"), Some(owner.epoch())))
                    .await
                    .expect("fresh completed-turn source");
                bound = admission(
                    &store,
                    source,
                    &format!("transfer-{}", index + 1),
                    &format!("destination-{}", index + 1),
                )
                .await;
            }
            assert_eq!(
                fixture.store().prepare_worker_admission(bound.clone()).await,
                Err(HandoffError::Storage(JournalStoreError::TooLarge))
            );
            assert_eq!(fixture.store().check(&bound.source), Ok(()));
            assert!(matches!(
                fixture
                    .store()
                    .worker_admission(&journal(), &first_id)
                    .await
                    .expect("old identities must not silently disappear"),
                Some(WorkerAdmissionStatus::Admitted { .. })
            ));
        }
    }
}

struct ReplyLoss {
    inner: Arc<dyn HandoffStore>,
    prepare: AtomicBool,
    admit: AtomicBool,
}

impl ReplyLoss {
    fn new(inner: Arc<dyn HandoffStore>) -> Self {
        Self {
            inner,
            prepare: AtomicBool::new(false),
            admit: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl JournalStore for ReplyLoss {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.inner.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        cursor: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.inner.append(id, cursor, bytes).await
    }
    async fn checkpoint(&self, id: &JournalId, cursor: JournalCursor, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.inner.checkpoint(id, cursor, bytes).await
    }
    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.inner.put_blob(id, digest, bytes).await
    }
    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.inner.get_blob(id, digest).await
    }
}

#[async_trait]
impl HandoffStore for ReplyLoss {
    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        let receipt = self.inner.prepare_worker_admission(request).await?;
        if self.prepare.swap(false, Ordering::SeqCst) {
            return Err(JournalStoreError::Unavailable.into());
        }
        Ok(receipt)
    }
    async fn admit_worker_admission(&self, receipt: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        let claim = self.inner.admit_worker_admission(receipt).await?;
        if self.admit.swap(false, Ordering::SeqCst) {
            return Err(JournalStoreError::Unavailable.into());
        }
        Ok(claim)
    }
    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.inner.worker_admission(journal, id).await
    }
    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.inner.claim(request).await
    }
    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.inner.claim_terminal(request).await
    }
    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.inner.start(claim).await
    }
    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.inner.check(claim)
    }
    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.inner.check_journal(claim)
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
    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.inner.settle(claim, outcome).await
    }
    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.inner.settlement(claim).await
    }
    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        cursor: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.inner.append_claimed(claim, cursor, bytes).await
    }
    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        cursor: JournalCursor,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.inner.checkpoint_claimed(claim, cursor, bytes).await
    }
}

#[macro_export]
macro_rules! admission_cases {
    ($fixture:expr) => {
        #[test]
        fn preparation_excludes_ordinary_claim_atomically() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::PrepareWins,
                &$fixture,
            ));
        }
        #[test]
        fn ordinary_claim_excludes_late_preparation_atomically() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::ClaimWins,
                &$fixture,
            ));
        }
        #[test]
        fn exact_retry_and_identity_conflicts_retain_one_epoch_and_effect() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::RetryConflict,
                &$fixture,
            ));
        }
        #[test]
        fn a_caller_constructed_receipt_does_not_grant_admission() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::ForgedReceipt,
                &$fixture,
            ));
        }
        #[test]
        fn caller_digest_is_verified_against_actual_prefix() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::WrongFingerprint,
                &$fixture,
            ));
        }
        #[test]
        fn changed_prefix_refuses_preparation_without_discarding_work() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::ChangedBeforePrepare,
                &$fixture,
            ));
        }
        #[test]
        fn changed_prefix_refuses_admission_without_source_revival() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::ChangedBeforeAdmit,
                &$fixture,
            ));
        }
        #[test]
        fn expired_source_cannot_prepare_authority() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::ExpiredSource,
                &$fixture,
            ));
        }
        #[test]
        fn source_expiry_between_prepare_and_admit_cannot_grant_authority() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::SourceExpiresAfterPrepare,
                &$fixture,
            ));
        }
        #[test]
        fn destination_expiry_cannot_fence_a_current_source() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::DestinationExpires,
                &$fixture,
            ));
        }
        #[test]
        fn an_expiry_is_refused_before_an_exhausted_budget() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::ExhaustedBudget,
                &$fixture,
            ));
        }
        #[test]
        fn current_worker_identity_cannot_be_reused_as_destination() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::ExistingWorker,
                &$fixture,
            ));
        }
        #[test]
        fn historical_worker_identity_cannot_be_reused_as_destination() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::HistoricalWorker,
                &$fixture,
            ));
        }
        #[test]
        fn lost_prepare_reply_reopens_the_actual_binding() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::LostPrepareReply,
                &$fixture,
            ));
        }
        #[test]
        fn lost_admit_reply_reopens_one_original_claim_and_effect() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::LostAdmitReply,
                &$fixture,
            ));
        }
        #[test]
        fn retained_admission_identities_are_bounded_and_not_evicted() {
            $crate::test_support::block_on($crate::test_support::worker_admission::run(
                $crate::test_support::worker_admission::Case::RetentionBound,
                &$fixture,
            ));
        }
    };
}
