//! Host-owned provider activation without credential material crossing WIT.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};

#[cfg(test)]
use async_trait::async_trait;
use futures_util::Stream;
use futures_util::task::AtomicWaker;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderAdmissionError, ProviderError, ProviderRequest, RequestData, StreamEvent,
};
pub use trogonai_harness_gateway::HostProviderBackend;
use trogonai_harness_gateway::model_catalog::CatalogEntry;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_types::{ContentHash, HostProviderBinding, ModelId, ProviderId, UnixMillis};

use crate::host_provider_adapter::{HostProviderAdmission, NativeEventProducer};
use crate::provider_component::trogonstack::trogonai_provider::types as wit;
use crate::provider_conversion::{ProviderConversionError, request_from_wit};
use crate::{HostPolicy, StoreScope};
use futures_util::StreamExt;

/// A host-owned credential authority generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseGeneration(u64);

impl LeaseGeneration {
    /// Names one immutable generation of host authority.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

/// The non-secret authority bound to one provider backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderLeaseBinding {
    route: ProviderId,
    generation: LeaseGeneration,
    expires_at: Option<UnixMillis>,
}

impl ProviderLeaseBinding {
    /// Binds a lease to one route, generation, and optional expiry.
    #[must_use]
    pub const fn new(route: ProviderId, generation: LeaseGeneration, expires_at: Option<UnixMillis>) -> Self {
        Self {
            route,
            generation,
            expires_at,
        }
    }

    /// The route this authority may reach.
    #[must_use]
    pub const fn route(self) -> ProviderId {
        self.route
    }
}

#[derive(Debug)]
struct ProviderLeaseState {
    generation: AtomicU64,
    revoked: AtomicBool,
    in_flight: AtomicBool,
    // Only the single-flight permit holder registers a waiter.
    bound_waiter: AtomicWaker,
}

/// A host-owned lease. It contains no credential bytes.
#[derive(Debug, Clone)]
pub struct HostProviderLease {
    binding: ProviderLeaseBinding,
    state: Arc<ProviderLeaseState>,
}

impl HostProviderLease {
    /// Mints authority for one backend route.
    #[must_use]
    pub fn new(binding: ProviderLeaseBinding) -> Self {
        Self {
            state: Arc::new(ProviderLeaseState {
                generation: AtomicU64::new(binding.generation.0),
                revoked: AtomicBool::new(false),
                in_flight: AtomicBool::new(false),
                bound_waiter: AtomicWaker::new(),
            }),
            binding,
        }
    }

    /// Invalidates this lease immediately.
    pub fn revoke(&self) {
        self.state.revoked.store(true, Ordering::Release);
        self.state.bound_waiter.wake();
    }

    /// Moves host authority to another generation, making this binding stale.
    pub fn rotate_to(&self, generation: LeaseGeneration) {
        self.state.generation.store(generation.0, Ordering::Release);
        self.state.bound_waiter.wake();
    }

    pub(crate) fn validate(&self, route: ProviderId, now: UnixMillis) -> Result<(), LeaseError> {
        if !self.binding.route.same_authority(route) {
            return Err(LeaseError::RouteMismatch);
        }
        if self.state.revoked.load(Ordering::Acquire) {
            return Err(LeaseError::Revoked);
        }
        if self.state.generation.load(Ordering::Acquire) != self.binding.generation.0 {
            return Err(LeaseError::Stale);
        }
        if self.binding.expires_at.is_some_and(|expiry| now >= expiry) {
            return Err(LeaseError::Expired);
        }
        Ok(())
    }

    fn acquire(&self, route: ProviderId, now: UnixMillis) -> Result<LeasePermit, LeaseError> {
        self.validate(route, now)?;
        self.state
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| LeaseError::Conflict)?;
        Ok(LeasePermit {
            state: Arc::clone(&self.state),
        })
    }

    /// Authorizes one provider URL before the host may inject a credential.
    ///
    /// The result says whether the host injected an already-live credential or
    /// one it just refreshed. It does not carry credential bytes. A redirect is
    /// authorized only when it stays on the same trusted origin.
    pub fn authorize_url(
        &self,
        now: UnixMillis,
        url: &str,
        redirect_from: Option<&str>,
        refreshed: bool,
    ) -> Result<LeaseAuthorization, LeaseError> {
        self.validate(self.binding.route, now)?;
        let origin = request_origin(url).ok_or(if redirect_from.is_some() {
            LeaseError::RedirectDenied
        } else {
            LeaseError::DestinationDenied
        })?;
        if !trogonai_harness_gateway::GatewayEndpoint::is_trusted_origin(&origin) {
            return Err(if redirect_from.is_some() {
                LeaseError::RedirectDenied
            } else {
                LeaseError::DestinationDenied
            });
        }
        if let Some(source) = redirect_from {
            let source_origin = request_origin(source).ok_or(LeaseError::RedirectDenied)?;
            if source_origin != origin {
                return Err(LeaseError::RedirectDenied);
            }
        }
        Ok(if refreshed {
            LeaseAuthorization::Refreshed
        } else {
            LeaseAuthorization::Injected
        })
    }
}

/// What the host did with a credential it kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseAuthorization {
    /// The request uses authority that was already live.
    Injected,
    /// The host refreshed the authority before this request.
    Refreshed,
}

fn request_origin(url: &str) -> Option<String> {
    let uri = http::Uri::try_from(url).ok()?;
    let scheme = uri.scheme_str()?;
    let authority = uri.authority()?;
    if authority.as_str().contains('@') {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

/// Why a host-owned provider lease refused an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LeaseError {
    /// The service and lease name different provider routes.
    #[error("provider lease route does not match the backend")]
    RouteMismatch,
    /// The host revoked this authority.
    #[error("provider lease was revoked")]
    Revoked,
    /// The host rotated to a newer authority generation.
    #[error("provider lease authority is stale")]
    Stale,
    /// The lease reached its host-clock expiry.
    #[error("provider lease expired")]
    Expired,
    /// A turn already owns this single-flight lease.
    #[error("provider lease is already in use")]
    Conflict,
    /// The request URL is not a gateway origin this lease may reach.
    #[error("provider lease destination is not allowed")]
    DestinationDenied,
    /// A redirect leaves the origin this lease authorized.
    #[error("provider lease redirect is not allowed")]
    RedirectDenied,
}

struct LeasePermit {
    state: Arc<ProviderLeaseState>,
}

impl Drop for LeasePermit {
    fn drop(&mut self) {
        self.state.bound_waiter.take();
        self.state.in_flight.store(false, Ordering::Release);
    }
}

struct LeaseAdmission<'a> {
    lease: &'a HostProviderLease,
    route: ProviderId,
    clock: &'a dyn Clock,
    admission: HostProviderAdmission,
}

impl LeaseAdmission<'_> {
    fn was_admitted(&self) -> bool {
        self.admission.was_admitted()
    }
}

impl ProviderAdmission for LeaseAdmission<'_> {
    fn admit(&self) -> Result<(), ProviderAdmissionError> {
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(i64::MAX));
        self.lease
            .validate(self.route, now)
            .map_err(|error| ProviderAdmissionError::Refused(error.to_string()))?;
        self.admission.admit()
    }
}

struct BoundAdmission<'a> {
    service: &'a HostProviderService,
    context: &'a BoundProviderContext,
    expected: HostProviderBinding,
    model: ModelId,
    admission: HostProviderAdmission,
}

impl ProviderAdmission for BoundAdmission<'_> {
    fn admit(&self) -> Result<(), ProviderAdmissionError> {
        self.service
            .validate_bound(self.context, self.expected, &self.model)
            .map_err(|error| ProviderAdmissionError::Refused(error.to_string()))?;
        self.admission.admit()
    }
}

/// Explicit durable authority supplied by trusted host configuration.
#[derive(Debug, Clone)]
pub struct DurableProviderRegistration {
    product_digest: Option<ContentHash>,
    binding: HostProviderBinding,
    scope: StoreScope,
    allowed_model: ModelId,
}

impl DurableProviderRegistration {
    /// Binds the actual configured backend to one scope, authority and model.
    #[must_use]
    pub fn new(binding: HostProviderBinding, scope: StoreScope, allowed_model: ModelId) -> Self {
        Self {
            product_digest: None,
            binding,
            scope,
            allowed_model,
        }
    }
}

/// Current host context; no field is accepted from a component request.
pub struct BoundProviderContext {
    scope: StoreScope,
    policy: Arc<dyn HostPolicy>,
}

impl BoundProviderContext {
    /// Retains the actual embedding scope and policy for this call.
    #[must_use]
    pub fn new(scope: StoreScope, policy: Arc<dyn HostPolicy>) -> Self {
        Self { scope, policy }
    }
}

/// Why explicit bound provider delivery was refused before backend work.
#[derive(Debug, thiserror::Error)]
pub enum ProviderBindingError {
    /// The selected service was not admitted for durable use.
    #[error("provider has no durable host registration")]
    MissingRegistration,
    /// Expected evidence does not name the current admitted service.
    #[error("provider binding does not match current host registration")]
    BindingMismatch,
    /// This embedding is outside the admitted host scope.
    #[error("provider registration does not match current host scope")]
    ScopeMismatch,
    /// The current host policy refused session access.
    #[error("current host policy refused provider access")]
    PolicyDenied,
    /// The request is not for the one admitted model.
    #[error("provider registration does not admit this model")]
    ModelDenied,
    /// Existing provider lease or backend policy refused the call.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// Bound delivery is not available for this service.
    #[error("bound provider delivery is not implemented")]
    DeliveryUnsupported,
}

/// Active host provider instance bound to one credential lease.
pub struct HostProviderService {
    route: ProviderId,
    backend: Arc<dyn HostProviderBackend>,
    lease: HostProviderLease,
    clock: Arc<dyn Clock>,
    durable_registration: Option<DurableProviderRegistration>,
}

impl HostProviderService {
    /// Injects a real host backend and its non-secret lease.
    #[must_use]
    pub fn new(
        route: ProviderId,
        backend: Arc<dyn HostProviderBackend>,
        lease: HostProviderLease,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            route,
            backend,
            lease,
            clock,
            durable_registration: None,
        }
    }

    /// Install one managed turn using only the registration supplied by the
    /// backend. Measure the loaded product independently of that registration.
    /// The host owns the store scope and may withdraw its own lease.
    pub fn managed(
        backend: Arc<dyn HostProviderBackend>,
        scope: StoreScope,
        product_digest: ContentHash,
        lease: HostProviderLease,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ProviderBindingError> {
        let service = Self::new(ProviderId::Gateway, backend, lease, clock);
        service.validate_lease()?;
        let registration = service
            .backend
            .managed_registration()?
            .ok_or(ProviderBindingError::MissingRegistration)?;
        if product_digest != registration.product_digest {
            return Err(ProviderBindingError::BindingMismatch);
        }
        Ok(service.with_durable_registration(DurableProviderRegistration {
            binding: registration.binding,
            scope,
            allowed_model: registration.model,
            product_digest: Some(product_digest),
        }))
    }

    pub(crate) fn managed_model(&self, context: &BoundProviderContext) -> Result<&ModelId, ProviderBindingError> {
        self.current_binding(context)?;
        self.durable_registration
            .as_ref()
            .map(|registration| &registration.allowed_model)
            .ok_or(ProviderBindingError::MissingRegistration)
    }

    /// Admits the immutable backend selected by this service for explicit durable use.
    #[must_use]
    pub fn with_durable_registration(mut self, registration: DurableProviderRegistration) -> Self {
        self.durable_registration = Some(registration);
        self
    }

    /// Reads actual admitted identity without starting work or acquiring a permit.
    pub fn current_binding(
        &self,
        context: &BoundProviderContext,
    ) -> Result<Option<HostProviderBinding>, ProviderBindingError> {
        context
            .policy
            .session_access()
            .map_err(|_| ProviderBindingError::PolicyDenied)?;
        self.validate_lease()?;
        let managed = self.backend.managed_registration()?;
        let Some(registration) = &self.durable_registration else {
            return if managed.is_some() {
                Err(ProviderBindingError::MissingRegistration)
            } else {
                Ok(None)
            };
        };
        if let Some(expected) = managed {
            if self.route != ProviderId::Gateway || expected.binding != registration.binding {
                return Err(ProviderBindingError::BindingMismatch);
            }
            if expected.model != registration.allowed_model {
                return Err(ProviderBindingError::ModelDenied);
            }
            if registration.product_digest != Some(expected.product_digest) {
                return Err(ProviderBindingError::BindingMismatch);
            }
        }
        if registration.scope != context.scope {
            return Err(ProviderBindingError::ScopeMismatch);
        }
        Ok(Some(registration.binding))
    }

    /// Delivers once through this actual registered backend under current authority.
    pub async fn stream_bound(
        self: &Arc<Self>,
        context: &BoundProviderContext,
        expected: HostProviderBinding,
        request: ProviderRequest,
    ) -> Result<EventStream, ProviderBindingError> {
        self.validate_bound(context, expected, &request.model)?;
        let permit = self
            .lease
            .acquire(self.route, self.now())
            .map_err(lease_provider_error)?;
        let admission = BoundAdmission {
            service: self.as_ref(),
            context,
            expected,
            model: request.model.clone(),
            admission: HostProviderAdmission::default(),
        };
        let delivery = BoundDelivery {
            service: Arc::clone(self),
            policy: Arc::clone(&context.policy),
        };
        let mut start = self.backend.stream_admitted(request, &admission);
        let stream = std::future::poll_fn(|cx| match delivery.poll_live(cx, |cx| start.as_mut().poll(cx)) {
            Some(result) => result,
            None if admission.admission.was_admitted() => Poll::Ready(Err(withdrawn())),
            None => Poll::Ready(Err(ProviderError::Unauthorized("provider admission withdrawn".into()))),
        })
        .await?;
        if !admission.admission.was_admitted() {
            return Err(
                ProviderError::Unauthorized("provider backend did not consume host admission".to_owned()).into(),
            );
        }
        Ok(Box::pin(BoundEventStream {
            stream: Some(LeasedEventStream {
                stream,
                _permit: permit,
            }),
            delivery,
            terminal: false,
        }))
    }

    fn validate_bound(
        &self,
        context: &BoundProviderContext,
        expected: HostProviderBinding,
        model: &ModelId,
    ) -> Result<(), ProviderBindingError> {
        let current = self
            .current_binding(context)?
            .ok_or(ProviderBindingError::MissingRegistration)?;
        if current != expected {
            return Err(ProviderBindingError::BindingMismatch);
        }
        let registration = self
            .durable_registration
            .as_ref()
            .ok_or(ProviderBindingError::MissingRegistration)?;
        if model != &registration.allowed_model {
            return Err(ProviderBindingError::ModelDenied);
        }
        Ok(())
    }

    pub(crate) const fn route(&self) -> ProviderId {
        self.route
    }

    /// Reads the catalog only while the same lease remains valid.
    pub async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.validate_lease()?;
        self.backend.models().await
    }

    /// Reads what each model can do only while the same lease remains valid.
    pub async fn model_catalog(&self) -> Result<Vec<CatalogEntry>, ProviderError> {
        self.validate_lease()?;
        let mut catalog = self.backend.model_catalog().await?;
        if self.route != ProviderId::Gateway {
            for entry in &mut catalog {
                entry.premium_latency = trogonai_harness_types::service_tier::PremiumLatencyCapability::Unsupported;
            }
        }
        Ok(catalog)
    }

    /// Starts a non-buffering native stream and holds the lease until drop.
    pub async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        if self.backend.managed_registration()?.is_some() {
            return Err(ProviderError::Unauthorized(
                "managed provider requires a bound request".into(),
            ));
        }
        let now = self.now();
        let permit = self.lease.acquire(self.route, now).map_err(lease_provider_error)?;
        let admission = LeaseAdmission {
            lease: &self.lease,
            route: self.route,
            clock: self.clock.as_ref(),
            admission: HostProviderAdmission::default(),
        };
        let stream = self.backend.stream_admitted(request, &admission).await?;
        if !admission.was_admitted() {
            return Err(ProviderError::Unauthorized(
                "provider backend did not consume host admission".to_owned(),
            ));
        }
        Ok(Box::pin(LeasedEventStream {
            stream,
            _permit: permit,
        }))
    }

    /// Converts a component request and returns its non-buffering host producer.
    pub async fn stream_component(
        &self,
        request: wit::TurnRequest,
    ) -> Result<NativeEventProducer, HostProviderServiceError> {
        let request = provider_request(request_from_wit(request)?);
        let stream = self.stream(request).await?;
        Ok(NativeEventProducer::new(stream))
    }

    pub(crate) async fn stream_component_observed(
        &self,
        request: wit::TurnRequest,
        observe: impl Fn(crate::application_authority::ProviderStreamId, &StreamEvent) -> Result<(), ProviderError>
        + Send
        + Sync
        + 'static,
    ) -> Result<NativeEventProducer, HostProviderServiceError> {
        static NEXT_STREAM: AtomicU64 = AtomicU64::new(1);
        #[allow(
            deprecated,
            reason = "`try_update` is stable since Rust 1.95, after this crate's MSRV of 1.90"
        )]
        let generation = NEXT_STREAM
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| value.checked_add(1))
            .map(crate::application_authority::ProviderStreamId)
            .map_err(|_| ProviderError::Malformed("provider stream identity exhausted".into()))?;
        let request = provider_request(request_from_wit(request)?);
        let stream = self.stream(request).await?;
        Ok(NativeEventProducer::new(Box::pin(stream.map(move |event| {
            event.and_then(|event| {
                observe(generation, &event)?;
                Ok(event)
            })
        }))))
    }

    fn validate_lease(&self) -> Result<(), ProviderError> {
        self.lease
            .validate(self.route, self.now())
            .map_err(lease_provider_error)
    }

    fn now(&self) -> UnixMillis {
        UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(i64::MAX))
    }
}

pub(crate) fn provider_request(request: RequestData) -> ProviderRequest {
    let RequestData {
        model,
        mut instructions,
        messages,
        tools,
        tool_choice,
        options,
        images,
    } = request;
    let mut rebased_images = trogonai_harness_contracts::provider::VerifiedImages::none();
    for index in images.message_indexes() {
        rebased_images.attach(instructions.len() + index, images.for_message(index).to_vec());
    }
    instructions.extend(messages);
    let mut advertised = tools.advertised;
    advertised.extend(tools.additional);
    ProviderRequest {
        model,
        messages: instructions,
        tools: advertised,
        selected_dynamic: tools.selected_dynamic,
        tool_choice,
        options,
        images: rebased_images,
    }
}

/// A component request failed before its stream could be exported.
#[derive(Debug, thiserror::Error)]
pub enum HostProviderServiceError {
    /// The component supplied malformed provider data.
    #[error(transparent)]
    Conversion(#[from] ProviderConversionError),
    /// The lease or real backend refused the request.
    #[error(transparent)]
    Provider(#[from] ProviderError),
}

fn lease_provider_error(error: LeaseError) -> ProviderError {
    ProviderError::Unauthorized(error.to_string())
}

struct LeasedEventStream {
    stream: EventStream,
    _permit: LeasePermit,
}

impl Stream for LeasedEventStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.stream.as_mut().poll_next(cx)
    }
}

fn withdrawn() -> ProviderError {
    ProviderError::OutcomeUnknown("host access ended after provider admission".into())
}

// The service, scope and admitted model are fixed for this operation.
// The lease and Session policy can still change while a backend is polled.
struct BoundDelivery {
    service: Arc<HostProviderService>,
    policy: Arc<dyn HostPolicy>,
}

impl BoundDelivery {
    fn live(&self) -> bool {
        self.policy.session_access().is_ok() && self.service.validate_lease().is_ok()
    }

    fn poll_live<T>(&self, cx: &mut Context<'_>, poll: impl FnOnce(&mut Context<'_>) -> Poll<T>) -> Option<Poll<T>> {
        let waiter = &self.service.lease.state.bound_waiter;
        waiter.register(cx.waker());
        if !self.live() {
            return None;
        }
        let result = poll(cx);
        if result.is_ready() {
            waiter.take();
        }
        self.live().then_some(result)
    }
}

struct BoundEventStream {
    stream: Option<LeasedEventStream>,
    delivery: BoundDelivery,
    terminal: bool,
}

impl Stream for BoundEventStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let Some(stream) = this.stream.as_mut() else {
            return Poll::Ready(None);
        };
        let result = this.delivery.poll_live(cx, |cx| Pin::new(stream).poll_next(cx));
        match result {
            None => {
                this.stream.take();
                Poll::Ready((!this.terminal).then(|| Err(withdrawn())))
            }
            Some(Poll::Ready(None)) => {
                this.stream.take();
                Poll::Ready(None)
            }
            Some(item) => {
                if matches!(item, Poll::Ready(Some(Err(_) | Ok(StreamEvent::Finished(_))))) {
                    this.terminal = true;
                }
                item
            }
        }
    }
}

#[cfg(test)]
mod tests;
