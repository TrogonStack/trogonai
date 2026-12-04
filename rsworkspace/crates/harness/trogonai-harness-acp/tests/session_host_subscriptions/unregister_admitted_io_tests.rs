use super::*;
use futures_util::future::LocalBoxFuture;
use futures_util::task::AtomicWaker;
use std::sync::atomic::AtomicBool;
use trogonai_harness_acp::durable_event_replay::{DurableEventCursor, ReplayError};
use trogonai_harness_acp::session_host::{SessionClient, SubscriptionIngress};
use trogonai_harness_acp::worker_scheduler::{SchedulerError, SchedulerStats};
use trogonai_harness_agent::portable_journal::JournalError;
use trogonai_harness_host::handoff::{
    ClaimAccess, RecoveryTarget, WorkerAdmissionId, WorkerAdmissionReceipt, WorkerAdmissionRequest,
    WorkerAdmissionStatus,
};
use trogonai_harness_host::journal::{JournalCursor, JournalLoad, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::scope_lifecycle::ScopeStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boundary {
    BeforeLoad,
    AppendReply,
    RescanAfterAppend,
}

struct IoGate {
    point: Boundary,
    entered: AtomicUsize,
    attempts: AtomicUsize,
    committed: AtomicBool,
    fail_load: AtomicBool,
    fail_load_after_append: AtomicBool,
    released: AtomicBool,
    waker: AtomicWaker,
}

impl IoGate {
    fn new(point: Boundary) -> Arc<Self> {
        Arc::new(Self {
            point,
            entered: AtomicUsize::new(0),
            attempts: AtomicUsize::new(0),
            committed: AtomicBool::new(false),
            fail_load: AtomicBool::new(false),
            fail_load_after_append: AtomicBool::new(false),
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
    gate: Arc<IoGate>,
}

#[async_trait]
impl JournalStore for GatedStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        if self.gate.fail_load.swap(false, Ordering::SeqCst)
            || (self.gate.committed.load(Ordering::SeqCst)
                && self.gate.fail_load_after_append.swap(false, Ordering::SeqCst))
        {
            return Err(JournalStoreError::Unavailable);
        }
        if self.gate.point == Boundary::BeforeLoad
            || (self.gate.point == Boundary::RescanAfterAppend && self.gate.committed.load(Ordering::SeqCst))
        {
            self.gate.pause().await;
        }
        self.memory.load(id, bounds).await
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.gate.attempts.fetch_add(1, Ordering::SeqCst);
        let cursor = self.memory.append(id, expected, bytes).await?;
        self.gate.committed.store(true, Ordering::SeqCst);
        if self.gate.point == Boundary::AppendReply {
            self.gate.pause().await;
        }
        Ok(cursor)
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

type Client = SessionClient<OfflineTransport>;
type Ingress = SubscriptionIngress<OfflineTransport>;
type PublicOperation = for<'a> fn(&'a Client, &'a Ingress, &'a Fixture) -> LocalBoxFuture<'a, ()>;

fn enqueue_followup<'a>(client: &'a Client, _: &'a Ingress, _: &'a Fixture) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        let accepted = client
            .enqueue(
                JournalInputId::new("followup-during-watch").unwrap(),
                "continue the admitted watch",
                &[],
            )
            .await
            .expect("current client completes durable intake");
        assert_eq!(accepted.input, JournalInputId::new("followup-during-watch").unwrap());
        accepted
            .scheduling
            .expect("current registration retains ready hint authority");
    })
}

fn reconnect_history<'a>(client: &'a Client, _: &'a Ingress, _: &'a Fixture) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        let state = client
            .reconnect()
            .await
            .expect("current client reads established history");
        assert_eq!(state.inputs().len(), 1);
        assert!(state.open_turn().is_some());
    })
}

fn replay_observations<'a>(client: &'a Client, _: &'a Ingress, fixture: &'a Fixture) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        let expected = WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone())
            .events_after(&fixture.binding.session, None, ReplayLimit::default())
            .await
            .expect("observe the real committed replay baseline");
        let page = client
            .events_after(None, ReplayLimit::default())
            .await
            .expect("current client replays acknowledged observations");
        assert_eq!(
            page, expected,
            "admitted replay returns the committed baseline without projecting the open turn"
        );
    })
}

fn accept_watch_data<'a>(_: &'a Client, ingress: &'a Ingress, _: &'a Fixture) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        let delivered = event(1, SubscriptionEventKind::Trigger, "configured watch changed");
        let accepted = ingress
            .accept(delivered.clone(), UnixMillis::new(1))
            .await
            .expect("current ingress acknowledges bound callback");
        assert_eq!(accepted.receipt.event, delivered);
        assert_eq!(
            accepted
                .scheduling
                .expect("accepted callback retains scoped discovery authority")
                .queued_scopes,
            1
        );
    })
}

fn rescan_watch<'a>(_: &'a Client, ingress: &'a Ingress, _: &'a Fixture) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        assert_eq!(
            ingress
                .rescan(UnixMillis::new(1))
                .await
                .expect("current ingress inspects bound continuation"),
            RescanReport::default()
        );
    })
}

struct Journey {
    fixture: Fixture,
    sibling: Fixture,
    service: Host,
    client: Client,
    ingress: Ingress,
    sibling_client: Client,
    gate: Arc<IoGate>,
    store: std::sync::Weak<GatedStore>,
    source: std::rc::Weak<Source>,
}

impl Journey {
    async fn seed(boundary: Boundary) -> Self {
        let memory = Arc::new(MemoryJournalStore::default());
        let fixture = Fixture::seed(memory.clone(), 47).await;
        let sibling = Fixture::seed(memory.clone(), 48).await;
        let gate = IoGate::new(boundary);
        let owned_store = Arc::new(GatedStore {
            memory: memory.as_ref().clone(),
            gate: gate.clone(),
        });
        let store = Arc::downgrade(&owned_store);
        let owned_source = fixture.source();
        let source = Rc::downgrade(&owned_source);
        let service = Host::new(bounds());
        let client = service
            .register(fixture.binding.clone(), owned_store, owned_source)
            .unwrap();
        let sibling_client = service
            .register(sibling.binding.clone(), memory, sibling.source())
            .unwrap();
        let ingress = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        Self {
            fixture,
            sibling,
            service,
            client,
            ingress,
            sibling_client,
            gate,
            store,
            source,
        }
    }
}

async fn assert_busy(
    service: &Host,
    fixture: &Fixture,
    source: &std::rc::Weak<Source>,
    store: &std::sync::Weak<GatedStore>,
) {
    let accounting = service.stats();
    assert_eq!(
        accounting.active_workers, 0,
        "local IO does not consume a worker permit"
    );
    let observer = WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone());
    let before = observer.reconnect().await.unwrap();
    let owner = fixture.store.scope_status(&fixture.binding.journal).await.unwrap();
    let claim = fixture.store.settlement(&fixture.precursor).await.unwrap();
    let attempts = store
        .upgrade()
        .expect("retained store")
        .gate
        .attempts
        .load(Ordering::SeqCst);
    let result = service.unregister(&fixture.binding.session);
    assert_eq!(
        store
            .upgrade()
            .expect("retained store after refusal")
            .gate
            .attempts
            .load(Ordering::SeqCst),
        attempts,
        "busy refusal does not consult the durable store"
    );
    assert!(
        matches!(&result, Err(SessionHostError::Scheduler(SchedulerError::Busy))),
        "pending admitted IO must retain its exact registration: {result:?}"
    );
    assert_eq!(
        service.stats(),
        accounting,
        "busy refusal preserves queue and resource accounting"
    );
    assert_eq!(
        observer.reconnect().await.unwrap(),
        before,
        "busy refusal preserves complete durable state"
    );
    assert_eq!(
        fixture.store.scope_status(&fixture.binding.journal).await.unwrap(),
        owner
    );
    assert_eq!(fixture.store.settlement(&fixture.precursor).await.unwrap(), claim);
    assert!(service.attach(&fixture.binding.session).is_ok());
    assert_eq!(
        source
            .upgrade()
            .expect("registered source is retained")
            .activations
            .get(),
        0
    );
    assert!(store.upgrade().is_some(), "the supplied store handle is retained");
    assert!(fixture.resumed.requests.lock().unwrap().is_empty());
    assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.watch.live.load(Ordering::SeqCst), 0);
}

async fn run_operation(operation: PublicOperation, boundary: Boundary, finish: bool) {
    let Journey {
        fixture,
        sibling,
        mut service,
        client,
        ingress,
        sibling_client,
        gate,
        store,
        source,
    } = Journey::seed(boundary).await;
    let observer = WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone());
    let initial = observer.reconnect().await.unwrap();
    let mut pending = operation(&client, &ingress, &fixture);
    assert!(
        pending
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
            .is_pending(),
        "the real public operation must await its selected store boundary"
    );
    assert_eq!(gate.entered.load(Ordering::SeqCst), 1);
    let at_boundary = observer.reconnect().await.unwrap();
    if gate.committed.load(Ordering::SeqCst) {
        assert_ne!(
            at_boundary, initial,
            "the delayed append reply already has durable bytes"
        );
    } else {
        assert_eq!(at_boundary, initial, "a paused first load has not appended data");
    }
    assert_busy(&service, &fixture, &source, &store).await;

    assert_eq!(sibling_client.reconnect().await.unwrap().inputs().len(), 1);
    sibling_client
        .enqueue(
            JournalInputId::new("sibling-watch-followup").unwrap(),
            "retain independent session work",
            &[],
        )
        .await
        .unwrap()
        .scheduling
        .unwrap();
    let sibling_state = sibling_client.reconnect().await.unwrap();
    assert_eq!(sibling_state.pending_inputs().count(), 1);
    service
        .unregister(&sibling.binding.session)
        .expect("another registration has no admitted IO");
    assert_eq!(service.stats().registered_scopes, 1);
    assert_eq!(service.stats().active_workers, 0);
    assert_eq!(
        WorkerInbox::new(sibling.store.clone(), sibling.binding.journal.clone())
            .reconnect()
            .await
            .unwrap(),
        sibling_state
    );
    assert_busy(&service, &fixture, &source, &store).await;

    if finish {
        gate.release();
        wait(pending);
    } else {
        drop(pending);
    }
    let retained = observer.reconnect().await.unwrap();
    if !finish {
        assert_eq!(
            retained, at_boundary,
            "dropping the local future does not erase already committed data"
        );
    }
    service
        .unregister(&fixture.binding.session)
        .expect("completion or local future drop releases the registration permit");
    assert_eq!(service.stats(), SchedulerStats::default());
    assert!(
        store.upgrade().is_none(),
        "only registration and admitted local future owned the supplied store handle"
    );
    assert!(
        source.upgrade().is_none(),
        "quiescent removal releases its activation source"
    );
    assert_eq!(observer.reconnect().await.unwrap(), retained);
    assert!(matches!(client.reconnect().await, Err(SessionHostError::Unregistered)));
    assert!(matches!(
        ingress.rescan(UnixMillis::new(1)).await,
        Err(SessionHostError::Unregistered)
    ));
    assert_eq!(
        WorkerInbox::new(sibling.store.clone(), sibling.binding.journal.clone())
            .reconnect()
            .await
            .unwrap(),
        sibling_state
    );
    service.shutdown().await.unwrap();
}

#[test]
fn pending_enqueue_owns_registration_through_load_and_durable_append_reply() {
    block_on(async {
        for boundary in [Boundary::BeforeLoad, Boundary::AppendReply] {
            for finish in [true, false] {
                run_operation(enqueue_followup, boundary, finish).await;
            }
        }
    });
}

#[test]
fn pending_reconnect_owns_registration_until_completion_or_local_drop() {
    block_on(async {
        for finish in [true, false] {
            run_operation(reconnect_history, Boundary::BeforeLoad, finish).await;
        }
    });
}

#[test]
fn pending_events_after_owns_registration_until_completion_or_local_drop() {
    block_on(async {
        for finish in [true, false] {
            run_operation(replay_observations, Boundary::BeforeLoad, finish).await;
        }
    });
}

#[test]
fn pending_subscription_accept_owns_registration_through_append_reply_and_rescan() {
    block_on(async {
        for boundary in [Boundary::BeforeLoad, Boundary::AppendReply, Boundary::RescanAfterAppend] {
            for finish in [true, false] {
                run_operation(accept_watch_data, boundary, finish).await;
            }
        }
    });
}

#[test]
fn pending_subscription_rescan_owns_registration_until_completion_or_local_drop() {
    block_on(async {
        for finish in [true, false] {
            run_operation(rescan_watch, Boundary::BeforeLoad, finish).await;
        }
    });
}

#[test]
fn dropping_one_pending_operation_cannot_release_another_operation_on_the_same_registration() {
    block_on(async {
        let Journey {
            fixture,
            sibling,
            mut service,
            client,
            ingress,
            sibling_client,
            gate,
            store,
            source,
        } = Journey::seed(Boundary::BeforeLoad).await;
        let before = WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone())
            .reconnect()
            .await
            .unwrap();
        let mut reconnect = Box::pin(client.reconnect());
        let mut rescan = Box::pin(ingress.rescan(UnixMillis::new(1)));
        let mut cx = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(reconnect.as_mut().poll(&mut cx).is_pending());
        assert!(rescan.as_mut().poll(&mut cx).is_pending());
        assert_eq!(gate.entered.load(Ordering::SeqCst), 2);
        assert_busy(&service, &fixture, &source, &store).await;
        drop(reconnect);
        assert_busy(&service, &fixture, &source, &store).await;
        service.unregister(&sibling.binding.session).unwrap();
        assert!(matches!(
            sibling_client.reconnect().await,
            Err(SessionHostError::Unregistered)
        ));
        drop(rescan);
        service.unregister(&fixture.binding.session).unwrap();
        assert_eq!(service.stats(), SchedulerStats::default());
        assert!(store.upgrade().is_none());
        assert!(source.upgrade().is_none());
        assert_eq!(
            WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone())
                .reconnect()
                .await
                .unwrap(),
            before
        );
        service.shutdown().await.unwrap();
    });
}

#[derive(Clone, Copy, Debug)]
enum ErrorOperation {
    Enqueue,
    Reconnect,
    EventsAfter,
    Accept,
    Rescan,
}

async fn attempt_error_operation(
    operation: ErrorOperation,
    client: &Client,
    ingress: &Ingress,
) -> Result<(), SessionHostError> {
    match operation {
        ErrorOperation::Enqueue => client
            .enqueue(
                JournalInputId::new("watch-followup-after-error").unwrap(),
                "retain the watch followup",
                &[],
            )
            .await
            .map(|_| ()),
        ErrorOperation::Reconnect => client.reconnect().await.map(|_| ()),
        ErrorOperation::EventsAfter => client.events_after(None, ReplayLimit::default()).await.map(|_| ()),
        ErrorOperation::Accept => ingress
            .accept(
                event(
                    1,
                    SubscriptionEventKind::Trigger,
                    "watch observation across storage error",
                ),
                UnixMillis::new(1),
            )
            .await
            .map(|_| ()),
        ErrorOperation::Rescan => ingress.rescan(UnixMillis::new(1)).await.map(|_| ()),
    }
}

fn journal_error(error: &SessionHostError) -> Option<&JournalError> {
    match error {
        SessionHostError::Journal(error)
        | SessionHostError::Replay(ReplayError::Journal(error))
        | SessionHostError::Subscription(SubscriptionError::Journal(error)) => Some(error),
        _ => None,
    }
}

fn is_store_unavailable(error: &SessionHostError) -> bool {
    matches!(
        journal_error(error),
        Some(JournalError::Store(JournalStoreError::Unavailable))
    )
}

fn is_unacknowledged(error: &SessionHostError) -> bool {
    matches!(journal_error(error), Some(JournalError::Unacknowledged))
}

async fn remove_after_error(journey: &mut Journey, retained: &trogonai_harness_agent::portable_journal::JournalState) {
    let sibling_before = journey.service.stats();
    let attempts = journey.gate.attempts.load(Ordering::SeqCst);
    journey
        .service
        .unregister(&journey.fixture.binding.session)
        .expect("an error has released its local operation permit");
    let removed = journey.service.stats();
    assert_eq!(removed.registered_scopes, sibling_before.registered_scopes - 1);
    assert_eq!(removed.active_workers, 0);
    assert!(journey.store.upgrade().is_none());
    assert!(journey.source.upgrade().is_none());
    for operation in [
        ErrorOperation::Enqueue,
        ErrorOperation::Reconnect,
        ErrorOperation::EventsAfter,
        ErrorOperation::Accept,
        ErrorOperation::Rescan,
    ] {
        assert!(
            matches!(
                attempt_error_operation(operation, &journey.client, &journey.ingress).await,
                Err(SessionHostError::Unregistered)
            ),
            "stale {operation:?} cannot regain admission after an error"
        );
    }
    assert_eq!(
        journey.gate.attempts.load(Ordering::SeqCst),
        attempts,
        "removal and all stale calls must attempt zero durable IO"
    );
    assert_eq!(
        WorkerInbox::new(journey.fixture.store.clone(), journey.fixture.binding.journal.clone())
            .reconnect()
            .await
            .unwrap(),
        *retained
    );
    assert_eq!(journey.sibling_client.reconnect().await.unwrap().inputs().len(), 1);
    journey.service.unregister(&journey.sibling.binding.session).unwrap();
    assert_eq!(journey.service.stats(), SchedulerStats::default());
    journey.service.shutdown().await.unwrap();
}

#[test]
fn errors_loading_each_client_and_ingress_operation_release_registration_ownership() {
    block_on(async {
        for operation in [
            ErrorOperation::Enqueue,
            ErrorOperation::Reconnect,
            ErrorOperation::EventsAfter,
            ErrorOperation::Accept,
            ErrorOperation::Rescan,
        ] {
            let mut journey = Journey::seed(Boundary::BeforeLoad).await;
            journey.gate.release();
            let before = WorkerInbox::new(journey.fixture.store.clone(), journey.fixture.binding.journal.clone())
                .reconnect()
                .await
                .unwrap();
            let accounting = journey.service.stats();
            let policy = journey
                .fixture
                .store
                .scope_status(&journey.fixture.binding.journal)
                .await
                .unwrap();
            let settlement = journey
                .fixture
                .store
                .settlement(&journey.fixture.precursor)
                .await
                .unwrap();
            journey.gate.fail_load.store(true, Ordering::SeqCst);
            let error = attempt_error_operation(operation, &journey.client, &journey.ingress)
                .await
                .expect_err("selected load refuses the real public operation");
            assert!(
                is_store_unavailable(&error),
                "{operation:?} retains its actual store error: {error:?}"
            );
            assert!(!journey.gate.fail_load.load(Ordering::SeqCst));
            assert_eq!(journey.service.stats(), accounting);
            assert_eq!(
                journey
                    .fixture
                    .store
                    .scope_status(&journey.fixture.binding.journal)
                    .await
                    .unwrap(),
                policy
            );
            assert_eq!(
                journey
                    .fixture
                    .store
                    .settlement(&journey.fixture.precursor)
                    .await
                    .unwrap(),
                settlement
            );
            remove_after_error(&mut journey, &before).await;
        }
    });
}

#[test]
fn append_errors_release_intake_ownership_without_erasing_uncertain_commits() {
    block_on(async {
        for operation in [ErrorOperation::Enqueue, ErrorOperation::Accept] {
            for after_write in [false, true] {
                let mut journey = Journey::seed(Boundary::BeforeLoad).await;
                journey.gate.release();
                let observer = WorkerInbox::new(journey.fixture.store.clone(), journey.fixture.binding.journal.clone());
                let before = observer.reconnect().await.unwrap();
                let bytes_before = journey
                    .fixture
                    .store
                    .load(&journey.fixture.binding.journal, LoadBounds::default())
                    .await
                    .unwrap();
                let accounting = journey.service.stats();
                let policy = journey
                    .fixture
                    .store
                    .scope_status(&journey.fixture.binding.journal)
                    .await
                    .unwrap();
                let settlement = journey
                    .fixture
                    .store
                    .settlement(&journey.fixture.precursor)
                    .await
                    .unwrap();
                {
                    let store = journey.store.upgrade().expect("registered forwarding store");
                    if after_write {
                        store.memory.fail_next_append_after_write();
                    } else {
                        store.memory.fail_next_append();
                    }
                }
                let error = attempt_error_operation(operation, &journey.client, &journey.ingress)
                    .await
                    .expect_err("append error remains unacknowledged at the public boundary");
                assert!(
                    is_unacknowledged(&error),
                    "{operation:?} preserves uncertain append error: {error:?}"
                );
                assert_eq!(
                    journey.service.stats(),
                    accounting,
                    "unacknowledged intake does not add a readiness hint"
                );
                assert_eq!(
                    journey
                        .fixture
                        .store
                        .scope_status(&journey.fixture.binding.journal)
                        .await
                        .unwrap(),
                    policy
                );
                assert_eq!(
                    journey
                        .fixture
                        .store
                        .settlement(&journey.fixture.precursor)
                        .await
                        .unwrap(),
                    settlement
                );
                let retained = observer.reconnect().await.unwrap();
                let bytes_after = journey
                    .fixture
                    .store
                    .load(&journey.fixture.binding.journal, LoadBounds::default())
                    .await
                    .unwrap();
                if after_write {
                    assert_ne!(retained, before);
                    assert_eq!(bytes_after.snapshot, bytes_before.snapshot);
                    assert_eq!(bytes_after.cursor.epoch, bytes_before.cursor.epoch);
                    assert_eq!(
                        bytes_after.cursor.sequence,
                        bytes_before.cursor.sequence.successor().unwrap()
                    );
                    assert_eq!(bytes_after.events.len(), bytes_before.events.len() + 1);
                    assert_eq!(&bytes_after.events[..bytes_before.events.len()], &bytes_before.events);
                    assert_eq!(retained.history(), before.history());
                    match operation {
                        ErrorOperation::Enqueue => {
                            assert_eq!(retained.inputs().len(), before.inputs().len() + 1);
                            assert_eq!(
                                retained
                                    .pending_inputs()
                                    .map(|entry| entry.input.id.clone())
                                    .collect::<Vec<_>>(),
                                vec![JournalInputId::new("watch-followup-after-error").unwrap()]
                            );
                            assert_eq!(retained.subscriptions(), before.subscriptions());
                        }
                        ErrorOperation::Accept => {
                            assert_eq!(retained.inputs(), before.inputs());
                            assert_eq!(retained.subscriptions().pending(&producer()).len(), 1);
                            assert_eq!(
                                retained.subscriptions().pending(&producer())[0].event,
                                event(
                                    1,
                                    SubscriptionEventKind::Trigger,
                                    "watch observation across storage error"
                                )
                            );
                        }
                        _ => unreachable!(),
                    }
                } else {
                    assert_eq!(retained, before);
                    assert_eq!(bytes_after, bytes_before);
                }
                remove_after_error(&mut journey, &retained).await;
            }
        }
    });
}

#[test]
fn acknowledged_callback_keeps_its_receipt_when_scoped_readiness_reload_fails() {
    block_on(async {
        let mut journey = Journey::seed(Boundary::BeforeLoad).await;
        journey.gate.release();
        let observer = WorkerInbox::new(journey.fixture.store.clone(), journey.fixture.binding.journal.clone());
        let before = observer.reconnect().await.unwrap();
        let accounting = journey.service.stats();
        journey.gate.fail_load_after_append.store(true, Ordering::SeqCst);
        let callback = event(1, SubscriptionEventKind::Trigger, "acknowledged watch observation");
        let accepted = journey
            .ingress
            .accept(callback.clone(), UnixMillis::new(1))
            .await
            .expect("durable acceptance survives independent discovery refusal");
        assert_eq!(accepted.receipt.event, callback);
        let scheduling_error = accepted
            .scheduling
            .expect_err("the post-append scoped rescan encounters the injected load failure");
        assert!(
            is_store_unavailable(&scheduling_error),
            "discovery preserves its load error: {scheduling_error:?}"
        );
        assert!(!journey.gate.fail_load_after_append.load(Ordering::SeqCst));
        assert_eq!(journey.service.stats(), accounting);
        let retained = observer.reconnect().await.unwrap();
        assert_eq!(retained.history(), before.history());
        assert_eq!(retained.inputs(), before.inputs());
        assert_eq!(retained.subscriptions().pending(&producer()), vec![accepted.receipt]);
        remove_after_error(&mut journey, &retained).await;
    });
}

#[test]
fn invalid_replay_cursor_releases_ownership_after_a_successful_store_load() {
    block_on(async {
        let mut journey = Journey::seed(Boundary::BeforeLoad).await;
        journey.gate.release();
        let retained = WorkerInbox::new(journey.fixture.store.clone(), journey.fixture.binding.journal.clone())
            .reconnect()
            .await
            .unwrap();
        let accounting = journey.service.stats();
        let page = WorkerInbox::new(journey.fixture.store.clone(), journey.fixture.binding.journal.clone())
            .events_after(&journey.fixture.binding.session, None, ReplayLimit::default())
            .await
            .unwrap();
        let mut encoded = page.cursor.to_json();
        encoded["session_id"] = serde_json::to_value(&journey.sibling.binding.session).unwrap();
        let wrong_owner = DurableEventCursor::from_json(&encoded).unwrap();
        let attempts = journey.gate.attempts.load(Ordering::SeqCst);
        let error = journey
            .client
            .events_after(Some(&wrong_owner), ReplayLimit::default())
            .await
            .expect_err("the sibling cursor cannot select this session's observations");
        assert!(matches!(error, SessionHostError::Replay(ReplayError::CursorInvalid)));
        assert!(
            journey.gate.attempts.load(Ordering::SeqCst) > attempts,
            "replay loaded actual durable state before cursor validation"
        );
        assert_eq!(journey.service.stats(), accounting);
        remove_after_error(&mut journey, &retained).await;
    });
}
