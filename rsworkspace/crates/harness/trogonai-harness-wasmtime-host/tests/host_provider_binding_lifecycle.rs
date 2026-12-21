//! Actual bound provider admission races and owned cleanup through the public service.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::Stream;
use futures_util::task::{AtomicWaker, noop_waker_ref};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, RequestData, RequestOptions, StreamEvent,
    ToolChoice, ToolSelection, VerifiedImages,
};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::{ContentHash, HostProviderBinding, Message, ModelId, ProviderId, UnixMillis};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store;
use trogonai_harness_wasmtime_host::host_provider_service::{
    BoundProviderContext, DurableProviderRegistration, HostProviderServiceError, ProviderBindingError,
};
use trogonai_harness_wasmtime_host::provider_conversion::request_to_wit;
use trogonai_harness_wasmtime_host::{
    HostPolicy, HostProviderBackend, HostProviderLease, HostProviderService, LeaseGeneration, ProviderLeaseBinding,
    StoreScope,
};

fn binding() -> HostProviderBinding {
    HostProviderBinding::new(ContentHash::of(b"controlled-stable-host-domain"))
}
fn request(text: &str) -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("rust/test1").unwrap(),
        messages: vec![Message::user(text)],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}
struct Policy(AtomicBool);
impl HostPolicy for Policy {
    fn session_access(&self) -> Result<(), session_store::SessionError> {
        self.0
            .load(Ordering::SeqCst)
            .then_some(())
            .ok_or(session_store::SessionError::Unavailable)
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Gated,
    PendingAfterAdmission,
    Immediate,
    ErrorBeforeAdmission,
    ErrorAfterAdmission,
    SkipAdmission,
    DoubleAdmission,
}
#[derive(Default)]
struct Probe {
    starts: AtomicUsize,
    deliveries: AtomicUsize,
    active_callbacks: AtomicUsize,
    callback_drops: AtomicUsize,
    live_streams: AtomicUsize,
    stream_drops: AtomicUsize,
    released: AtomicBool,
    second_admission_refused: AtomicBool,
    waker: AtomicWaker,
    messages: Mutex<Vec<Vec<Message>>>,
}
impl Probe {
    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.waker.wake();
    }
}
struct CallbackGuard(Arc<Probe>);
impl Drop for CallbackGuard {
    fn drop(&mut self) {
        self.0.active_callbacks.fetch_sub(1, Ordering::SeqCst);
        self.0.callback_drops.fetch_add(1, Ordering::SeqCst);
    }
}
struct TrackedStream(Arc<Probe>);
impl Stream for TrackedStream {
    type Item = Result<StreamEvent, ProviderError>;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}
impl Drop for TrackedStream {
    fn drop(&mut self) {
        self.0.live_streams.fetch_sub(1, Ordering::SeqCst);
        self.0.stream_drops.fetch_add(1, Ordering::SeqCst);
    }
}
struct Backend {
    mode: Mode,
    probe: Arc<Probe>,
}
#[async_trait]
impl HostProviderBackend for Backend {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        self.probe.starts.fetch_add(1, Ordering::SeqCst);
        self.probe.active_callbacks.fetch_add(1, Ordering::SeqCst);
        let _callback = CallbackGuard(self.probe.clone());
        if matches!(self.mode, Mode::Gated) {
            std::future::poll_fn(|context| {
                self.probe.waker.register(context.waker());
                if self.probe.released.load(Ordering::SeqCst) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
        }
        if matches!(self.mode, Mode::ErrorBeforeAdmission) {
            return Err(ProviderError::Malformed(
                "controlled refusal before admission".to_owned(),
            ));
        }
        if !matches!(self.mode, Mode::SkipAdmission) {
            admission
                .admit()
                .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
            self.probe.deliveries.fetch_add(1, Ordering::SeqCst);
            self.probe.messages.lock().unwrap().push(request.messages);
        }
        if matches!(self.mode, Mode::DoubleAdmission) {
            self.probe
                .second_admission_refused
                .store(admission.admit().is_err(), Ordering::SeqCst);
        }
        if matches!(self.mode, Mode::PendingAfterAdmission) {
            std::future::pending::<()>().await;
        }
        if matches!(self.mode, Mode::ErrorAfterAdmission) {
            return Err(ProviderError::Malformed(
                "controlled reply failure after admission".to_owned(),
            ));
        }
        self.probe.live_streams.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(TrackedStream(self.probe.clone())))
    }
}

struct Fixture {
    service: Arc<HostProviderService>,
    probe: Arc<Probe>,
    backend: Arc<Backend>,
    lease: HostProviderLease,
    clock: Arc<FixedClock>,
    scope: StoreScope,
    policy: Arc<Policy>,
    context: BoundProviderContext,
}
impl Fixture {
    fn new(mode: Mode, expiry: Option<UnixMillis>) -> Self {
        let probe = Arc::new(Probe::default());
        let backend = Arc::new(Backend {
            mode,
            probe: probe.clone(),
        });
        let clock = Arc::new(FixedClock::new());
        let lease = HostProviderLease::new(ProviderLeaseBinding::new(
            ProviderId::Gateway,
            LeaseGeneration::new(1),
            expiry,
        ));
        let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
        let policy = Arc::new(Policy(AtomicBool::new(true)));
        let service = Self::registered(backend.clone(), lease.clone(), clock.clone(), scope.clone());
        let context = BoundProviderContext::new(scope.clone(), policy.clone());
        Self {
            service,
            probe,
            backend,
            lease,
            clock,
            scope,
            policy,
            context,
        }
    }
    fn registered(
        backend: Arc<Backend>,
        lease: HostProviderLease,
        clock: Arc<FixedClock>,
        scope: StoreScope,
    ) -> Arc<HostProviderService> {
        Arc::new(
            HostProviderService::new(ProviderId::Gateway, backend, lease, clock).with_durable_registration(
                DurableProviderRegistration::new(binding(), scope, ModelId::new("rust/test1").unwrap()),
            ),
        )
    }
    fn independent_capacity_probe(&self) {
        let probe = Arc::new(Probe::default());
        let backend = Arc::new(Backend {
            mode: Mode::Immediate,
            probe: probe.clone(),
        });
        let service = Self::registered(backend, self.lease.clone(), self.clock.clone(), self.scope.clone());
        let stream =
            block_on(service.stream_bound(&self.context, binding(), request("independent capacity probe"))).unwrap();
        drop(stream);
        assert_eq!(probe.starts.load(Ordering::SeqCst), 1);
        assert_eq!(probe.deliveries.load(Ordering::SeqCst), 1);
        assert_eq!(probe.live_streams.load(Ordering::SeqCst), 0);
        assert_eq!(probe.stream_drops.load(Ordering::SeqCst), 1);
    }

    fn pending_bound_stream(&self, cx: &mut Context<'_>) -> EventStream {
        let mut call = Box::pin(
            self.service
                .stream_bound(&self.context, binding(), request("admitted request")),
        );
        let Poll::Ready(Ok(mut stream)) = poll_once(call.as_mut()) else {
            panic!("expected immediate admission");
        };
        assert!(stream.as_mut().poll_next(cx).is_pending());
        assert_eq!(self.probe.deliveries.load(Ordering::SeqCst), 1);
        assert_eq!(self.probe.live_streams.load(Ordering::SeqCst), 1);
        stream
    }

    fn assert_interrupted(&self, stream: &mut EventStream) {
        let mut cx = Context::from_waker(noop_waker_ref());
        let Poll::Ready(Some(Err(error))) = stream.as_mut().poll_next(&mut cx) else {
            panic!("authority loss must terminate the pending backend on this poll");
        };
        assert!(matches!(error, ProviderError::OutcomeUnknown(_)));
        assert!(!error.is_retryable());
        assert_eq!(self.probe.live_streams.load(Ordering::SeqCst), 0);
        assert_eq!(self.probe.stream_drops.load(Ordering::SeqCst), 1);
        assert!(matches!(stream.as_mut().poll_next(&mut cx), Poll::Ready(None)));
        assert_eq!(self.probe.starts.load(Ordering::SeqCst), 1);
        assert_eq!(self.probe.deliveries.load(Ordering::SeqCst), 1);
    }
}
fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(noop_waker_ref()))
}
fn require_live_backend_before_admit(fixture: &Fixture) {
    assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.probe.active_callbacks.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.probe.deliveries.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.probe.live_streams.load(Ordering::SeqCst), 0);
}

#[test]
fn current_policy_is_rechecked_after_backend_entry_before_actual_admit() {
    let fixture = Fixture::new(Mode::Gated, None);
    let mut call = Box::pin(fixture.service.stream_bound(
        &fixture.context,
        binding(),
        request("original policy-race request"),
    ));
    assert!(
        poll_once(call.as_mut()).is_pending(),
        "actual backend must have entered before changing policy"
    );
    require_live_backend_before_admit(&fixture);
    fixture.policy.0.store(false, Ordering::SeqCst);
    fixture.probe.release();
    assert!(matches!(
        block_on(call),
        Err(ProviderBindingError::Provider(ProviderError::Unauthorized(_)))
    ));
    assert_eq!(fixture.probe.deliveries.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.probe.active_callbacks.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.probe.callback_drops.load(Ordering::SeqCst), 1);
    fixture.policy.0.store(true, Ordering::SeqCst);
    fixture.independent_capacity_probe();
    assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 1);
}

#[derive(Clone, Copy)]
enum LeaseChange {
    Revoked,
    Rotated,
    Expired,
}

impl LeaseChange {
    fn apply(self, fixture: &Fixture) {
        match self {
            Self::Revoked => fixture.lease.revoke(),
            Self::Rotated => fixture.lease.rotate_to(LeaseGeneration::new(2)),
            Self::Expired => fixture.clock.advance(Duration::from_millis(100)),
        }
    }
}

#[test]
fn access_loss_while_awaiting_an_admitted_reply_cancels_the_callback_without_replay() {
    let fixture = Fixture::new(Mode::PendingAfterAdmission, None);
    let mut call = Box::pin(fixture.service.stream_bound(
        &fixture.context,
        binding(),
        request("awaiting a provider response"),
    ));
    assert!(poll_once(call.as_mut()).is_pending());
    assert_eq!(fixture.probe.deliveries.load(Ordering::SeqCst), 1);
    fixture.policy.0.store(false, Ordering::SeqCst);
    assert!(matches!(
        poll_once(call.as_mut()),
        Poll::Ready(Err(ProviderBindingError::Provider(ProviderError::OutcomeUnknown(_))))
    ));
    assert_eq!(fixture.probe.active_callbacks.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.probe.callback_drops.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.probe.deliveries.load(Ordering::SeqCst), 1);
    fixture.policy.0.store(true, Ordering::SeqCst);
    fixture.independent_capacity_probe();
}

#[test]
fn policy_denial_ends_an_admitted_stream_and_releases_capacity_before_reader_drop() {
    let fixture = Fixture::new(Mode::Immediate, None);
    let mut stream = fixture.pending_bound_stream(&mut Context::from_waker(noop_waker_ref()));
    fixture.policy.0.store(false, Ordering::SeqCst);
    fixture.assert_interrupted(&mut stream);
    fixture.policy.0.store(true, Ordering::SeqCst);
    fixture.independent_capacity_probe();
    assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 1);
    drop(stream);
    assert_eq!(fixture.probe.stream_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn lease_loss_ends_an_admitted_stream_on_the_next_poll_without_redelivery() {
    for change in [LeaseChange::Revoked, LeaseChange::Rotated, LeaseChange::Expired] {
        let fixture = Fixture::new(Mode::Immediate, Some(UnixMillis::new(100)));
        let mut stream = fixture.pending_bound_stream(&mut Context::from_waker(noop_waker_ref()));
        change.apply(&fixture);
        fixture.assert_interrupted(&mut stream);
    }
}

#[test]
fn revoking_the_lease_wakes_a_pending_bound_stream_reader() {
    #[derive(Default)]
    struct ReaderWake(AtomicBool);
    impl Wake for ReaderWake {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let fixture = Fixture::new(Mode::Immediate, None);
    let reader = Arc::new(ReaderWake::default());
    let waker = Waker::from(reader.clone());
    let mut stream = fixture.pending_bound_stream(&mut Context::from_waker(&waker));
    reader.0.store(false, Ordering::SeqCst);
    fixture.lease.revoke();
    assert!(reader.0.load(Ordering::SeqCst), "revocation must wake the reader");
    fixture.assert_interrupted(&mut stream);
}

#[test]
fn actual_lease_changes_after_backend_entry_are_rechecked_at_admit() {
    for change in [LeaseChange::Revoked, LeaseChange::Rotated, LeaseChange::Expired] {
        let fixture = Fixture::new(Mode::Gated, Some(UnixMillis::new(100)));
        let mut call = Box::pin(fixture.service.stream_bound(
            &fixture.context,
            binding(),
            request("original lease-race request"),
        ));
        assert!(
            poll_once(call.as_mut()).is_pending(),
            "actual backend must enter before lease change"
        );
        require_live_backend_before_admit(&fixture);
        change.apply(&fixture);
        fixture.probe.release();
        assert!(matches!(
            block_on(call),
            Err(ProviderBindingError::Provider(ProviderError::Unauthorized(_)))
        ));
        assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.probe.deliveries.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.probe.active_callbacks.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.probe.callback_drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn a_fresh_independent_same_domain_registration_executes_its_own_backend() {
    let first = Fixture::new(Mode::Immediate, None);
    let observed = first.service.current_binding(&first.context).unwrap().unwrap();
    let fresh = Fixture::new(Mode::Immediate, None);
    assert!(!Arc::ptr_eq(&first.backend, &fresh.backend));
    assert_eq!(fresh.service.current_binding(&fresh.context).unwrap(), Some(observed));
    let stream = block_on(fresh.service.stream_bound(
        &fresh.context,
        observed,
        request("fresh independently admitted request"),
    ))
    .unwrap();
    assert_eq!(first.probe.starts.load(Ordering::SeqCst), 0);
    assert_eq!(fresh.probe.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fresh.probe.deliveries.load(Ordering::SeqCst), 1);
    drop(stream);
    assert_eq!(fresh.probe.live_streams.load(Ordering::SeqCst), 0);
}

#[test]
fn actual_conflict_then_stream_drop_releases_capacity_for_a_different_request() {
    let fixture = Fixture::new(Mode::Immediate, None);
    let first = block_on(fixture.service.stream_bound(
        &fixture.context,
        binding(),
        request("first independent request"),
    ))
    .unwrap();
    assert!(matches!(
        block_on(fixture.service.stream_bound(
            &fixture.context,
            binding(),
            request("conflicting request never delivered")
        )),
        Err(ProviderBindingError::Provider(ProviderError::Unauthorized(_)))
    ));
    assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.probe.deliveries.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.probe.live_streams.load(Ordering::SeqCst), 1);
    drop(first);
    assert_eq!(fixture.probe.live_streams.load(Ordering::SeqCst), 0);
    let next = block_on(
        fixture
            .service
            .stream_bound(&fixture.context, binding(), request("different later request")),
    )
    .unwrap();
    assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 2);
    assert_eq!(
        *fixture.probe.messages.lock().unwrap(),
        vec![
            vec![Message::user("first independent request")],
            vec![Message::user("different later request")]
        ]
    );
    drop(next);
    assert_eq!(fixture.probe.live_streams.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.probe.stream_drops.load(Ordering::SeqCst), 2);
}

#[test]
fn dropping_a_pending_actual_backend_call_cancels_owned_work_and_releases_capacity() {
    let fixture = Fixture::new(Mode::Gated, None);
    let mut call = Box::pin(fixture.service.stream_bound(
        &fixture.context,
        binding(),
        request("cancelled original request"),
    ));
    assert!(
        poll_once(call.as_mut()).is_pending(),
        "actual callback must be live before drop"
    );
    require_live_backend_before_admit(&fixture);
    drop(call);
    assert_eq!(fixture.probe.active_callbacks.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.probe.callback_drops.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.probe.deliveries.load(Ordering::SeqCst), 0);
    fixture.independent_capacity_probe();
    assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 1);
}

#[test]
fn real_backend_failures_release_capacity_without_replaying_an_ambiguous_request() {
    for mode in [
        Mode::ErrorBeforeAdmission,
        Mode::ErrorAfterAdmission,
        Mode::SkipAdmission,
    ] {
        let fixture = Fixture::new(mode, None);
        let result = block_on(fixture.service.stream_bound(
            &fixture.context,
            binding(),
            request("single original request"),
        ));
        match mode {
            Mode::SkipAdmission => assert!(matches!(
                result,
                Err(ProviderBindingError::Provider(ProviderError::Unauthorized(_)))
            )),
            _ => assert!(matches!(
                result,
                Err(ProviderBindingError::Provider(ProviderError::Malformed(_)))
            )),
        }
        assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture.probe.deliveries.load(Ordering::SeqCst),
            usize::from(matches!(mode, Mode::ErrorAfterAdmission))
        );
        assert_eq!(fixture.probe.active_callbacks.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.probe.callback_drops.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.probe.live_streams.load(Ordering::SeqCst), 0);
        assert_eq!(
            fixture.probe.stream_drops.load(Ordering::SeqCst),
            usize::from(matches!(mode, Mode::SkipAdmission))
        );
        fixture.independent_capacity_probe();
        assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn one_actual_host_admission_cannot_authorize_a_second_backend_delivery() {
    let fixture = Fixture::new(Mode::DoubleAdmission, None);
    let stream = block_on(
        fixture
            .service
            .stream_bound(&fixture.context, binding(), request("once-only request")),
    )
    .unwrap();
    assert!(fixture.probe.second_admission_refused.load(Ordering::SeqCst));
    assert_eq!(fixture.probe.deliveries.load(Ordering::SeqCst), 1);
    drop(stream);
    assert_eq!(fixture.probe.live_streams.load(Ordering::SeqCst), 0);
}

#[test]
fn unchanged_common_component_conversion_refuses_before_backend_or_permit_use() {
    let fixture = Fixture::new(Mode::Immediate, None);
    let data = RequestData {
        model: ModelId::new("rust/test1").unwrap(),
        instructions: Vec::new(),
        messages: vec![Message::user("malformed conversion probe")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    };
    let mut wire = request_to_wit(&data).unwrap();
    wire.model = String::new();
    assert!(matches!(
        block_on(fixture.service.stream_component(wire)),
        Err(HostProviderServiceError::Conversion(_))
    ));
    assert_eq!(fixture.probe.starts.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.probe.deliveries.load(Ordering::SeqCst), 0);
    fixture.independent_capacity_probe();
}

#[test]
fn bound_stream_retains_the_actual_service_until_owned_stream_drop() {
    let fixture = Fixture::new(Mode::Immediate, None);
    let actual_service = Arc::downgrade(&fixture.service);
    let actual_backend = Arc::downgrade(&fixture.backend);
    let probe = fixture.probe.clone();
    let stream = block_on(
        fixture
            .service
            .stream_bound(&fixture.context, binding(), request("owned stream request")),
    )
    .unwrap();
    drop(fixture);
    assert!(actual_service.upgrade().is_some());
    assert!(actual_backend.upgrade().is_some());
    assert_eq!(probe.live_streams.load(Ordering::SeqCst), 1);
    drop(stream);
    assert!(actual_service.upgrade().is_none());
    assert!(actual_backend.upgrade().is_none());
    assert_eq!(probe.live_streams.load(Ordering::SeqCst), 0);
    assert_eq!(probe.stream_drops.load(Ordering::SeqCst), 1);
}
