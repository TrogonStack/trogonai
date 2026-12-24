//! Explicit host provider admission through the public service boundary.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::{StreamExt, stream};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, RequestOptions, StreamEvent, ToolChoice,
    VerifiedImages,
};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::{
    ContentHash, FinishReason, HostProviderBinding, Message, ModelId, ProviderCompletion, ProviderId, UnixMillis,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store;
use trogonai_harness_wasmtime_host::host_provider_service::{
    BoundProviderContext, DurableProviderRegistration, ProviderBindingError,
};
use trogonai_harness_wasmtime_host::{
    HostPolicy, HostProviderBackend, HostProviderLease, HostProviderService, LeaseGeneration, ProviderLeaseBinding,
    StoreScope,
};

fn binding(name: &[u8]) -> HostProviderBinding {
    HostProviderBinding::new(ContentHash::of(name))
}
fn admitted_a() -> HostProviderBinding {
    binding(b"controlled-host-credential-authority-domain-a")
}
fn admitted_b() -> HostProviderBinding {
    binding(b"controlled-host-credential-authority-domain-b")
}
fn request(model: &str) -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new(model).unwrap(),
        messages: vec![Message::user("controlled request")],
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
        if self.0.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(session_store::SessionError::Unavailable)
        }
    }
}

#[derive(Default)]
struct Backend {
    starts: AtomicUsize,
    admissions: AtomicUsize,
    model_reads: AtomicUsize,
    delivered_models: Mutex<Vec<ModelId>>,
}
#[async_trait]
impl HostProviderBackend for Backend {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.model_reads.fetch_add(1, Ordering::SeqCst);
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        self.admissions.fetch_add(1, Ordering::SeqCst);
        self.delivered_models.lock().unwrap().push(request.model);
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            ProviderCompletion {
                content: Some("actual admitted backend result".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            },
        )))])))
    }
}

struct Fixture {
    service: Arc<HostProviderService>,
    backend: Arc<Backend>,
    lease: HostProviderLease,
    scope: StoreScope,
    policy: Arc<Policy>,
    context: BoundProviderContext,
}
impl Fixture {
    fn new(binding: Option<HostProviderBinding>, expiry: Option<UnixMillis>) -> Self {
        let backend = Arc::new(Backend::default());
        let clock = Arc::new(FixedClock::new());
        let lease = HostProviderLease::new(ProviderLeaseBinding::new(
            ProviderId::Gateway,
            LeaseGeneration::new(1),
            expiry,
        ));
        let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
        let policy = Arc::new(Policy(AtomicBool::new(true)));
        let mut service = HostProviderService::new(ProviderId::Gateway, backend.clone(), lease.clone(), clock);
        if let Some(binding) = binding {
            service = service.with_durable_registration(DurableProviderRegistration::new(
                binding,
                scope.clone(),
                ModelId::new("rust/test1").unwrap(),
            ));
        }
        let context = BoundProviderContext::new(scope.clone(), policy.clone());
        Self {
            service: Arc::new(service),
            backend,
            lease,
            scope,
            policy,
            context,
        }
    }
    fn no_backend_work(&self) {
        assert_eq!(self.backend.starts.load(Ordering::SeqCst), 0);
        assert_eq!(self.backend.admissions.load(Ordering::SeqCst), 0);
        assert_eq!(self.backend.model_reads.load(Ordering::SeqCst), 0);
        assert!(self.backend.delivered_models.lock().unwrap().is_empty());
    }
}

#[test]
fn admitted_bound_delivery_reaches_its_actual_registered_backend_once() {
    let fixture = Fixture::new(Some(admitted_a()), None);
    assert_eq!(
        fixture.service.current_binding(&fixture.context).unwrap(),
        Some(admitted_a())
    );
    fixture.no_backend_work();
    block_on(async {
        let result = fixture
            .service
            .stream_bound(&fixture.context, admitted_a(), request("rust/test1"))
            .await;
        let mut stream = match result {
            Ok(stream) => stream,
            Err(error) => panic!(
                "admissible actual bound service refused delivery: {error:?}; backend_starts={}; admissions={}",
                fixture.backend.starts.load(Ordering::SeqCst),
                fixture.backend.admissions.load(Ordering::SeqCst),
            ),
        };
        match stream.next().await.unwrap().unwrap() {
            StreamEvent::Finished(completion) => {
                assert_eq!(completion.content.as_deref(), Some("actual admitted backend result"))
            }
            event => panic!("unexpected actual backend event: {event:?}"),
        }
        assert!(stream.next().await.is_none());
    });
    assert_eq!(fixture.backend.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.admissions.load(Ordering::SeqCst), 1);
    assert_eq!(
        *fixture.backend.delivered_models.lock().unwrap(),
        vec![ModelId::new("rust/test1").unwrap()]
    );
}

#[test]
fn wrong_binding_scope_model_and_policy_refuse_before_backend_work() {
    let fixture = Fixture::new(Some(admitted_a()), None);
    assert_eq!(
        fixture.service.current_binding(&fixture.context).unwrap(),
        Some(admitted_a())
    );
    block_on(async {
        assert!(matches!(
            fixture
                .service
                .stream_bound(&fixture.context, admitted_b(), request("rust/test1"))
                .await,
            Err(ProviderBindingError::BindingMismatch)
        ));
        let foreign = BoundProviderContext::new(fixture.scope.new_session(), fixture.policy.clone());
        assert!(matches!(
            fixture.service.current_binding(&foreign),
            Err(ProviderBindingError::ScopeMismatch)
        ));
        assert!(matches!(
            fixture
                .service
                .stream_bound(&foreign, admitted_a(), request("rust/test1"))
                .await,
            Err(ProviderBindingError::ScopeMismatch)
        ));
        assert!(matches!(
            fixture
                .service
                .stream_bound(&fixture.context, admitted_a(), request("test/other"))
                .await,
            Err(ProviderBindingError::ModelDenied)
        ));
        fixture.policy.0.store(false, Ordering::SeqCst);
        assert!(matches!(
            fixture.service.current_binding(&fixture.context),
            Err(ProviderBindingError::PolicyDenied)
        ));
        assert!(matches!(
            fixture
                .service
                .stream_bound(&fixture.context, admitted_a(), request("rust/test1"))
                .await,
            Err(ProviderBindingError::PolicyDenied)
        ));
    });
    fixture.no_backend_work();
}

#[test]
fn a_queried_binding_cannot_select_another_current_services_backend() {
    let first = Fixture::new(Some(admitted_a()), None);
    let observed = first.service.current_binding(&first.context).unwrap().unwrap();
    let current = Fixture::new(Some(admitted_b()), None);
    assert_eq!(
        current.service.current_binding(&current.context).unwrap(),
        Some(admitted_b())
    );
    assert!(matches!(
        block_on(
            current
                .service
                .stream_bound(&current.context, observed, request("rust/test1"))
        ),
        Err(ProviderBindingError::BindingMismatch)
    ));
    first.no_backend_work();
    current.no_backend_work();
}

#[test]
fn revoked_rotated_and_expired_actual_leases_refuse_matching_binding() {
    for rotate in [false, true] {
        let fixture = Fixture::new(Some(admitted_a()), None);
        assert_eq!(
            fixture.service.current_binding(&fixture.context).unwrap(),
            Some(admitted_a())
        );
        if rotate {
            fixture.lease.rotate_to(LeaseGeneration::new(2));
        } else {
            fixture.lease.revoke();
        }
        assert!(matches!(
            fixture.service.current_binding(&fixture.context),
            Err(ProviderBindingError::Provider(ProviderError::Unauthorized(_)))
        ));
        assert!(matches!(
            block_on(
                fixture
                    .service
                    .stream_bound(&fixture.context, admitted_a(), request("rust/test1"))
            ),
            Err(ProviderBindingError::Provider(ProviderError::Unauthorized(_)))
        ));
        fixture.no_backend_work();
    }
    let expired = Fixture::new(Some(admitted_a()), Some(UnixMillis::new(0)));
    assert!(matches!(
        expired.service.current_binding(&expired.context),
        Err(ProviderBindingError::Provider(ProviderError::Unauthorized(_)))
    ));
    assert!(matches!(
        block_on(
            expired
                .service
                .stream_bound(&expired.context, admitted_a(), request("rust/test1"))
        ),
        Err(ProviderBindingError::Provider(ProviderError::Unauthorized(_)))
    ));
    expired.no_backend_work();
}

#[test]
fn unregistered_service_keeps_ordinary_stream_and_refuses_bound_delivery() {
    let fixture = Fixture::new(None, None);
    assert_eq!(fixture.service.current_binding(&fixture.context).unwrap(), None);
    assert!(matches!(
        block_on(
            fixture
                .service
                .stream_bound(&fixture.context, admitted_a(), request("rust/test1"))
        ),
        Err(ProviderBindingError::MissingRegistration)
    ));
    fixture.no_backend_work();
    block_on(async {
        let mut stream = fixture.service.stream(request("rust/test1")).await.unwrap();
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            StreamEvent::Finished(_)
        ));
    });
    assert_eq!(fixture.backend.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.admissions.load(Ordering::SeqCst), 1);
}

#[test]
fn binding_queries_do_not_consume_ordinary_request_capacity() {
    let fixture = Fixture::new(Some(admitted_a()), None);
    for _ in 0..64 {
        assert_eq!(
            fixture.service.current_binding(&fixture.context).unwrap(),
            Some(admitted_a())
        );
    }
    fixture.no_backend_work();
    block_on(async {
        let stream = fixture.service.stream(request("rust/test1")).await.unwrap();
        drop(stream);
    });
    assert_eq!(fixture.backend.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.backend.admissions.load(Ordering::SeqCst), 1);
}
