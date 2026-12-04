//! Unit tests.

use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use futures_executor::block_on;
use futures_util::stream;
use trogonai_harness_contracts::VerifiedImages;
use trogonai_harness_contracts::provider::{RequestOptions, ToolChoice};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::chat::Message;

use super::*;
use trogonai_harness_types::service_tier::PremiumLatencyCapability;

#[derive(Default)]
struct RecordingBackend {
    starts: Mutex<usize>,
}

#[async_trait]
impl HostProviderBackend for RecordingBackend {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        *self.starts.lock().expect("starts lock") += 1;
        Ok(Box::pin(stream::pending()))
    }
}

struct SkippingBackend;

#[async_trait]
impl HostProviderBackend for SkippingBackend {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        _admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        Ok(Box::pin(stream::pending()))
    }
}

struct CancellationBackend {
    dropped: Arc<AtomicBool>,
}

struct DropObserved {
    dropped: Arc<AtomicBool>,
}

impl Stream for DropObserved {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

impl Drop for DropObserved {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

#[async_trait]
impl HostProviderBackend for CancellationBackend {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        Ok(Box::pin(DropObserved {
            dropped: Arc::clone(&self.dropped),
        }))
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("rust/test1").expect("model"),
        messages: vec![Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn service(
    backend: Arc<dyn HostProviderBackend>,
    clock: Arc<FixedClock>,
    expiry: Option<UnixMillis>,
) -> (HostProviderService, HostProviderLease) {
    let lease = HostProviderLease::new(ProviderLeaseBinding::new(
        ProviderId::Gateway,
        LeaseGeneration::new(7),
        expiry,
    ));
    (
        HostProviderService::new(ProviderId::Gateway, backend, lease.clone(), clock),
        lease,
    )
}

#[test]
fn expiry_revocation_and_generation_are_checked_before_backend_start() {
    let backend = Arc::new(RecordingBackend::default());
    let clock = Arc::new(FixedClock::new());
    let (expired, _) = service(backend.clone(), clock.clone(), Some(UnixMillis::new(0)));
    assert!(block_on(expired.stream(request())).is_err());

    let (revoked, revoked_lease) = service(backend.clone(), clock.clone(), None);
    revoked_lease.revoke();
    assert!(block_on(revoked.stream(request())).is_err());

    let (stale, stale_lease) = service(backend.clone(), clock, None);
    stale_lease.rotate_to(LeaseGeneration::new(8));
    assert!(block_on(stale.stream(request())).is_err());

    assert_eq!(*backend.starts.lock().expect("starts lock"), 0);
}

struct CatalogBackend {
    reads: Mutex<usize>,
    premium: bool,
}

#[async_trait]
impl HostProviderBackend for CatalogBackend {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }

    async fn model_catalog(&self) -> Result<Vec<CatalogEntry>, ProviderError> {
        *self.reads.lock().expect("reads lock") += 1;
        Ok(vec![CatalogEntry {
            name: None,
            premium_latency: if self.premium {
                trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast
            } else {
                trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown
            },
            id: ModelId::new("rust/test1").expect("model"),
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: true,
            has_reasoning: true,
            reasoning_efforts: vec!["high".parse().expect("an effort")],
            supports_fast_mode: true,
            has_vision: false,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 200_000,
            max_tokens: 0,
            web_search_price: None,
        }])
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        _admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        Err(ProviderError::Cancelled)
    }
}

#[test]
fn host_catalog_never_grants_premium_capability_outside_gateway() {
    struct Registry;

    impl trogonai_harness_types::ConfiguredProviderRegistry for Registry {
        fn binding_identity(&self, id: &str) -> Option<[u8; 32]> {
            (id == "custom").then_some([1; 32])
        }
    }

    for route in [
        ProviderId::Gateway,
        ProviderId::Codex,
        ProviderId::Grok,
        ProviderId::parse("custom").unwrap().bind(&Registry).unwrap(),
    ] {
        let backend = Arc::new(CatalogBackend {
            reads: Mutex::new(0),
            premium: true,
        });
        let lease = HostProviderLease::new(ProviderLeaseBinding::new(route, LeaseGeneration::new(7), None));
        let provider = HostProviderService::new(route, backend, lease, Arc::new(FixedClock::new()));
        let entries = block_on(provider.model_catalog()).unwrap();
        assert_eq!(
            entries[0].premium_latency,
            if route == ProviderId::Gateway {
                PremiumLatencyCapability::Ultrafast
            } else {
                PremiumLatencyCapability::Unsupported
            }
        );
    }
}

#[test]
fn the_model_catalog_is_read_under_the_lease_and_keeps_efforts_and_fast_mode() {
    let backend = Arc::new(CatalogBackend {
        reads: Mutex::new(0),
        premium: false,
    });
    let clock = Arc::new(FixedClock::new());
    let (revoked, revoked_lease) = service(backend.clone(), clock.clone(), None);
    revoked_lease.revoke();
    assert!(block_on(revoked.model_catalog()).is_err());
    assert_eq!(*backend.reads.lock().expect("reads lock"), 0);

    let (leased, _) = service(backend.clone(), clock, None);
    let described: Vec<_> = block_on(leased.model_catalog())
        .expect("a catalog")
        .into_iter()
        .map(crate::provider_conversion::model_capabilities_to_wit)
        .collect();

    assert_eq!(described.len(), 1);
    assert_eq!(described[0].model, "rust/test1");
    assert_eq!(described[0].reasoning_efforts, ["high"]);
    assert!(described[0].reasoning);
    assert!(described[0].fast_mode);
    assert_eq!(described[0].context_window, 200_000);
    assert_eq!(described[0].max_output_tokens, 0);
}

#[test]
fn dropping_a_stream_releases_single_flight_authority() {
    let backend = Arc::new(RecordingBackend::default());
    let clock = Arc::new(FixedClock::new());
    let (service, _) = service(backend.clone(), clock, None);

    let first = block_on(service.stream(request())).expect("first stream");
    assert!(block_on(service.stream(request())).is_err());
    drop(first);
    drop(block_on(service.stream(request())).expect("lease released on drop"));

    assert_eq!(*backend.starts.lock().expect("starts lock"), 2);
}

#[test]
fn dropping_a_leased_stream_cancels_the_backend_stream() {
    let dropped = Arc::new(AtomicBool::new(false));
    let backend = Arc::new(CancellationBackend {
        dropped: Arc::clone(&dropped),
    });
    let clock = Arc::new(FixedClock::new());
    let (service, _) = service(backend, clock, None);

    let stream = block_on(service.stream(request())).expect("active stream");
    assert!(!dropped.load(Ordering::Acquire));
    drop(stream);

    assert!(dropped.load(Ordering::Acquire));
}

#[test]
fn expiry_is_rechecked_at_the_backend_admission_point() {
    struct ExpiringBackend {
        clock: Arc<FixedClock>,
    }

    #[async_trait]
    impl HostProviderBackend for ExpiringBackend {
        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(Vec::new())
        }

        async fn stream_admitted(
            &self,
            _request: ProviderRequest,
            admission: &dyn ProviderAdmission,
        ) -> Result<EventStream, ProviderError> {
            self.clock.advance(Duration::from_millis(2));
            admission
                .admit()
                .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
            Ok(Box::pin(stream::pending()))
        }
    }

    let clock = Arc::new(FixedClock::new());
    let backend = Arc::new(ExpiringBackend { clock: clock.clone() });
    let (service, _) = service(backend, clock, Some(UnixMillis::new(1)));

    assert!(block_on(service.stream(request())).is_err());
}

#[test]
fn a_backend_cannot_bypass_host_admission() {
    let clock = Arc::new(FixedClock::new());
    let (service, _) = service(Arc::new(SkippingBackend), clock, None);

    let error = match block_on(service.stream(request())) {
        Ok(_) => panic!("admission is mandatory"),
        Err(error) => error,
    };

    assert!(matches!(error, ProviderError::Unauthorized(message) if message.contains("did not consume")));
}

#[test]
fn authorization_names_injection_or_refresh_and_refuses_other_destinations() {
    let lease = HostProviderLease::new(ProviderLeaseBinding::new(
        ProviderId::Gateway,
        LeaseGeneration::new(1),
        None,
    ));
    let now = UnixMillis::new(1);
    let turn = "https://ai-gateway.vercel.sh/v4/ai/language-model";
    assert_eq!(
        lease.authorize_url(now, turn, None, false),
        Ok(LeaseAuthorization::Injected)
    );
    assert_eq!(
        lease.authorize_url(now, turn, None, true),
        Ok(LeaseAuthorization::Refreshed)
    );
    assert_eq!(
        lease.authorize_url(now, "https://evil.example/v1", None, false),
        Err(LeaseError::DestinationDenied)
    );
    assert_eq!(
        lease.authorize_url(now, "https://evil.example/v1", Some(turn), false,),
        Err(LeaseError::RedirectDenied)
    );
    assert_eq!(
        lease.authorize_url(now, "https://ai-gateway.vercel.sh/v1/models", Some(turn), false,),
        Ok(LeaseAuthorization::Injected)
    );
    assert_eq!(
        lease.authorize_url(now, "https://user:secret@ai-gateway.vercel.sh/v1", None, false),
        Err(LeaseError::DestinationDenied)
    );

    lease.revoke();
    assert_eq!(lease.authorize_url(now, turn, None, false), Err(LeaseError::Revoked));
}
