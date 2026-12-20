#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Portable adapter conformance against reopened native stores and real runtimes.

#![cfg(unix)]

#[path = "../examples/support/worker_capacity_host.rs"]
mod host;

#[path = "support/portable_scope_lifecycle_tests.rs"]
mod scope_lifecycle_tests;

use std::cell::Cell;
use std::num::NonZeroU32;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_acp::embedding::SessionRuntime;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_acp::portable_worker_host::{
    FreshWorkerRuntime, HostAdapterError, HostIdentity, HostProfile, HostScopeState, PortableWorkerHost,
    SnapshotFormat, StoreDomain, TransferId,
};
use trogonai_harness_acp::worker_handoff::{WorkerError, WorkerInbox, WorkerSession};
use trogonai_harness_acp::worker_scheduler::{WorkerActivationSource, WorkerBinding};
use trogonai_harness_agent::external_work::{
    DeliveryId, DispatchState, ExternalAcceptance, ExternalAcceptanceId, ExternalLookup, ExternalOperationId,
    ExternalTransport, ExternalTransportError, ProducerId, RegisteredOperation,
};
use trogonai_harness_agent::portable_journal::{
    Journal, JournalEvent, JournalInputId, JournalProgress, JournalToolResult,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, RecoveryTarget, Settlement,
    WorkerAdmissionId, WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim, WorkerId,
};
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_host::memory::{FixedClock, OfflineTransport};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};
use trogonai_harness_types::{ContentHash, PersistedToolStatus, SessionId, ToolCall, ToolCallId, ToolName, UnixMillis};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct GatedFactory {
    inner: Rc<Factory>,
    entered: Cell<bool>,
    released: Cell<bool>,
}

#[async_trait(?Send)]
impl FreshWorkerRuntime<OfflineTransport> for GatedFactory {
    async fn open(&self, binding: &WorkerBinding) -> Result<SessionRuntime<OfflineTransport>, WorkerError> {
        self.entered.set(true);
        futures_util::future::poll_fn(|_| {
            if self.released.get() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        self.inner.open(binding).await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
enum TransferBoundary {
    Reservation = 1,
    Prepared = 2,
    Claim = 3,
    Admitted = 4,
}

#[derive(Clone, Copy)]
#[repr(usize)]
enum ReplyFault {
    Before = 1,
    After = 2,
}

struct ObservedMetadata {
    boundary: TransferBoundary,
    id: JournalId,
    bytes: Vec<u8>,
}

struct FaultStore {
    forward_scope_read: bool,
    native: Arc<DurableJournalStore>,
    boundary: AtomicUsize,
    mode: AtomicUsize,
    trips: AtomicUsize,
    starts: AtomicUsize,
    next_check_is_busy: AtomicBool,
    extend_after_claim: AtomicBool,
    pause_before_publication: AtomicBool,
    publication_waiting: AtomicBool,
    publication_released: AtomicBool,
    observed: Mutex<Vec<ObservedMetadata>>,
}

impl FaultStore {
    fn new(native: Arc<DurableJournalStore>) -> Self {
        Self {
            forward_scope_read: false,
            native,
            boundary: AtomicUsize::new(0),
            mode: AtomicUsize::new(0),
            trips: AtomicUsize::new(0),
            starts: AtomicUsize::new(0),
            next_check_is_busy: AtomicBool::new(false),
            extend_after_claim: AtomicBool::new(false),
            pause_before_publication: AtomicBool::new(false),
            publication_waiting: AtomicBool::new(false),
            publication_released: AtomicBool::new(false),
            observed: Mutex::new(Vec::new()),
        }
    }

    fn with_scope_read(native: Arc<DurableJournalStore>) -> Self {
        Self {
            forward_scope_read: true,
            ..Self::new(native)
        }
    }

    fn arm(&self, boundary: TransferBoundary, mode: ReplyFault) {
        self.mode.store(mode as usize, Ordering::SeqCst);
        self.boundary.store(boundary as usize, Ordering::SeqCst);
    }

    fn take_fault(&self, boundary: TransferBoundary) -> usize {
        if self
            .boundary
            .compare_exchange(boundary as usize, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.trips.fetch_add(1, Ordering::SeqCst);
            self.mode.load(Ordering::SeqCst)
        } else {
            0
        }
    }

    async fn wait_before_publication(&self) {
        if self.pause_before_publication.swap(false, Ordering::SeqCst) {
            self.publication_waiting.store(true, Ordering::SeqCst);
            futures_util::future::poll_fn(|_| {
                if self.publication_released.load(Ordering::SeqCst) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
        }
    }
}

#[async_trait]
impl JournalStore for FaultStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.native.load(id, bounds).await
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let boundary = if id.as_str().starts_with("portable-host-invocation-") {
            Some(TransferBoundary::Reservation)
        } else if id.as_str().starts_with("portable-host-transfer-") {
            Some(if expected.sequence.get() == 0 {
                TransferBoundary::Prepared
            } else {
                TransferBoundary::Admitted
            })
        } else {
            None
        };
        if boundary == Some(TransferBoundary::Reservation) {
            self.wait_before_publication().await;
        }
        let mode = boundary.map_or(0, |boundary| {
            self.observed
                .lock()
                .expect("metadata observation")
                .push(ObservedMetadata {
                    boundary,
                    id: id.clone(),
                    bytes: bytes.to_vec(),
                });
            self.take_fault(boundary)
        });
        if mode == ReplyFault::Before as usize {
            return Err(JournalStoreError::Unavailable);
        }
        let receipt = self.native.append(id, expected, bytes).await?;
        if mode == ReplyFault::After as usize {
            return Err(JournalStoreError::Unavailable);
        }
        Ok(receipt)
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.native.checkpoint(id, expected, snapshot).await
    }

    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.native.put_blob(id, digest, bytes).await
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.native.get_blob(id, digest).await
    }
}

#[async_trait]
impl HandoffStore for FaultStore {
    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        self.native.confirm_claim(claim, access).await
    }

    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        self.native.load_claimed(claim, access, bounds).await
    }

    async fn scope_status(
        &self,
        journal: &JournalId,
    ) -> Result<trogonai_harness_host::scope_lifecycle::ScopeStatus, HandoffError> {
        if self.forward_scope_read {
            self.native.scope_status(journal).await
        } else {
            Err(HandoffError::Unsupported)
        }
    }

    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.wait_before_publication().await;
        self.native.prepare_worker_admission(request).await
    }

    async fn admit_worker_admission(&self, receipt: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        let mode = self.take_fault(TransferBoundary::Claim);
        if mode == ReplyFault::Before as usize {
            return Err(JournalStoreError::Unavailable.into());
        }
        let claim = self.native.admit_worker_admission(receipt).await?;
        if self.extend_after_claim.swap(false, Ordering::SeqCst) {
            WorkerInbox::new(self.native.clone(), claim.journal_id().clone())
                .enqueue(
                    JournalInputId::new("arrived-after-owner-cas").expect("input identity"),
                    "durable input after atomic ownership and phase, before audit completion",
                    &[],
                )
                .await
                .expect("actual input after atomic claim and phase acknowledgement");
        }
        if mode == ReplyFault::After as usize {
            return Err(JournalStoreError::Unavailable.into());
        }
        Ok(claim)
    }

    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.native.worker_admission(journal, id).await
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        let mode = self.take_fault(TransferBoundary::Claim);
        if mode == ReplyFault::Before as usize {
            return Err(JournalStoreError::Unavailable.into());
        }
        let receipt = self.native.claim(request).await?;
        if self.extend_after_claim.swap(false, Ordering::SeqCst) {
            WorkerInbox::new(self.native.clone(), receipt.journal_id().clone())
                .enqueue(
                    JournalInputId::new("arrived-after-owner-cas").expect("input identity"),
                    "durable input at the claim boundary",
                    &[],
                )
                .await
                .expect("actual native input extension after ownership acquisition");
        }
        if mode == ReplyFault::After as usize {
            return Err(JournalStoreError::Unavailable.into());
        }
        Ok(receipt)
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.native.claim_terminal(request).await
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.native.start(claim).await?;
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        if self.next_check_is_busy.swap(false, Ordering::SeqCst) {
            return Err(JournalStoreError::Unavailable.into());
        }
        self.native.check(claim)
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.native.check_journal(claim)
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        self.native.revoked(claim).await;
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.native.recovery_target(claim, proposed).await
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.native.bound_recovery_target(claim).await
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.native.settle(claim, outcome).await
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.native.settlement(claim).await
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        if claim.worker().as_str() == "source-worker" {
            self.wait_before_publication().await;
        }
        self.native.append_claimed(claim, expected, event).await
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.native.checkpoint_claimed(claim, expected, snapshot).await
    }
}

struct Factory {
    model: Arc<host::ScriptedModel>,
    clock: Arc<FixedClock>,
    opens: Cell<usize>,
}

#[async_trait(?Send)]
impl FreshWorkerRuntime<OfflineTransport> for Factory {
    async fn open(&self, _binding: &WorkerBinding) -> Result<SessionRuntime<OfflineTransport>, WorkerError> {
        self.opens.set(self.opens.get() + 1);
        host::runtime(self.model.clone(), self.clock.clone(), 91)
            .await
            .map_err(WorkerError::Admission)
    }
}

struct Fixture {
    path: PathBuf,
    clock: Arc<FixedClock>,
    factory: Rc<Factory>,
    binding: WorkerBinding,
}

impl Fixture {
    async fn new() -> Self {
        let root = std::fs::canonicalize(std::env::temp_dir()).expect("native temporary root");
        let path = loop {
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("trogonai-portable-host-{}-{sequence}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("private fixture directory: {error}"),
            }
        };
        let clock = Arc::new(FixedClock::new());
        let factory = Rc::new(Factory {
            model: Arc::new(host::ScriptedModel::default()),
            clock: clock.clone(),
            opens: Cell::new(0),
        });
        let runtime = host::runtime(factory.model.clone(), clock.clone(), 91)
            .await
            .expect("host-established canonical session");
        let binding = WorkerBinding {
            session: runtime.id().clone(),
            journal: JournalId::new("portable-host-session").expect("fixed journal scope"),
        };
        drop(runtime);
        Self {
            path,
            clock,
            factory,
            binding,
        }
    }

    fn store(&self) -> Arc<DurableJournalStore> {
        Arc::new(
            DurableJournalStore::new(
                PrivateStore::new(open_private_dir(&self.path).expect("independent native root")),
                self.clock.clone(),
                Arc::new(BlockingTimer),
                CancelToken::new(),
                DurableJournalLimits::default(),
            )
            .expect("bounded native journal"),
        )
    }

    fn profile(&self, name: &str) -> HostProfile {
        HostProfile {
            identity: HostIdentity::new(name).expect("host identity"),
            store_domain: StoreDomain::new("local-shared-store").expect("admitted store domain"),
            snapshot_format: SnapshotFormat::portable_journal(),
            endpoint_binding: ContentHash::of(b"admitted-callback-and-provider-binding"),
        }
    }

    fn request(&self, worker: &str, predecessor: Option<JournalEpoch>) -> ClaimRequest {
        ClaimRequest {
            journal_id: self.binding.journal.clone(),
            worker: WorkerId::new(worker).expect("worker identity"),
            predecessor,
            deadline: UnixMillis::new(60_000),
            recovery_limit: RecoveryLimit::default(),
        }
    }

    fn adapter(
        &self,
        profile: HostProfile,
        request: ClaimRequest,
        state: HostScopeState,
    ) -> PortableWorkerHost<OfflineTransport> {
        PortableWorkerHost::new(
            profile,
            self.binding.clone(),
            state,
            request,
            self.store(),
            self.factory.clone(),
        )
    }

    async fn enqueue(&self, identity: &str) {
        WorkerInbox::new(self.store(), self.binding.journal.clone())
            .enqueue(
                JournalInputId::new(identity).expect("input identity"),
                "run only under fresh admitted host authority",
                &[],
            )
            .await
            .expect("acknowledged native queued input");
    }

    async fn source(&self) -> (PortableWorkerHost<OfflineTransport>, WorkerClaim) {
        let request = self.request("source-worker", None);
        let claim = self
            .store()
            .claim(request.clone())
            .await
            .expect("real durable source claim");
        (
            self.adapter(self.profile("source"), request, HostScopeState::Active),
            claim,
        )
    }

    async fn pending(&self) -> usize {
        WorkerInbox::new(self.store(), self.binding.journal.clone())
            .reconnect()
            .await
            .expect("reopened native journal")
            .pending_inputs()
            .count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            if std::thread::panicking() {
                eprintln!("portable host fixture cleanup failed: {error}");
            } else {
                panic!("portable host fixture cleanup failed: {error}");
            }
        }
    }
}

fn transfer() -> TransferId {
    TransferId::new("relocate-once").expect("transfer identity")
}

async fn run(worker: WorkerSession<OfflineTransport>) {
    assert_eq!(
        worker
            .run()
            .await
            .expect("real worker turn admission")
            .await
            .expect("real worker turn settlement"),
        Settlement::Completed
    );
}

#[test]
fn a_recreated_adapter_reopens_the_same_on_disk_invocation_without_a_duplicate_model_effect() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("queued-before-restart").await;
        let request = fixture.request("restart-worker", None);
        let adapter = fixture.adapter(fixture.profile("host"), request.clone(), HostScopeState::Active);
        assert_eq!(fixture.factory.opens.get(), 0);
        let worker = adapter.reopen().await.expect("fresh runtime and durable claim");
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.factory.opens.get(), 1);
        run(worker).await;
        drop(adapter);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.pending().await, 0);

        let recreated = fixture.adapter(fixture.profile("host"), request, HostScopeState::Active);
        let worker = recreated.reopen().await.expect("exact invocation retry after restart");
        assert_eq!(
            worker.settlement().await.expect("durable outcome"),
            Some(Settlement::Completed)
        );
        run(worker).await;
        assert_eq!(fixture.factory.opens.get(), 2);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn a_running_turn_outlives_a_claim_check_that_found_the_journal_busy() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("queued-before-contention").await;
        let store = Arc::new(FaultStore::with_scope_read(fixture.store()));
        let host = PortableWorkerHost::new(
            fixture.profile("host"),
            fixture.binding.clone(),
            HostScopeState::Active,
            fixture.request("contended-worker", None),
            store.clone(),
            fixture.factory.clone(),
        );
        let worker = host.reopen().await.expect("fresh runtime and durable claim");
        let turn = worker.run().await.expect("real worker turn admission");
        store.next_check_is_busy.store(true, Ordering::SeqCst);
        assert_eq!(
            turn.await.expect("a busy journal does not revoke the claim"),
            Settlement::Completed
        );
        assert!(!store.next_check_is_busy.load(Ordering::SeqCst));
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn a_shared_store_transfer_fences_the_source_before_a_fresh_destination_runs_pending_work() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("retained-work").await;
        let (source, claim) = fixture.source().await;
        let request = fixture.request("destination-worker", Some(claim.epoch()));
        let intent = source
            .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request.clone())
            .await
            .expect("acknowledged transfer bound to actual prefix");
        assert_eq!(fixture.store().check(&claim), Ok(()));
        assert_eq!(fixture.pending().await, 1);
        drop(source);

        let destination = fixture.adapter(fixture.profile("destination"), request.clone(), HostScopeState::Active);
        let worker = destination
            .receive_transfer(&intent)
            .await
            .expect("fresh destination ownership");
        assert_eq!(worker.claim_receipt().predecessor(), Some(claim.epoch()));
        assert_eq!(fixture.store().check(&claim), Err(HandoffError::Fenced));
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        run(worker).await;
        drop(destination);
        let recreated = fixture.adapter(fixture.profile("destination"), request, HostScopeState::Active);
        run(recreated
            .receive_transfer(&intent)
            .await
            .expect("exact relocated receipt retry"))
        .await;
        assert_eq!(fixture.pending().await, 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
    });
}

async fn refused_profile(mut change: impl FnMut(&mut HostProfile), expected: fn(&HostAdapterError) -> bool) {
    let fixture = Fixture::new().await;
    fixture.enqueue("preserved-input").await;
    let (source, claim) = fixture.source().await;
    let before = fixture
        .store()
        .load(&fixture.binding.journal, LoadBounds::default())
        .await
        .expect("source prefix")
        .cursor;
    let mut target = fixture.profile("destination");
    change(&mut target);
    let result = source
        .prepare_transfer(
            &claim,
            transfer(),
            target,
            fixture.request("destination-worker", Some(claim.epoch())),
        )
        .await;
    assert!(
        result.as_ref().err().is_some_and(expected),
        "unexpected relocation admission: {result:?}"
    );
    assert_eq!(
        fixture
            .store()
            .load(&fixture.binding.journal, LoadBounds::default())
            .await
            .expect("unchanged source prefix")
            .cursor,
        before
    );
    assert_eq!(fixture.store().check(&claim), Ok(()));
    assert_eq!(fixture.factory.opens.get(), 0);
    assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.pending().await, 1);
}

#[test]
fn incompatible_snapshot_admission_preserves_the_source_and_queued_work() {
    block_on(refused_profile(
        |profile| profile.snapshot_format.version = NonZeroU32::new(2).expect("unsupported version"),
        |error| matches!(error, HostAdapterError::IncompatibleSnapshot),
    ));
}

#[test]
fn incompatible_endpoint_admission_cannot_retarget_an_owned_operation() {
    block_on(refused_profile(
        |profile| profile.endpoint_binding = ContentHash::of(b"unadmitted-endpoint"),
        |error| matches!(error, HostAdapterError::IncompatibleEndpoint),
    ));
}

#[test]
fn cross_store_import_is_explicitly_unsupported_without_source_fencing() {
    block_on(refused_profile(
        |profile| profile.store_domain = StoreDomain::new("different-store-domain").expect("other domain"),
        |error| matches!(error, HostAdapterError::CrossStoreUnsupported),
    ));
}

#[test]
fn an_expired_source_cannot_prepare_destination_authority() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("expired-owner-input").await;
        let (source, claim) = fixture.source().await;
        fixture.clock.advance(Duration::from_millis(60_001));
        let mut request = fixture.request("destination-worker", Some(claim.epoch()));
        request.deadline = UnixMillis::new(120_000);
        assert!(matches!(
            source
                .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request)
                .await,
            Err(HostAdapterError::Handoff(HandoffError::Deadline))
        ));
        assert_eq!(fixture.factory.opens.get(), 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.pending().await, 1);
    });
}

#[test]
fn an_expired_destination_request_cannot_fence_a_current_source() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("retained-input").await;
        let (source, claim) = fixture.source().await;
        let mut request = fixture.request("destination-worker", Some(claim.epoch()));
        request.deadline = UnixMillis::new(5);
        let intent = source
            .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request.clone())
            .await
            .expect("prepared before destination expiry");
        fixture.clock.advance(Duration::from_millis(10));
        let destination = fixture.adapter(fixture.profile("destination"), request, HostScopeState::Active);
        assert!(matches!(
            destination.receive_transfer(&intent).await,
            Err(HostAdapterError::Handoff(
                HandoffError::Invalid | HandoffError::Deadline
            ))
        ));
        assert_eq!(fixture.store().check(&claim), Ok(()));
        assert_eq!(fixture.pending().await, 1);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn a_superseded_source_cannot_prepare_another_destination_invocation() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("retained-input").await;
        let (source, claim) = fixture.source().await;
        let successor = fixture
            .store()
            .claim(fixture.request("current-owner", Some(claim.epoch())))
            .await
            .expect("real successor authority");
        assert!(matches!(
            source
                .prepare_transfer(
                    &claim,
                    transfer(),
                    fixture.profile("destination"),
                    fixture.request("destination-worker", Some(claim.epoch())),
                )
                .await,
            Err(HostAdapterError::Handoff(HandoffError::Fenced))
        ));
        assert_eq!(fixture.store().check(&successor), Ok(()));
        assert_eq!(fixture.pending().await, 1);
        assert_eq!(fixture.factory.opens.get(), 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn an_expired_destination_receipt_cannot_resume_effects_on_transfer_retry() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("retained-input").await;
        let (source, claim) = fixture.source().await;
        let mut request = fixture.request("destination-worker", Some(claim.epoch()));
        request.deadline = UnixMillis::new(5);
        let intent = source
            .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request.clone())
            .await
            .expect("current source prepares transfer");
        let destination = fixture.adapter(fixture.profile("destination"), request.clone(), HostScopeState::Active);
        let worker = destination
            .receive_transfer(&intent)
            .await
            .expect("destination claimed before expiry");
        drop(worker);
        drop(destination);
        fixture.clock.advance(Duration::from_millis(10));
        let destination = fixture.adapter(fixture.profile("destination"), request, HostScopeState::Active);
        assert!(matches!(
            destination.receive_transfer(&intent).await,
            Err(HostAdapterError::Handoff(HandoffError::Deadline)
                | HostAdapterError::Worker(WorkerError::Handoff(HandoffError::Deadline)))
        ));
        assert_eq!(fixture.store().check(&claim), Err(HandoffError::Fenced));
        assert_eq!(fixture.pending().await, 1);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
    });
}

async fn refused_scope(state: HostScopeState, expected: fn(&HostAdapterError) -> bool) {
    let fixture = Fixture::new().await;
    fixture.enqueue("retained-input").await;
    let before = fixture
        .store()
        .load(&fixture.binding.journal, LoadBounds::default())
        .await
        .expect("source prefix")
        .cursor;
    let adapter = fixture.adapter(fixture.profile("host"), fixture.request("worker", None), state);
    let result = adapter.reopen().await;
    assert!(result.as_ref().err().is_some_and(expected));
    assert_eq!(
        fixture
            .store()
            .load(&fixture.binding.journal, LoadBounds::default())
            .await
            .expect("unchanged queued prefix")
            .cursor,
        before
    );
    assert_eq!(fixture.factory.opens.get(), 0);
    assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.pending().await, 1);
}

#[test]
fn a_recreated_stopped_scope_keeps_work_durable_without_opening_a_runtime() {
    block_on(refused_scope(HostScopeState::Stopped, |error| {
        matches!(error, HostAdapterError::Stopped)
    }));
}

#[test]
fn a_recreated_closed_scope_cannot_be_reopened_by_an_activation_hint() {
    block_on(refused_scope(HostScopeState::Closed, |error| {
        matches!(error, HostAdapterError::Closed)
    }));
}

#[test]
fn a_scheduler_binding_mismatch_cannot_open_a_runtime_or_claim_a_journal() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("retained-input").await;
        let adapter = fixture.adapter(
            fixture.profile("host"),
            fixture.request("worker", None),
            HostScopeState::Active,
        );
        let foreign = WorkerBinding {
            session: SessionId::new("unregistered-session").expect("other session"),
            journal: fixture.binding.journal.clone(),
        };
        let result = WorkerActivationSource::activate(&adapter, &foreign).await;
        assert!(matches!(result, Err(WorkerError::Admission(message)) if message.contains("binding mismatch")));
        assert_eq!(fixture.factory.opens.get(), 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.pending().await, 1);
    });
}

#[test]
fn a_source_claim_for_another_journal_cannot_authorize_a_transfer() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("retained-input").await;
        let (source, claim) = fixture.source().await;
        let mut foreign_request = fixture.request("foreign-worker", None);
        foreign_request.journal_id = JournalId::new("unrelated-journal").expect("other scope");
        let foreign_claim = fixture
            .store()
            .claim(foreign_request)
            .await
            .expect("real unrelated scope authority");
        assert!(matches!(
            source
                .prepare_transfer(
                    &foreign_claim,
                    transfer(),
                    fixture.profile("destination"),
                    fixture.request("destination-worker", Some(foreign_claim.epoch())),
                )
                .await,
            Err(HostAdapterError::BindingMismatch)
        ));
        assert_eq!(fixture.store().check(&claim), Ok(()));
        assert_eq!(fixture.store().check(&foreign_claim), Ok(()));
        assert_eq!(fixture.pending().await, 1);
        assert_eq!(fixture.factory.opens.get(), 0);
    });
}

#[test]
fn a_runtime_factory_cannot_replace_the_admitted_canonical_session() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("retained-input").await;
        let before = fixture
            .store()
            .load(&fixture.binding.journal, LoadBounds::default())
            .await
            .expect("source prefix")
            .cursor;
        let mut binding = fixture.binding.clone();
        binding.session = SessionId::new("unrelated-canonical-session").expect("other session");
        let adapter = PortableWorkerHost::new(
            fixture.profile("host"),
            binding,
            HostScopeState::Active,
            fixture.request("worker", None),
            fixture.store(),
            fixture.factory.clone(),
        );
        assert!(matches!(adapter.reopen().await, Err(HostAdapterError::BindingMismatch)));
        assert_eq!(
            fixture
                .store()
                .load(&fixture.binding.journal, LoadBounds::default())
                .await
                .expect("unclaimed source prefix")
                .cursor,
            before
        );
        assert_eq!(fixture.factory.opens.get(), 1);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.pending().await, 1);
    });
}

#[test]
fn self_reported_store_domain_equality_cannot_admit_an_unrelated_native_store() {
    block_on(async {
        let source_fixture = Fixture::new().await;
        source_fixture.enqueue("source-input").await;
        let (source, claim) = source_fixture.source().await;
        let request = source_fixture.request("destination-worker", Some(claim.epoch()));
        let intent = source
            .prepare_transfer(
                &claim,
                transfer(),
                source_fixture.profile("destination"),
                request.clone(),
            )
            .await
            .expect("real source transfer");
        let unrelated = Fixture::new().await;
        let destination = unrelated.adapter(source_fixture.profile("destination"), request, HostScopeState::Active);
        assert!(matches!(
            destination.receive_transfer(&intent).await,
            Err(HostAdapterError::BindingMismatch | HostAdapterError::Handoff(HandoffError::Fenced))
        ));
        assert_eq!(source_fixture.store().check(&claim), Ok(()));
        assert_eq!(unrelated.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(source_fixture.pending().await, 1);
    });
}

#[test]
fn a_transfer_identity_retries_exactly_and_conflicts_after_its_acknowledged_prefix_changes() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("first").await;
        let (source, claim) = fixture.source().await;
        let request = fixture.request("destination-worker", Some(claim.epoch()));
        let intent = source
            .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request.clone())
            .await
            .expect("first exact transfer intent");
        drop(source);
        let source = fixture.adapter(
            fixture.profile("source"),
            fixture.request("source-worker", None),
            HostScopeState::Active,
        );
        assert_eq!(
            source
                .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request.clone())
                .await
                .expect("reopened exact transfer retry"),
            intent
        );
        fixture.enqueue("changed-prefix").await;
        assert!(matches!(
            source
                .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request)
                .await,
            Err(HostAdapterError::TransferConflict)
        ));
        assert_eq!(fixture.store().check(&claim), Ok(()));
        assert_eq!(fixture.pending().await, 2);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
    });
}

struct RemoteService {
    producer: ProducerId,
    dispatches: AtomicUsize,
}

#[async_trait(?Send)]
impl ExternalTransport for RemoteService {
    fn producer(&self) -> &ProducerId {
        &self.producer
    }

    async fn dispatch(&self, operation: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        Ok(ExternalAcceptance {
            producer: self.producer.clone(),
            operation: operation.id.clone(),
            request_digest: operation.request_digest,
            id: ExternalAcceptanceId::new("retained-service-acceptance").expect("acceptance identity"),
        })
    }

    async fn lookup(&self, _operation: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        Ok(ExternalLookup::Unknown)
    }
}

#[test]
fn an_external_completion_survives_relocation_and_recreated_runtimes_without_remote_redispatch() {
    block_on(async {
        let fixture = Fixture::new().await;
        let service = RemoteService {
            producer: ProducerId::new("admitted-remote-service").expect("producer identity"),
            dispatches: AtomicUsize::new(0),
        };
        let operation = RegisteredOperation {
            id: ExternalOperationId::new("retained-operation").expect("operation identity"),
            call: ToolCall::local(
                ToolCallId::new("retained-call").expect("call identity"),
                ToolName::new("remote_status").expect("tool identity"),
                "{}".to_owned(),
            ),
            request_digest: ContentHash::of(b"exact-admitted-remote-request"),
        };
        let saved: serde_json::Value = serde_json::from_str(include_str!(
            "../../trogonai-harness-agent/tests/fixtures/portable_journal/libtrogonai-journal-v1.json"
        ))
        .expect("portable journal fixture");
        let checkpoint = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(
            &saved["plain"]["events"][0]["data"],
        )
        .expect("real journal recovery checkpoint");
        let mut journal = Journal::open(fixture.store(), fixture.binding.journal.clone())
            .await
            .expect("native journal");
        journal
            .append(JournalEvent::TurnProgress(Box::new(JournalProgress {
                checkpoint,
                placed: Vec::new(),
                model: None,
                turn_id: None,
            })))
            .await
            .expect("durable open turn");
        journal
            .append(JournalEvent::ToolIntent(vec![operation.call.clone()]))
            .await
            .expect("durable tool intent");
        drop(journal);
        let (source, claim) = fixture.source().await;
        let inbox = ExternalInbox::new(
            fixture.store(),
            fixture.binding.journal.clone(),
            service.producer.clone(),
        );
        inbox
            .register(&claim, operation.clone())
            .await
            .expect("registered owned operation");
        assert!(matches!(
            inbox
                .dispatch(&claim, &operation.id, &service)
                .await
                .expect("real transport dispatch"),
            DispatchState::Accepted(_)
        ));
        assert_eq!(service.dispatches.load(Ordering::SeqCst), 1);
        let request = fixture.request("destination-worker", Some(claim.epoch()));
        let intent = source
            .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request.clone())
            .await
            .expect("pending operation transfer");
        drop(source);
        drop(inbox);
        let destination = fixture.adapter(fixture.profile("destination"), request.clone(), HostScopeState::Active);
        let worker = destination
            .receive_transfer(&intent)
            .await
            .expect("fresh destination resources");
        let successor = worker.claim_receipt().clone();
        drop(worker);
        drop(destination);
        assert_eq!(fixture.store().check(&claim), Err(HandoffError::Fenced));
        let inbox = ExternalInbox::new(
            fixture.store(),
            fixture.binding.journal.clone(),
            service.producer.clone(),
        );
        let receipt = inbox
            .accept(
                &operation.id,
                DeliveryId::new("terminal-delivery").expect("delivery identity"),
                JournalToolResult::new(
                    operation.call.id.clone(),
                    operation.call.name.clone(),
                    PersistedToolStatus::Success,
                    "remote completed once".to_owned(),
                    Vec::new(),
                ),
            )
            .await
            .expect("callback after original resources are gone");
        inbox
            .apply_result(&successor, &receipt)
            .await
            .expect("apply once under fresh authority");
        let destination = fixture.adapter(fixture.profile("destination"), request, HostScopeState::Active);
        run(destination
            .receive_transfer(&intent)
            .await
            .expect("recreated runtime with completed external input"))
        .await;
        assert_eq!(
            inbox
                .dispatch_status(&operation.id)
                .await
                .expect("retained operation completion"),
            DispatchState::Completed
        );
        assert!(inbox.dispatch(&claim, &operation.id, &service).await.is_err());
        assert_eq!(service.dispatches.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
    });
}

fn adapter_with(
    fixture: &Fixture,
    profile: HostProfile,
    request: ClaimRequest,
    store: Arc<dyn HandoffStore>,
    factory: Rc<dyn FreshWorkerRuntime<OfflineTransport>>,
) -> PortableWorkerHost<OfflineTransport> {
    PortableWorkerHost::new(
        profile,
        fixture.binding.clone(),
        HostScopeState::Active,
        request,
        store,
        factory,
    )
}

async fn reopen_reservation_race(competing_profile: bool) {
    let fixture = Fixture::new().await;
    fixture.enqueue("retained-racing-input").await;
    let (source, claim) = fixture.source().await;
    let request = fixture.request("destination-worker", Some(claim.epoch()));
    let gate = Rc::new(GatedFactory {
        inner: fixture.factory.clone(),
        entered: Cell::new(false),
        released: Cell::new(false),
    });
    let profile = fixture.profile(if competing_profile {
        "competing-destination"
    } else {
        "destination"
    });
    let destination = adapter_with(&fixture, profile, request.clone(), fixture.store(), gate.clone());
    let mut opening = Box::pin(destination.reopen());
    assert!(matches!(
        opening
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref())),
        Poll::Pending
    ));
    assert!(
        gate.entered.get(),
        "reopen must have observed no reservation and reached the fresh runtime boundary"
    );
    assert_eq!(fixture.store().check(&claim), Ok(()));
    let intent = source
        .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request.clone())
        .await
        .expect("actual native reservation published while reopen is paused");
    assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
    gate.released.set(true);
    let returned_runnable = match opening.await {
        Ok(worker) => {
            run(worker).await;
            true
        }
        Err(HostAdapterError::Unavailable | HostAdapterError::BindingMismatch) => false,
        Err(error) => panic!("unexpected race refusal: {error}"),
    };
    assert_eq!(
        fixture.factory.model.requests.load(Ordering::SeqCst),
        0,
        "a reservation created during factory admission must prevent any provider effect before matching Admitted evidence"
    );
    assert!(
        !returned_runnable,
        "normal reopen must not bypass a newly Prepared transfer"
    );
    assert_eq!(fixture.pending().await, 1);
    let matching = fixture.adapter(fixture.profile("destination"), request, HostScopeState::Active);
    run(matching
        .receive_transfer(&intent)
        .await
        .expect("explicit matching transfer can complete after race refusal"))
    .await;
    assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.pending().await, 0);
}

#[test]
fn normal_reopen_cannot_bypass_a_reservation_published_while_its_factory_is_paused() {
    block_on(reopen_reservation_race(false));
}

#[test]
fn a_competing_profile_cannot_claim_through_normal_reopen_after_another_profile_is_reserved() {
    block_on(reopen_reservation_race(true));
}

async fn transfer_reply_fault(boundary: TransferBoundary, mode: ReplyFault) {
    let fixture = Fixture::new().await;
    fixture.enqueue("input-before-reply-loss").await;
    let (_, source_claim) = fixture.source().await;
    let store = Arc::new(FaultStore::with_scope_read(fixture.store()));
    let source = adapter_with(
        &fixture,
        fixture.profile("source"),
        fixture.request("source-worker", None),
        store.clone(),
        fixture.factory.clone(),
    );
    let request = fixture.request("destination-worker", Some(source_claim.epoch()));
    let destination = adapter_with(
        &fixture,
        fixture.profile("destination"),
        request.clone(),
        store.clone(),
        fixture.factory.clone(),
    );
    let preparation_fault = matches!(boundary, TransferBoundary::Reservation | TransferBoundary::Prepared);
    let intent = if preparation_fault {
        store.arm(boundary, mode);
        assert!(matches!(
            source
                .prepare_transfer(
                    &source_claim,
                    transfer(),
                    fixture.profile("destination"),
                    request.clone()
                )
                .await,
            Err(HostAdapterError::Handoff(HandoffError::Storage(
                JournalStoreError::Unavailable
            )))
        ));
        None
    } else {
        let intent = source
            .prepare_transfer(
                &source_claim,
                transfer(),
                fixture.profile("destination"),
                request.clone(),
            )
            .await
            .expect("actual native Prepared transfer");
        store.arm(boundary, mode);
        assert!(matches!(
            destination.receive_transfer(&intent).await,
            Err(HostAdapterError::Handoff(HandoffError::Storage(
                JournalStoreError::Unavailable
            )))
        ));
        Some(intent)
    };
    assert_eq!(
        store.trips.load(Ordering::SeqCst),
        1,
        "the requested public storage boundary must actually be faulted"
    );
    assert_eq!(store.starts.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.pending().await, 1);
    let acquired = boundary == TransferBoundary::Admitted
        || (boundary == TransferBoundary::Claim && matches!(mode, ReplyFault::After));
    assert_eq!(
        fixture.store().check(&source_claim),
        if acquired { Err(HandoffError::Fenced) } else { Ok(()) }
    );
    if boundary != TransferBoundary::Claim {
        let (id, observed_bytes) = {
            let observed = store.observed.lock().expect("observed native storage boundary");
            let operation = observed
                .iter()
                .rev()
                .find(|operation| operation.boundary == boundary)
                .expect("faulted operation was actually attempted");
            (operation.id.clone(), operation.bytes.clone())
        };
        let persisted = fixture
            .store()
            .load(&id, LoadBounds::default())
            .await
            .expect("independent native phase readback");
        let expected_events =
            usize::from(boundary == TransferBoundary::Admitted) + usize::from(matches!(mode, ReplyFault::After));
        assert_eq!(persisted.events.len(), expected_events);
        if matches!(mode, ReplyFault::After) {
            assert_eq!(
                persisted.events.last(),
                Some(&observed_bytes),
                "lost reply must follow the actual native acknowledgement"
            );
        }
    }
    drop(source);
    drop(destination);
    let source = fixture.adapter(
        fixture.profile("source"),
        fixture.request("source-worker", None),
        HostScopeState::Active,
    );
    let intent = match intent {
        Some(intent) => intent,
        None => source
            .prepare_transfer(
                &source_claim,
                transfer(),
                fixture.profile("destination"),
                request.clone(),
            )
            .await
            .expect("recreated source reconciles exact durable preparation"),
    };
    let destination = fixture.adapter(fixture.profile("destination"), request.clone(), HostScopeState::Active);
    if boundary == TransferBoundary::Admitted && matches!(mode, ReplyFault::Before) {
        let recovered = destination
            .reopen()
            .await
            .expect("actual atomic Admitted evidence reopens even when its separate audit write was refused");
        assert_eq!(recovered.claim_receipt().predecessor(), Some(source_claim.epoch()));
        drop(recovered);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
    }
    run(destination
        .receive_transfer(&intent)
        .await
        .expect("exact retry reconciles retained phase and claim receipts"))
    .await;
    drop(destination);
    let destination = fixture.adapter(fixture.profile("destination"), request, HostScopeState::Active);
    run(destination
        .receive_transfer(&intent)
        .await
        .expect("recreated settled transfer retry"))
    .await;
    assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.pending().await, 0);
    assert_eq!(fixture.store().check(&source_claim), Err(HandoffError::Fenced));
}

#[test]
fn reservation_write_refusal_keeps_source_current_and_exact_retry_runs_once() {
    block_on(transfer_reply_fault(TransferBoundary::Reservation, ReplyFault::Before));
}

#[test]
fn reservation_reply_loss_reopens_its_actual_native_receipt_and_runs_once() {
    block_on(transfer_reply_fault(TransferBoundary::Reservation, ReplyFault::After));
}

#[test]
fn prepared_write_refusal_retains_the_invocation_reservation_without_early_effects() {
    block_on(transfer_reply_fault(TransferBoundary::Prepared, ReplyFault::Before));
}

#[test]
fn prepared_reply_loss_reconciles_the_exact_native_intent_without_duplicate_execution() {
    block_on(transfer_reply_fault(TransferBoundary::Prepared, ReplyFault::After));
}

#[test]
fn destination_claim_refusal_leaves_source_current_and_work_retained() {
    block_on(transfer_reply_fault(TransferBoundary::Claim, ReplyFault::Before));
}

#[test]
fn destination_claim_reply_loss_retains_the_source_fence_and_reconciles_exactly_once() {
    block_on(transfer_reply_fault(TransferBoundary::Claim, ReplyFault::After));
}

#[test]
fn admitted_write_refusal_keeps_the_source_fenced_and_requires_explicit_reconciliation() {
    block_on(transfer_reply_fault(TransferBoundary::Admitted, ReplyFault::Before));
}

#[test]
fn admitted_reply_loss_uses_actual_native_phase_evidence_without_duplicate_execution() {
    block_on(transfer_reply_fault(TransferBoundary::Admitted, ReplyFault::After));
}

#[test]
fn input_after_atomic_admission_retains_work_and_reopens_current_owner_without_stale_preimage_run() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("original-input").await;
        let (source, claim) = fixture.source().await;
        let request = fixture.request("destination-worker", Some(claim.epoch()));
        let intent = source
            .prepare_transfer(&claim, transfer(), fixture.profile("destination"), request.clone())
            .await
            .expect("acknowledged initial prefix");
        let store = Arc::new(FaultStore::with_scope_read(fixture.store()));
        store.extend_after_claim.store(true, Ordering::SeqCst);
        let destination = adapter_with(
            &fixture,
            fixture.profile("destination"),
            request.clone(),
            store.clone(),
            fixture.factory.clone(),
        );
        assert!(matches!(
            destination.receive_transfer(&intent).await,
            Err(HostAdapterError::TransferConflict)
        ));
        assert!(
            !store.extend_after_claim.load(Ordering::SeqCst),
            "actual ownership acquisition must precede the native input append"
        );
        assert_eq!(fixture.store().check(&claim), Err(HandoffError::Fenced));
        let destination_claim = fixture
            .store()
            .claim(request.clone())
            .await
            .expect("read exact retained destination claim");
        assert_eq!(destination_claim.predecessor(), Some(claim.epoch()));
        assert_eq!(fixture.store().check(&destination_claim), Ok(()));
        assert_eq!(store.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.pending().await, 2);
        drop(destination);
        let destination = fixture.adapter(fixture.profile("destination"), request, HostScopeState::Active);
        assert!(matches!(
            destination.receive_transfer(&intent).await,
            Err(HostAdapterError::TransferConflict)
        ));
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.pending().await, 2);
        run(destination
            .reopen()
            .await
            .expect("actual Admitted authority reopens despite unfinished audit metadata"))
        .await;
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture.pending().await,
            1,
            "later acknowledged input is retained after one admitted turn"
        );
        run(destination.reopen().await.expect("exact settled owner retry")).await;
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.pending().await, 1);
        assert_eq!(fixture.store().check(&claim), Err(HandoffError::Fenced));
    });
}

#[derive(Clone, Copy)]
enum MetadataMutation {
    Current,
    FutureVersion,
    MissingVersion,
    StringVersion,
    UnknownField,
}

async fn metadata_compatibility(mutation: MetadataMutation) {
    let donor = Fixture::new().await;
    donor.enqueue("compatibility-input").await;
    let (_, donor_source_claim) = donor.source().await;
    let observed = Arc::new(FaultStore::with_scope_read(donor.store()));
    let source = adapter_with(
        &donor,
        donor.profile("source"),
        donor.request("source-worker", None),
        observed.clone(),
        donor.factory.clone(),
    );
    let request = donor.request("destination-worker", Some(donor_source_claim.epoch()));
    let intent = source
        .prepare_transfer(
            &donor_source_claim,
            transfer(),
            donor.profile("destination"),
            request.clone(),
        )
        .await
        .expect("genuine acknowledged donor transfer");
    let destination = adapter_with(
        &donor,
        donor.profile("destination"),
        request.clone(),
        observed.clone(),
        donor.factory.clone(),
    );
    let worker = destination
        .receive_transfer(&intent)
        .await
        .expect("genuine donor ownership and admitted phase");
    let donor_destination_claim = worker.claim_receipt().clone();
    drop(worker);
    assert_eq!(donor.factory.model.requests.load(Ordering::SeqCst), 0);
    let artifacts = observed
        .observed
        .lock()
        .expect("observed public metadata writes")
        .iter()
        .map(|artifact| (artifact.boundary, artifact.id.clone(), artifact.bytes.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        artifacts.len(),
        3,
        "fixture must derive metadata from actual reservation, Prepared and Admitted writes"
    );

    let fixture = Fixture::new().await;
    fixture.enqueue("compatibility-input").await;
    assert_eq!(fixture.binding, donor.binding);
    let (_, source_claim) = fixture.source().await;
    assert_eq!(source_claim, donor_source_claim);
    let donor_binding = donor
        .store()
        .worker_admission(
            &donor.binding.journal,
            &WorkerAdmissionId::new("relocate-once").expect("admission identity"),
        )
        .await
        .expect("actual donor admission record")
        .expect("donor retained admission");
    let WorkerAdmissionStatus::Admitted {
        admission: donor_receipt,
        ..
    } = donor_binding
    else {
        panic!("donor authority must actually be admitted");
    };
    let actual_prefix = fixture
        .store()
        .load(&fixture.binding.journal, LoadBounds::default())
        .await
        .expect("fresh local acknowledged prefix");
    let mut local_request = donor_receipt.request().clone();
    local_request.source = source_claim.clone();
    local_request.expected = actual_prefix.cursor;
    local_request.prefix_fingerprint = trogonai_harness_host::handoff::worker_admission_fingerprint(&actual_prefix);
    let local_receipt = fixture
        .store()
        .prepare_worker_admission(local_request)
        .await
        .expect("fresh local atomic preparation, never copied claim authority");
    let destination_claim = fixture
        .store()
        .admit_worker_admission(&local_receipt)
        .await
        .expect("fresh local destination authority, never a copied capability");
    assert_eq!(destination_claim, donor_destination_claim);
    for (boundary, id, mut bytes) in artifacts {
        if boundary != TransferBoundary::Admitted {
            let mut value: serde_json::Value =
                serde_json::from_slice(&bytes).expect("genuine prepared artifact encoding");
            match mutation {
                MetadataMutation::Current => (),
                MetadataMutation::FutureVersion => value["version"] = serde_json::json!(2),
                MetadataMutation::MissingVersion => {
                    value.as_object_mut().expect("metadata object").remove("version");
                }
                MetadataMutation::StringVersion => value["version"] = serde_json::json!("1"),
                MetadataMutation::UnknownField => value["unrecognized_authority_extension"] = serde_json::json!(true),
            }
            bytes = serde_json::to_vec(&value).expect("versioned compatibility fixture");
        }
        let store = fixture.store();
        let prefix = store
            .load(&id, LoadBounds::default())
            .await
            .expect("independently opened native compatibility record");
        store
            .append(&id, prefix.cursor, &bytes)
            .await
            .expect("actual durable compatibility artifact");
    }
    let destination = fixture.adapter(fixture.profile("destination"), request, HostScopeState::Active);
    let returned_runnable = match destination.reopen().await {
        Ok(worker) => {
            run(worker).await;
            true
        }
        Err(HostAdapterError::TransferConflict | HostAdapterError::BindingMismatch | HostAdapterError::Unavailable) => {
            false
        }
        Err(error) => panic!("unexpected metadata compatibility refusal: {error}"),
    };
    let supported = matches!(mutation, MetadataMutation::Current);
    assert_eq!(
        fixture.factory.model.requests.load(Ordering::SeqCst),
        usize::from(supported),
        "future or malformed metadata must not grant a real provider effect merely because matching opaque records include an Admitted marker"
    );
    assert_eq!(returned_runnable, supported);
    assert_eq!(fixture.pending().await, usize::from(!supported));
    assert_eq!(
        fixture.store().check(&source_claim),
        Err(HandoffError::Fenced),
        "format refusal cannot revive a source that was already durably superseded"
    );
}

#[test]
fn matching_current_transfer_metadata_reopens_through_fresh_native_claims() {
    block_on(metadata_compatibility(MetadataMutation::Current));
}

#[test]
fn matching_future_transfer_metadata_cannot_grant_admitted_authority() {
    block_on(metadata_compatibility(MetadataMutation::FutureVersion));
}

#[test]
fn matching_transfer_metadata_without_a_version_cannot_grant_admitted_authority() {
    block_on(metadata_compatibility(MetadataMutation::MissingVersion));
}

#[test]
fn matching_transfer_metadata_with_a_string_version_cannot_grant_admitted_authority() {
    block_on(metadata_compatibility(MetadataMutation::StringVersion));
}

#[test]
fn matching_transfer_metadata_with_an_unknown_field_cannot_grant_admitted_authority() {
    block_on(metadata_compatibility(MetadataMutation::UnknownField));
}

#[test]
fn a_fenced_source_cannot_publish_late_preparation_that_blocks_an_admitted_owner() {
    block_on(async {
        let fixture = Fixture::new().await;
        fixture.enqueue("input-before-late-preparation").await;
        let (_, source_claim) = fixture.source().await;
        let source_store = Arc::new(FaultStore::with_scope_read(fixture.store()));
        source_store.pause_before_publication.store(true, Ordering::SeqCst);
        let source = adapter_with(
            &fixture,
            fixture.profile("source"),
            fixture.request("source-worker", None),
            source_store.clone(),
            fixture.factory.clone(),
        );
        let request = fixture.request("destination-worker", Some(source_claim.epoch()));
        let mut preparing = Box::pin(source.prepare_transfer(
            &source_claim,
            transfer(),
            fixture.profile("destination"),
            request.clone(),
        ));
        assert!(matches!(
            preparing
                .as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref())),
            Poll::Pending
        ));
        assert!(
            source_store.publication_waiting.load(Ordering::SeqCst),
            "source must pass its initial authority/prefix checks and reach actual publication"
        );
        assert_eq!(fixture.store().check(&source_claim), Ok(()));
        assert_eq!(source_store.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);

        let destination_store = Arc::new(FaultStore::with_scope_read(fixture.store()));
        let destination = adapter_with(
            &fixture,
            fixture.profile("destination"),
            request.clone(),
            destination_store.clone(),
            fixture.factory.clone(),
        );
        let worker = destination
            .reopen()
            .await
            .expect("normal host admission completes before any transfer reservation exists");
        let destination_claim = worker.claim_receipt().clone();
        assert_eq!(fixture.store().check(&source_claim), Err(HandoffError::Fenced));
        assert_eq!(fixture.store().check(&destination_claim), Ok(()));
        assert_eq!(fixture.pending().await, 1);
        assert_eq!(destination_store.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 0);

        source_store.publication_released.store(true, Ordering::SeqCst);
        assert!(
            matches!(
                preparing.await,
                Err(HostAdapterError::Handoff(
                    HandoffError::Fenced | HandoffError::Storage(JournalStoreError::Fenced)
                ))
            ),
            "the obsolete source must not acknowledge a successful transfer"
        );
        assert_eq!(
            fixture.store().check(&destination_claim),
            Ok(()),
            "a failed late preparation cannot revive or displace the current owner"
        );
        let observed = source_store
            .observed
            .lock()
            .expect("public native metadata observations")
            .iter()
            .map(|operation| (operation.boundary, operation.id.clone()))
            .collect::<Vec<_>>();
        let mut durable_late_records = Vec::new();
        for (boundary, id) in observed {
            let load = fixture
                .store()
                .load(&id, LoadBounds::default())
                .await
                .expect("independent native readback after obsolete publication");
            durable_late_records.push((boundary, load.events.len()));
        }
        run(worker).await;
        assert_eq!(fixture.factory.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(destination_store.starts.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.pending().await, 0);
        assert_eq!(
            fixture
                .store()
                .settlement(&destination_claim)
                .await
                .expect("actual native completion receipt"),
            Some(Settlement::Completed)
        );
        drop(destination);
        let recreated = fixture.adapter(fixture.profile("destination"), request, HostScopeState::Active);
        let blocked = match recreated.reopen().await {
            Ok(worker) => {
                run(worker).await;
                false
            }
            Err(
                HostAdapterError::Unavailable | HostAdapterError::TransferConflict | HostAdapterError::BindingMismatch,
            ) => true,
            Err(error) => panic!("unexpected current-owner retry refusal: {error}"),
        };
        assert_eq!(
            fixture.factory.model.requests.load(Ordering::SeqCst),
            1,
            "the admitted owner and its exact retry must not duplicate execution"
        );
        assert!(
            !blocked,
            "a source already fenced at publication must not leave ambiguous transfer evidence blocking the durable admitted owner: {durable_late_records:?}"
        );
        assert_eq!(fixture.store().check(&source_claim), Err(HandoffError::Fenced));
    });
}
