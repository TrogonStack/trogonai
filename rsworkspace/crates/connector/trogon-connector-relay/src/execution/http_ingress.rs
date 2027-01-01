//! Native HTTPS ingress adapter for the Connector relay.
//!
//! The adapter joins three existing boundaries without widening them:
//!
//! 1. [`FiniteHttp1Parser`] proves the trusted HTTPS origin, exact finite
//!    framing and request bounds before any nonce is consumed.
//! 2. [`IngressAdmissionPort`] resolves the live authoritative admission and
//!    durably records acceptance for the verified binding/context.
//! 3. [`HttpAdmission`] consumes the invocation nonce and
//!    [`JournaledHttpExecutor::execute_claimed`] performs the existing
//!    acceptance, optional broker acquisition, revalidation, send-intent and
//!    single-effect path.
//!
//! One [`IngressBudget`] permit and one [`IngressDeadline`] cover the whole
//! operation from ingress through the provider effect. Only a durable
//! `Completed` outcome releases a buffered response or allows the listener
//! to finish a provisional model stream. Before streaming begins, failures
//! can still use a typed relay error. Afterwards the listener interrupts
//! the stream. The journal owns recovery of uncertain effects.
//!
//! # Socket integration still required
//!
//! This module deliberately does not terminate TLS or read sockets. A native
//! listener must still:
//!
//! - terminate TLS for the configured relay origin and construct
//!   [`TrustedHttpsEndpoint`] only after a successful handshake. Plaintext,
//!   h2c, CONNECT, TRACE and protocol upgrades must be refused;
//! - restrict the listener to the trusted supervisor network/identity. The
//!   HTTPS origin authenticates the relay endpoint, not the caller;
//! - bound reads before allocation: the head may not exceed the configured
//!   header section plus request target, and the transfer-coded body may not
//!   exceed the content bound plus chunk framing. [`ParsedHead::body_framing`]
//!   and [`ChunkedBodyDecoder`] provide the exact read contract;
//! - pass exactly one request's bytes. Extra or pipelined bytes are refused;
//!   connections are closed after the response, including bodyless responses;
//! - apply [`IngressDeadline`] to reads and writes, and write the buffered
//!   response with fresh framing. The transport removes upstream
//!   `Transfer-Encoding`, so the writer must add an exact `Content-Length` or
//!   chunked framing and must never write a body for HEAD/204/304;
//! - provide an equivalent strict HTTP/2 adapter, or refuse HTTP/2. A
//!   pre-decoded HTTP/1.1 or HTTP/2 request cannot be accepted by this module
//!   because it carries no proof of duplicate Content-Length, conflicting
//!   framing, obs-fold, chunk extension, trailer or connection-close
//!   semantics. Such an adapter must preserve this typed parser seam and
//!   prove those properties before constructing a [`ParsedIngressRequest`].
//!
//! Header values are represented as UTF-8 strings by the existing admission
//! API, so non-UTF-8 obs-text is refused. The adapter also cannot observe
//! Session/attempt end beyond the supplied grant expiry; live revalidation
//! remains authoritative.

mod framing;

pub use framing::{
    BodyFraming, ChunkedBodyDecoder, ChunkedProgress, FiniteHttp1Parser, ParsedHead, ParsedIngressRequest,
    RawHttpRequest,
};

use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::{Message as _, MessageField};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::{DelegatedUse, GrantedUse};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionRateLimitSource, ConnectionRef, ConnectionUseMode, ConnectionUseResult,
    HttpTransportProfile, InvocationId, PrincipalId, ProviderAccountRef, ProxyBindingRef,
};
use trogonai_connections_proto::access::v1alpha1::ConnectionProxyFailure;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionPurpose, ConnectorCredentialUse, connector_credential_use,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef;

use super::http_admission::{HttpAdmission, HttpAdmissionFailure, HttpAdmissionRequest, HttpProofError};
use super::http_transport::{
    ABSOLUTE_MAX_HEADER_FIELDS, ABSOLUTE_MAX_HEADER_SECTION, ABSOLUTE_MAX_IN_FLIGHT_PER_GRANT,
    ABSOLUTE_MAX_REQUEST_CONTENT, ABSOLUTE_MAX_REQUEST_TARGET, ABSOLUTE_TOTAL_DEADLINE, MAX_MODEL_STREAM_DEADLINE,
    TransportLimits,
};
use super::journaled_http::{
    AdmittedHttpBinding, HttpEffectResponse, HttpInvocationDenial, HttpResponseRejection, JournaledHttpError,
    JournaledHttpExecutor, JournaledHttpOutcome, NotSentReason, UnknownOutcomeReason,
};
use super::{AcceptanceAcknowledgement, AdmissionError, AuthorizedUse, WorkloadUse};
use crate::journal::RelayJournal;

/// Why a request or ingress configuration was refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum IngressError {
    #[error("the trusted relay origin is invalid")]
    InvalidOrigin,
    #[error("the trusted HTTPS endpoint does not match the admitted binding")]
    EndpointMismatch,
    #[error("ingress limits are invalid")]
    InvalidLimits,
    #[error("the ingress concurrency budget is exhausted")]
    AtCapacity,
    #[error("the HTTP request head is invalid")]
    InvalidHead,
    #[error("the HTTP request framing is invalid")]
    InvalidFraming,
    #[error("the HTTP request target is invalid")]
    InvalidTarget,
    #[error("the HTTP request target exceeds the finite bound")]
    RequestTargetTooLarge,
    #[error("the HTTP request has too many header fields")]
    TooManyHeaders,
    #[error("the HTTP request header section exceeds the finite bound")]
    HeadersTooLarge,
    #[error("the HTTP request content exceeds the finite bound")]
    ContentTooLarge,
    #[error("an HTTP header is invalid")]
    InvalidHeader,
    #[error("an HTTP header is duplicated")]
    DuplicateHeader,
    #[error("an HTTP framing or hop-by-hop header is not permitted")]
    ForbiddenFramingHeader,
    #[error("an HTTP header is not supported by the finite profile")]
    UnsupportedHeader,
    #[error("the HTTP request content coding is not supported")]
    ContentCoding,
    #[error("the HTTP request has no Host field")]
    MissingHost,
    #[error("the HTTP request host is not the trusted relay origin")]
    HostMismatch,
    #[error("the HTTP request body framing is incomplete or inconsistent")]
    BodyFraming,
    #[error("the HTTP method may not carry request content")]
    BodyNotAllowed,
    #[error("the chunked request body is invalid")]
    ChunkedBody,
    #[error("the HTTP request has bytes beyond its declared message")]
    TrailingBytes,
    #[error("the HTTP version is not supported")]
    UnsupportedVersion,
    #[error("the HTTP method is not supported")]
    UnsupportedMethod,
}

/// Why the ingress adapter could not be assembled.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum IngressSetupError {
    #[error("tenant is required")]
    MissingTenant,
    #[error("the admission and executor bindings differ")]
    BindingMismatch,
    #[error("the trusted HTTPS endpoint does not match the binding relay origin")]
    EndpointMismatch,
    #[error("the configured grant expiry differs from the admitted binding")]
    GrantExpiryMismatch,
    #[error("the grant expiry is invalid")]
    InvalidGrantExpiry,
    #[error("the trusted relay origin is invalid")]
    Origin(#[from] IngressError),
}

/// A validated HTTPS origin for the relay endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustedHttpsOrigin {
    origin: String,
    host: String,
    port: u16,
}

impl TrustedHttpsOrigin {
    /// Parses the configured `ProxyBinding.relay_origin`.
    pub fn parse(origin: &str) -> Result<Self, IngressError> {
        if origin.ends_with('/') {
            return Err(IngressError::InvalidOrigin);
        }
        let url = reqwest::Url::parse(origin).map_err(|_| IngressError::InvalidOrigin)?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(IngressError::InvalidOrigin);
        }
        let host = url.host_str().ok_or(IngressError::InvalidOrigin)?.to_ascii_lowercase();
        if host.is_empty() || host.ends_with('.') {
            return Err(IngressError::InvalidOrigin);
        }
        let port = url.port_or_known_default().ok_or(IngressError::InvalidOrigin)?;
        Ok(Self {
            origin: origin.to_owned(),
            host,
            port,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.origin
    }

    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Whether an HTTP Host/`:authority` value names this exact origin.
    #[must_use]
    pub fn matches_authority(&self, authority: &str) -> bool {
        let Ok(url) = reqwest::Url::parse(&format!("https://{authority}")) else {
            return false;
        };
        if !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return false;
        }
        let Some(host) = url.host_str() else {
            return false;
        };
        let Some(port) = url.port_or_known_default() else {
            return false;
        };
        host.eq_ignore_ascii_case(&self.host) && port == self.port
    }
}

/// Marker that a TLS listener terminated HTTPS for the configured origin.
///
/// The constructor performs no TLS work. It must be called only by the socket
/// layer after a successful handshake for [`TrustedHttpsOrigin`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustedHttpsEndpoint {
    origin: TrustedHttpsOrigin,
}

impl TrustedHttpsEndpoint {
    #[must_use]
    pub const fn from_terminated_tls(origin: TrustedHttpsOrigin) -> Self {
        Self { origin }
    }

    #[must_use]
    pub const fn origin(&self) -> &TrustedHttpsOrigin {
        &self.origin
    }
}

/// Request, deadline and concurrency limits for one ingress.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IngressLimits {
    transport: TransportLimits,
    process_concurrency: usize,
}

impl Default for IngressLimits {
    fn default() -> Self {
        Self {
            transport: TransportLimits::platform(),
            process_concurrency: DEFAULT_INGRESS_PROCESS_CONCURRENCY,
        }
    }
}

impl IngressLimits {
    pub fn new(transport: TransportLimits, process_concurrency: usize) -> Result<Self, IngressError> {
        if process_concurrency == 0
            || transport.max_request_content > ABSOLUTE_MAX_REQUEST_CONTENT
            || transport.max_request_header_section == 0
            || transport.max_request_header_section > ABSOLUTE_MAX_HEADER_SECTION
            || transport.max_header_fields == 0
            || transport.max_header_fields > ABSOLUTE_MAX_HEADER_FIELDS
            || transport.max_request_target == 0
            || transport.max_request_target > ABSOLUTE_MAX_REQUEST_TARGET
            || transport.total_deadline.is_zero()
            || transport.total_deadline > ABSOLUTE_TOTAL_DEADLINE
            || transport.model_stream_deadline.is_zero()
            || transport.model_stream_deadline > MAX_MODEL_STREAM_DEADLINE
            || transport.max_in_flight_per_grant == 0
            || transport.max_in_flight_per_grant > ABSOLUTE_MAX_IN_FLIGHT_PER_GRANT
        {
            return Err(IngressError::InvalidLimits);
        }
        Ok(Self {
            transport,
            process_concurrency,
        })
    }

    #[must_use]
    pub const fn transport(self) -> TransportLimits {
        self.transport
    }

    pub(super) fn with_deadline_caps(mut self, limits: &TransportLimits) -> Self {
        self.transport.total_deadline = self.transport.total_deadline.min(limits.total_deadline);
        self.transport.model_stream_deadline = self.transport.model_stream_deadline.min(limits.stream_deadline());
        self
    }

    #[must_use]
    pub const fn process_concurrency(self) -> usize {
        self.process_concurrency
    }

    #[must_use]
    pub const fn max_request_content(self) -> usize {
        self.transport.max_request_content
    }

    #[must_use]
    pub const fn max_request_header_section(self) -> usize {
        self.transport.max_request_header_section
    }

    #[must_use]
    pub const fn max_header_fields(self) -> usize {
        self.transport.max_header_fields
    }

    #[must_use]
    pub const fn max_request_target(self) -> usize {
        self.transport.max_request_target
    }

    #[must_use]
    pub const fn total_deadline(self) -> Duration {
        self.transport.total_deadline
    }

    #[must_use]
    pub const fn max_in_flight_per_grant(self) -> usize {
        self.transport.max_in_flight_per_grant
    }
}

/// Process-wide admission budget with a per-grant cap.
///
/// Acquisition is non-blocking. A caller at capacity is refused instead of
/// joining an unbounded wait queue.
#[derive(Debug)]
pub struct IngressBudget {
    process: Arc<Semaphore>,
    per_grant: Mutex<std::collections::HashMap<String, (usize, Weak<Semaphore>)>>,
}

impl Default for IngressBudget {
    fn default() -> Self {
        Self {
            process: Arc::new(Semaphore::new(DEFAULT_INGRESS_PROCESS_CONCURRENCY)),
            per_grant: Mutex::new(std::collections::HashMap::new()),
        }
    }
}

impl IngressBudget {
    pub fn new(process_limit: usize) -> Result<Self, IngressError> {
        if process_limit == 0 {
            return Err(IngressError::InvalidLimits);
        }
        Ok(Self {
            process: Arc::new(Semaphore::new(process_limit)),
            per_grant: Mutex::new(std::collections::HashMap::new()),
        })
    }

    #[cfg(test)]
    fn try_acquire(self: &Arc<Self>, grant_id: &str, per_grant_limit: usize) -> Result<IngressPermit, IngressError> {
        if per_grant_limit == 0 {
            return Err(IngressError::InvalidLimits);
        }
        let process = self
            .process
            .clone()
            .try_acquire_owned()
            .map_err(|_| IngressError::AtCapacity)?;
        let semaphore = {
            let mut grants = self.per_grant.lock().map_err(|_| IngressError::AtCapacity)?;
            grants.retain(|_, (_, weak)| weak.strong_count() > 0);
            match grants
                .get(grant_id)
                .and_then(|(limit, weak)| weak.upgrade().map(|semaphore| (*limit, semaphore)))
            {
                Some((limit, semaphore)) if limit == per_grant_limit => semaphore,
                Some(_) => return Err(IngressError::AtCapacity),
                None => {
                    let semaphore = Arc::new(Semaphore::new(per_grant_limit));
                    grants.insert(grant_id.to_owned(), (per_grant_limit, Arc::downgrade(&semaphore)));
                    semaphore
                }
            }
        };
        let grant = semaphore.try_acquire_owned().map_err(|_| IngressError::AtCapacity)?;
        Ok(IngressPermit {
            _process: process,
            _grant: grant,
        })
    }

    fn try_acquire_process(self: &Arc<Self>) -> Result<IngressProcessPermit, IngressError> {
        let process = self
            .process
            .clone()
            .try_acquire_owned()
            .map_err(|_| IngressError::AtCapacity)?;
        Ok(IngressProcessPermit { _process: process })
    }

    fn try_acquire_grant(
        self: &Arc<Self>,
        grant_id: &str,
        per_grant_limit: usize,
    ) -> Result<OwnedSemaphorePermit, IngressError> {
        if per_grant_limit == 0 {
            return Err(IngressError::InvalidLimits);
        }
        let mut grants = self.per_grant.lock().map_err(|_| IngressError::AtCapacity)?;
        grants.retain(|_, (_, weak)| weak.strong_count() > 0);
        let semaphore = match grants
            .get(grant_id)
            .and_then(|(limit, weak)| weak.upgrade().map(|semaphore| (*limit, semaphore)))
        {
            Some((limit, semaphore)) if limit == per_grant_limit => semaphore,
            Some(_) => return Err(IngressError::AtCapacity),
            None => {
                let semaphore = Arc::new(Semaphore::new(per_grant_limit));
                grants.insert(grant_id.to_owned(), (per_grant_limit, Arc::downgrade(&semaphore)));
                semaphore
            }
        };
        semaphore.try_acquire_owned().map_err(|_| IngressError::AtCapacity)
    }
}

#[derive(Debug)]
#[cfg(test)]
struct IngressPermit {
    _process: OwnedSemaphorePermit,
    _grant: OwnedSemaphorePermit,
}

#[derive(Debug)]
struct IngressProcessPermit {
    _process: OwnedSemaphorePermit,
}

/// The single deadline for one ingress-to-effect operation.
#[derive(Clone, Copy, Debug)]
pub struct IngressDeadline {
    at: Instant,
}

impl IngressDeadline {
    #[must_use]
    pub fn start(total: Duration) -> Self {
        let now = Instant::now();
        Self {
            at: now.checked_add(total).unwrap_or(now),
        }
    }

    #[must_use]
    pub const fn at(at: Instant) -> Self {
        Self { at }
    }

    #[must_use]
    pub const fn instant(self) -> Instant {
        self.at
    }

    #[must_use]
    pub fn remaining(self) -> Option<Duration> {
        self.at.checked_duration_since(Instant::now())
    }

    #[must_use]
    pub fn is_elapsed(self) -> bool {
        Instant::now() >= self.at
    }

    fn narrow_to(&mut self, at: Instant) {
        if at < self.at {
            self.at = at;
        }
    }

    async fn run<F>(self, future: F, on_elapsed: IngressFailure) -> Result<F::Output, IngressFailure>
    where
        F: Future,
    {
        if self.is_elapsed() {
            return Err(on_elapsed);
        }
        match tokio::time::timeout_at(self.at, future).await {
            Ok(output) => Ok(output),
            Err(_) => Err(on_elapsed),
        }
    }
}

/// The budget permit and shared deadline held for one whole operation.
#[derive(Debug)]
pub struct IngressAdmission {
    _process: IngressProcessPermit,
    _grant: Option<OwnedSemaphorePermit>,
    deadline: IngressDeadline,
    stream_deadline: IngressDeadline,
}

impl IngressAdmission {
    pub(super) const fn stream_deadline(&self) -> IngressDeadline {
        self.stream_deadline
    }

    #[must_use]
    pub const fn deadline(&self) -> IngressDeadline {
        self.deadline
    }

    #[must_use]
    pub fn remaining(&self) -> Option<Duration> {
        self.deadline.remaining()
    }

    fn admit_grant(
        &mut self,
        budget: &Arc<IngressBudget>,
        grant_id: &str,
        per_grant_limit: usize,
    ) -> Result<(), IngressError> {
        if self._grant.is_none() {
            self._grant = Some(budget.try_acquire_grant(grant_id, per_grant_limit)?);
        }
        Ok(())
    }
}

/// Live attribution captured by the authoritative admission owner.
#[derive(Clone, Debug)]
pub struct AuthoritativeAttribution {
    connection_ref: ConnectionRef,
    principal: PrincipalId,
    tenant: NodeId,
    permit_ref: PolicyRuleRef,
    delegation: Option<DelegatedUse>,
    mode: ConnectionUseMode,
    authorization_generation: u64,
    request_bytes: u64,
}

impl AuthoritativeAttribution {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        connection_ref: ConnectionRef,
        principal: PrincipalId,
        tenant: NodeId,
        permit_ref: PolicyRuleRef,
        delegation: Option<DelegatedUse>,
        mode: ConnectionUseMode,
        authorization_generation: u64,
        request_bytes: u64,
    ) -> Self {
        Self {
            connection_ref,
            principal,
            tenant,
            permit_ref,
            delegation,
            mode,
            authorization_generation,
            request_bytes,
        }
    }

    #[must_use]
    pub const fn connection_ref(&self) -> &ConnectionRef {
        &self.connection_ref
    }

    #[must_use]
    pub const fn principal(&self) -> &PrincipalId {
        &self.principal
    }

    #[must_use]
    pub const fn tenant(&self) -> &NodeId {
        &self.tenant
    }

    #[must_use]
    pub const fn permit_ref(&self) -> &PolicyRuleRef {
        &self.permit_ref
    }

    #[must_use]
    pub const fn delegation(&self) -> Option<&DelegatedUse> {
        self.delegation.as_ref()
    }

    #[must_use]
    pub const fn mode(&self) -> ConnectionUseMode {
        self.mode
    }

    #[must_use]
    pub const fn authorization_generation(&self) -> u64 {
        self.authorization_generation
    }

    #[must_use]
    pub const fn request_bytes(&self) -> u64 {
        self.request_bytes
    }
}

/// Live authoritative state for the verified invocation.
#[derive(Clone, Debug)]
pub struct AuthoritativeAdmission {
    authorized_use: AuthorizedUse,
    credential_use: ConnectorCredentialUse,
    correlation_id: AuditCorrelationId,
    purpose: AcquisitionPurpose,
    attribution: Option<AuthoritativeAttribution>,
}

impl AuthoritativeAdmission {
    #[must_use]
    pub const fn new(
        granted_use: GrantedUse,
        credential_use: ConnectorCredentialUse,
        correlation_id: AuditCorrelationId,
        purpose: AcquisitionPurpose,
    ) -> Self {
        Self {
            authorized_use: AuthorizedUse::Session(granted_use),
            credential_use,
            correlation_id,
            purpose,
            attribution: None,
        }
    }

    #[must_use]
    pub const fn new_workload(
        workload_use: WorkloadUse,
        credential_use: ConnectorCredentialUse,
        correlation_id: AuditCorrelationId,
        purpose: AcquisitionPurpose,
    ) -> Self {
        Self {
            authorized_use: AuthorizedUse::Workload(workload_use),
            credential_use,
            correlation_id,
            purpose,
            attribution: None,
        }
    }

    #[must_use]
    pub fn with_attribution(mut self, attribution: AuthoritativeAttribution) -> Self {
        self.attribution = Some(attribution);
        self
    }

    #[must_use]
    pub const fn attribution(&self) -> Option<&AuthoritativeAttribution> {
        self.attribution.as_ref()
    }

    #[must_use]
    pub const fn granted_use(&self) -> Option<&GrantedUse> {
        self.authorized_use.granted_use()
    }

    #[must_use]
    pub const fn workload_use(&self) -> Option<&WorkloadUse> {
        self.authorized_use.workload_use()
    }

    #[must_use]
    pub const fn authorized_use(&self) -> &AuthorizedUse {
        &self.authorized_use
    }

    #[must_use]
    pub const fn credential_use(&self) -> &ConnectorCredentialUse {
        &self.credential_use
    }

    #[must_use]
    pub const fn correlation_id(&self) -> &AuditCorrelationId {
        &self.correlation_id
    }

    #[must_use]
    pub const fn purpose(&self) -> &AcquisitionPurpose {
        &self.purpose
    }

    fn validate(&self, context: &IngressAdmissionContext<'_>) -> Result<(), IngressFailure> {
        let Some(grant) = self.authorized_use.grant_ref() else {
            return Err(IngressFailure::GrantMismatch);
        };
        if context.binding_ref().grant_ref.as_option() != Some(grant) {
            return Err(IngressFailure::GrantMismatch);
        }
        let Some(connector_credential_use::Binding::HttpProxy(use_ref)) = self.credential_use.binding.as_ref() else {
            return Err(IngressFailure::GrantMismatch);
        };
        if use_ref.grant_ref.as_option() != Some(grant)
            || use_ref.binding_id.as_option() != context.binding_ref().binding_id.as_option()
        {
            return Err(IngressFailure::GrantMismatch);
        }
        if let Some(attribution) = &self.attribution
            && (attribution.tenant.value != context.tenant()
                || attribution.mode != ConnectionUseMode::HttpProxy
                || attribution.authorization_generation != context.binding().authorization_generation()
                || attribution.request_bytes != context.request_bytes())
        {
            return Err(IngressFailure::GrantMismatch);
        }
        if let AuthorizedUse::Workload(workload) = &self.authorized_use
            && (context.file_import_id() != workload.file_import_id.as_ref()
                || context.provider_account() != workload.provider_account.as_ref())
        {
            return Err(IngressFailure::GrantMismatch);
        }
        Ok(())
    }
}

/// Verified binding/context handed to the authoritative admission port.
#[derive(Clone, Copy, Debug)]
pub struct IngressAdmissionContext<'a> {
    tenant: &'a str,
    binding: &'a AdmittedHttpBinding,
    invocation_id: &'a InvocationId,
    binding_ref: &'a ProxyBindingRef,
    owner_fence: u64,
    request_bytes: u64,
    method: &'a str,
    target_uri: &'a str,
    file_import_id: Option<&'a FileImportId>,
    provider_account: Option<&'a ProviderAccountRef>,
}

impl<'a> IngressAdmissionContext<'a> {
    #[must_use]
    pub const fn tenant(&self) -> &'a str {
        self.tenant
    }

    #[must_use]
    pub const fn binding(&self) -> &'a AdmittedHttpBinding {
        self.binding
    }

    #[must_use]
    pub const fn invocation_id(&self) -> &'a InvocationId {
        self.invocation_id
    }

    #[must_use]
    pub const fn binding_ref(&self) -> &'a ProxyBindingRef {
        self.binding_ref
    }

    #[must_use]
    pub const fn owner_fence(&self) -> u64 {
        self.owner_fence
    }

    #[must_use]
    pub const fn request_bytes(&self) -> u64 {
        self.request_bytes
    }

    #[must_use]
    pub const fn method(&self) -> &'a str {
        self.method
    }

    #[must_use]
    pub const fn target_uri(&self) -> &'a str {
        self.target_uri
    }

    #[must_use]
    pub const fn file_import_id(&self) -> Option<&'a FileImportId> {
        self.file_import_id
    }

    #[must_use]
    pub const fn provider_account(&self) -> Option<&'a ProviderAccountRef> {
        self.provider_account
    }

    #[must_use]
    pub const fn with_file_import_id(mut self, file_import_id: &'a FileImportId) -> Self {
        self.file_import_id = Some(file_import_id);
        self
    }

    #[must_use]
    pub const fn with_provider_account(mut self, provider_account: &'a ProviderAccountRef) -> Self {
        self.provider_account = Some(provider_account);
        self
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub(crate) const fn for_test(
        tenant: &'a str,
        binding: &'a AdmittedHttpBinding,
        invocation_id: &'a InvocationId,
        binding_ref: &'a ProxyBindingRef,
        owner_fence: u64,
        request_bytes: u64,
        method: &'a str,
        target_uri: &'a str,
    ) -> Self {
        Self {
            tenant,
            binding,
            invocation_id,
            binding_ref,
            owner_fence,
            request_bytes,
            method,
            target_uri,
            file_import_id: None,
            provider_account: None,
        }
    }
}

/// Typed authoritative admission and durable acceptance port.
pub trait IngressAdmissionPort: Send + Sync {
    fn admit(
        &self,
        context: IngressAdmissionContext<'_>,
    ) -> impl Future<Output = Result<AuthoritativeAdmission, IngressAdmissionError>> + Send;

    fn record_acceptance(
        &self,
        context: IngressAdmissionContext<'_>,
        admission: &AuthoritativeAdmission,
    ) -> impl Future<Output = Result<AcceptanceAcknowledgement, IngressAdmissionError>> + Send;
}

/// Typed failures from the authoritative admission/acceptance owner.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum IngressAdmissionError {
    #[error("the grant, proof, Session, attempt or plan disagree")]
    GrantMismatch,
    #[error("the live permit refuses the invocation")]
    NotPermitted,
    #[error("the pinned release is blocked")]
    ReleaseBlocked,
    #[error("the requested restriction is not enforced")]
    UnsupportedRestriction,
    #[error("the connection is unavailable")]
    ConnectionUnavailable,
    #[error("the connection generation is superseded")]
    ConnectionSuperseded,
    #[error("the live projection is stale")]
    ProjectionStale { retry_after: Option<Duration> },
    #[error("the acceptance fact could not be made durable")]
    AuditUnavailable { retry_after: Option<Duration> },
    #[error("the provider is unavailable")]
    ProviderUnavailable { retry_after: Option<Duration> },
    #[error("a platform or provider budget refused the invocation")]
    RateLimited {
        limited_by: ConnectionRateLimitSource,
        retry_after: Option<Duration>,
    },
    #[error("the authoritative admission owner failed")]
    Internal,
}

/// Sanitized relay failure codes and their HTTP status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IngressFailure {
    GrantMismatch,
    NotPermitted,
    ReleaseBlocked,
    ConnectionUnavailable,
    ConnectionSuperseded,
    InputRejected,
    ProviderRateLimited {
        limited_by: ConnectionRateLimitSource,
        retry_after: Option<Duration>,
    },
    ProviderUnavailable {
        retry_after: Option<Duration>,
    },
    ResponseTooLarge,
    ProviderOutcomeUnknown,
    AuditUnavailable {
        retry_after: Option<Duration>,
    },
    InternalConnectionFailure,
    ProjectionStale {
        retry_after: Option<Duration>,
    },
    RequestReplayed,
    UnsupportedRestriction,
    CredentialResponseRejected,
    ProviderResponseRejected,
}

impl IngressFailure {
    #[must_use]
    pub const fn result(self) -> ConnectionUseResult {
        match self {
            Self::GrantMismatch => ConnectionUseResult::CONNECTION_USE_RESULT_GRANT_MISMATCH,
            Self::NotPermitted => ConnectionUseResult::CONNECTION_USE_RESULT_NOT_PERMITTED,
            Self::ReleaseBlocked => ConnectionUseResult::CONNECTION_USE_RESULT_RELEASE_BLOCKED,
            Self::ConnectionUnavailable => ConnectionUseResult::CONNECTION_USE_RESULT_CONNECTION_UNAVAILABLE,
            Self::ConnectionSuperseded => ConnectionUseResult::CONNECTION_USE_RESULT_CONNECTION_SUPERSEDED,
            Self::InputRejected => ConnectionUseResult::CONNECTION_USE_RESULT_INPUT_REJECTED,
            Self::ProviderRateLimited { .. } => ConnectionUseResult::CONNECTION_USE_RESULT_PROVIDER_RATE_LIMITED,
            Self::ProviderUnavailable { .. } => ConnectionUseResult::CONNECTION_USE_RESULT_PROVIDER_UNAVAILABLE,
            Self::ResponseTooLarge => ConnectionUseResult::CONNECTION_USE_RESULT_RESPONSE_TOO_LARGE,
            Self::ProviderOutcomeUnknown => ConnectionUseResult::CONNECTION_USE_RESULT_PROVIDER_OUTCOME_UNKNOWN,
            Self::AuditUnavailable { .. } => ConnectionUseResult::CONNECTION_USE_RESULT_AUDIT_UNAVAILABLE,
            Self::InternalConnectionFailure => ConnectionUseResult::CONNECTION_USE_RESULT_INTERNAL_CONNECTION_FAILURE,
            Self::ProjectionStale { .. } => ConnectionUseResult::CONNECTION_USE_RESULT_PROJECTION_STALE,
            Self::RequestReplayed => ConnectionUseResult::CONNECTION_USE_RESULT_REQUEST_REPLAYED,
            Self::UnsupportedRestriction => ConnectionUseResult::CONNECTION_USE_RESULT_UNSUPPORTED_RESTRICTION,
            Self::CredentialResponseRejected => ConnectionUseResult::CONNECTION_USE_RESULT_CREDENTIAL_RESPONSE_REJECTED,
            Self::ProviderResponseRejected => ConnectionUseResult::CONNECTION_USE_RESULT_PROVIDER_RESPONSE_REJECTED,
        }
    }

    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::GrantMismatch => 401,
            Self::NotPermitted | Self::ReleaseBlocked | Self::UnsupportedRestriction => 403,
            Self::ConnectionUnavailable | Self::ConnectionSuperseded | Self::RequestReplayed => 409,
            Self::InputRejected => 400,
            Self::ProviderRateLimited { .. } => 429,
            Self::ProviderUnavailable { .. }
            | Self::ResponseTooLarge
            | Self::CredentialResponseRejected
            | Self::ProviderResponseRejected => 502,
            Self::ProviderOutcomeUnknown => 504,
            Self::AuditUnavailable { .. } | Self::InternalConnectionFailure | Self::ProjectionStale { .. } => 503,
        }
    }

    #[must_use]
    pub const fn limited_by(self) -> Option<ConnectionRateLimitSource> {
        match self {
            Self::ProviderRateLimited { limited_by, .. } => Some(limited_by),
            _ => None,
        }
    }

    #[must_use]
    pub const fn retry_after(self) -> Option<Duration> {
        match self {
            Self::ProviderRateLimited { retry_after, .. }
            | Self::ProviderUnavailable { retry_after }
            | Self::AuditUnavailable { retry_after }
            | Self::ProjectionStale { retry_after } => retry_after,
            _ => None,
        }
    }
}

impl From<IngressError> for IngressFailure {
    fn from(error: IngressError) -> Self {
        match error {
            IngressError::AtCapacity => Self::ProviderRateLimited {
                limited_by: ConnectionRateLimitSource::CONNECTION_RATE_LIMIT_SOURCE_CONNECTION,
                retry_after: None,
            },
            IngressError::InvalidLimits | IngressError::EndpointMismatch => Self::InternalConnectionFailure,
            _ => Self::InputRejected,
        }
    }
}

impl From<IngressAdmissionError> for IngressFailure {
    fn from(error: IngressAdmissionError) -> Self {
        match error {
            IngressAdmissionError::GrantMismatch => Self::GrantMismatch,
            IngressAdmissionError::NotPermitted => Self::NotPermitted,
            IngressAdmissionError::ReleaseBlocked => Self::ReleaseBlocked,
            IngressAdmissionError::UnsupportedRestriction => Self::UnsupportedRestriction,
            IngressAdmissionError::ConnectionUnavailable => Self::ConnectionUnavailable,
            IngressAdmissionError::ConnectionSuperseded => Self::ConnectionSuperseded,
            IngressAdmissionError::ProjectionStale { retry_after } => Self::ProjectionStale { retry_after },
            IngressAdmissionError::AuditUnavailable { retry_after } => Self::AuditUnavailable { retry_after },
            IngressAdmissionError::ProviderUnavailable { retry_after } => Self::ProviderUnavailable { retry_after },
            IngressAdmissionError::RateLimited {
                limited_by,
                retry_after,
            } => Self::ProviderRateLimited {
                limited_by,
                retry_after,
            },
            IngressAdmissionError::Internal => Self::InternalConnectionFailure,
        }
    }
}

impl From<AdmissionError> for IngressFailure {
    fn from(error: AdmissionError) -> Self {
        match error {
            AdmissionError::MissingAcceptance | AdmissionError::AcceptanceMismatch => {
                Self::AuditUnavailable { retry_after: None }
            }
            _ => Self::GrantMismatch,
        }
    }
}

impl From<HttpInvocationDenial> for IngressFailure {
    fn from(denial: HttpInvocationDenial) -> Self {
        match denial {
            HttpInvocationDenial::Admission(error) => error.into(),
            HttpInvocationDenial::InputRejected => Self::InputRejected,
            HttpInvocationDenial::ClaimMismatch => Self::GrantMismatch,
            HttpInvocationDenial::InvalidOwnerFence => Self::InternalConnectionFailure,
            HttpInvocationDenial::GenerationSuperseded { .. } => Self::ConnectionSuperseded,
            HttpInvocationDenial::AuthorityUnavailable => Self::ProjectionStale { retry_after: None },
        }
    }
}

impl From<HttpResponseRejection> for IngressFailure {
    fn from(rejection: HttpResponseRejection) -> Self {
        match rejection {
            HttpResponseRejection::CredentialResponseRejected => Self::CredentialResponseRejected,
            HttpResponseRejection::ProviderResponseRejected => Self::ProviderResponseRejected,
            HttpResponseRejection::ResponseTooLarge => Self::ResponseTooLarge,
        }
    }
}

impl From<NotSentReason> for IngressFailure {
    fn from(reason: NotSentReason) -> Self {
        match reason {
            NotSentReason::AcceptanceNotAcknowledged | NotSentReason::SendIntentNotAcknowledged => {
                Self::AuditUnavailable { retry_after: None }
            }
            NotSentReason::CredentialUnavailable => Self::ProviderUnavailable { retry_after: None },
        }
    }
}

impl From<UnknownOutcomeReason> for IngressFailure {
    fn from(_: UnknownOutcomeReason) -> Self {
        Self::ProviderOutcomeUnknown
    }
}

/// A finite response or the durable result of a streamed invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IngressResponse {
    pub(super) streamed_bytes: Option<u64>,
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
}

impl IngressResponse {
    #[must_use]
    pub fn from_upstream(response: HttpEffectResponse) -> Self {
        let status = response.status();
        let headers = response.headers().to_vec();
        let streamed_bytes = response.streamed_bytes;
        let body = response.into_body();
        Self {
            status,
            headers,
            body,
            streamed_bytes,
        }
    }

    #[must_use]
    pub fn from_failure(failure: IngressFailure) -> Self {
        let message = ConnectionProxyFailure {
            result: failure.result().into(),
            limited_by: failure.limited_by().map(Into::into),
            retry_after: match failure.retry_after() {
                Some(duration) => MessageField::some(proto_duration(duration)),
                None => MessageField::none(),
            },
        };
        let encoded = URL_SAFE_NO_PAD.encode(message.encode_to_vec());
        Self {
            streamed_bytes: None,
            status: failure.status(),
            headers: vec![
                ("cache-control".to_owned(), b"no-store".to_vec()),
                ("trogon-connection-response".to_owned(), b"proxy".to_vec()),
                ("trogon-connection-failure".to_owned(), encoded.into_bytes()),
                ("content-length".to_owned(), b"0".to_vec()),
            ],
            body: Vec::new(),
        }
    }

    #[must_use]
    pub(super) fn from_outcome(outcome: JournaledHttpOutcome) -> Self {
        match outcome {
            JournaledHttpOutcome::Completed(response) => Self::from_upstream(response),
            JournaledHttpOutcome::Denied(denial) => Self::from_failure(denial.into()),
            JournaledHttpOutcome::ResponseRejected(rejection) => Self::from_failure(rejection.into()),
            JournaledHttpOutcome::Replay(_) => Self::from_failure(IngressFailure::RequestReplayed),
            JournaledHttpOutcome::NotSent(reason) => Self::from_failure(reason.into()),
            JournaledHttpOutcome::OutcomeUnknown(reason) => Self::from_failure(reason.into()),
        }
    }

    #[must_use]
    pub const fn status(&self) -> u16 {
        self.status
    }

    #[must_use]
    pub fn headers(&self) -> &[(String, Vec<u8>)] {
        &self.headers
    }

    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    #[must_use]
    pub fn into_parts(self) -> IngressResponseParts {
        (self.status, self.headers, self.body)
    }
}

pub type IngressResponseParts = (u16, Vec<(String, Vec<u8>)>, Vec<u8>);

fn proto_duration(duration: Duration) -> buffa_types::google::protobuf::Duration {
    buffa_types::google::protobuf::Duration {
        seconds: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        nanos: duration.subsec_nanos() as i32,
        ..Default::default()
    }
}

/// Configuration for one native ingress adapter.
#[derive(Clone, Debug)]
pub struct HttpIngressConfig {
    endpoint: TrustedHttpsEndpoint,
    budget: Arc<IngressBudget>,
    limits: IngressLimits,
}

impl HttpIngressConfig {
    pub fn new(
        endpoint: TrustedHttpsEndpoint,
        budget: Arc<IngressBudget>,
        limits: IngressLimits,
    ) -> Result<Self, IngressSetupError> {
        Ok(Self {
            endpoint,
            budget,
            limits,
        })
    }

    #[must_use]
    pub const fn endpoint(&self) -> &TrustedHttpsEndpoint {
        &self.endpoint
    }

    #[must_use]
    pub fn budget(&self) -> &Arc<IngressBudget> {
        &self.budget
    }

    #[must_use]
    pub const fn limits(&self) -> &IngressLimits {
        &self.limits
    }
}

/// The native ingress composition. Each request resolves its own grant.
pub struct HttpIngress<J, P, A, E, Q, R> {
    admission: HttpAdmission<J, R>,
    executor: JournaledHttpExecutor<J, P, A, E>,
    authority: Q,
    endpoint: TrustedHttpsEndpoint,
    budget: Arc<IngressBudget>,
    limits: IngressLimits,
    tenant: String,
}

impl<J, P, A, E, Q, R> HttpIngress<J, P, A, E, Q, R>
where
    J: RelayJournal,
    P: super::AcquisitionPort,
    A: super::HttpInvocationRevalidator,
    Q: IngressAdmissionPort,
    R: super::http_admission::HttpGrantResolver,
{
    pub fn new(
        admission: HttpAdmission<J, R>,
        executor: JournaledHttpExecutor<J, P, A, E>,
        authority: Q,
        config: HttpIngressConfig,
    ) -> Result<Self, IngressSetupError> {
        if admission.tenant().is_empty() {
            return Err(IngressSetupError::MissingTenant);
        }
        Ok(Self {
            tenant: admission.tenant().to_owned(),
            admission,
            executor,
            authority,
            endpoint: config.endpoint,
            budget: config.budget,
            limits: config.limits,
        })
    }

    #[must_use]
    pub const fn admission(&self) -> &HttpAdmission<J, R> {
        &self.admission
    }

    #[must_use]
    pub const fn executor(&self) -> &JournaledHttpExecutor<J, P, A, E> {
        &self.executor
    }

    #[must_use]
    pub const fn authority(&self) -> &Q {
        &self.authority
    }

    #[must_use]
    pub const fn endpoint(&self) -> &TrustedHttpsEndpoint {
        &self.endpoint
    }

    #[must_use]
    pub fn budget(&self) -> &Arc<IngressBudget> {
        &self.budget
    }

    #[must_use]
    pub const fn limits(&self) -> &IngressLimits {
        &self.limits
    }

    #[must_use]
    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// Acquires the process/grant budget and starts the shared deadline.
    pub fn begin(&self) -> Result<IngressAdmission, IngressFailure> {
        let permit = self.budget.try_acquire_process().map_err(IngressFailure::from)?;
        let start = Instant::now();
        Ok(IngressAdmission {
            _process: permit,
            _grant: None,
            deadline: IngressDeadline::at(start + self.limits.total_deadline()),
            stream_deadline: IngressDeadline::at(start + self.limits.transport().stream_deadline()),
        })
    }

    /// Runs one parsed request through admission, durable acceptance and
    /// journaled execution.
    pub async fn handle(
        &self,
        mut admission: IngressAdmission,
        request: ParsedIngressRequest,
        owner_fence: u64,
    ) -> IngressResponse
    where
        E: for<'request> super::journaled_http::HttpEffectPort<HttpAdmissionRequest<'request>>,
    {
        match self.run(&mut admission, request, owner_fence).await {
            Ok(response) => response,
            Err(failure) => IngressResponse::from_failure(failure),
        }
    }

    async fn run(
        &self,
        admission: &mut IngressAdmission,
        request: ParsedIngressRequest,
        owner_fence: u64,
    ) -> Result<IngressResponse, IngressFailure>
    where
        E: for<'request> super::journaled_http::HttpEffectPort<HttpAdmissionRequest<'request>>,
    {
        let admission_request = request.as_admission_request();
        let claimed = match admission
            .deadline
            .run(
                self.admission.admit(&admission_request, owner_fence),
                IngressFailure::AuditUnavailable { retry_after: None },
            )
            .await?
        {
            Ok(claimed) => claimed,
            Err(error) => return Err(map_admission_failure(error)),
        };

        admission
            .admit_grant(
                &self.budget,
                claimed.binding().grant_id(),
                self.limits.max_in_flight_per_grant(),
            )
            .map_err(IngressFailure::from)?;
        // Only a verified model binding can use the stream budget. Both
        // deadlines include the time already spent reading and admitting the request.
        if admission_request.stream_sender().is_some()
            && claimed.binding().binding().transport_profile == HttpTransportProfile::ModelSseHttpsV1
        {
            admission.deadline = admission.stream_deadline;
        }
        if let Some(expiry) = claimed.binding().grant_expires_at().and_then(unix_to_instant) {
            admission.deadline.narrow_to(expiry);
        }

        if let Some(expiry) = signature_expires_at(request.headers())
            && let Some(expiry) = unix_to_instant(expiry)
        {
            admission.deadline.narrow_to(expiry);
        }

        let context = IngressAdmissionContext {
            tenant: &self.tenant,
            binding: claimed.binding(),
            invocation_id: claimed.invocation_id(),
            binding_ref: claimed.binding_ref(),
            owner_fence: claimed.owner_fence(),
            request_bytes: u64::try_from(request.body().len()).unwrap_or(u64::MAX),
            method: request.method(),
            target_uri: request.target_uri(),
            file_import_id: claimed.file_import_id(),
            provider_account: claimed.provider_account(),
        };
        let authoritative = match admission
            .deadline
            .run(
                self.authority.admit(context),
                IngressFailure::AuditUnavailable { retry_after: None },
            )
            .await?
        {
            Ok(authoritative) => authoritative,
            Err(error) => return Err(error.into()),
        };
        authoritative.validate(&context)?;
        let acceptance = match admission
            .deadline
            .run(
                self.authority.record_acceptance(context, &authoritative),
                IngressFailure::AuditUnavailable { retry_after: None },
            )
            .await?
        {
            Ok(acceptance) => acceptance,
            Err(error) => return Err(error.into()),
        };
        let invocation = claimed
            .admit_invocation(
                authoritative.authorized_use().clone(),
                authoritative.credential_use().clone(),
                authoritative.correlation_id().clone(),
                authoritative.purpose().clone(),
                acceptance,
            )
            .map_err(IngressFailure::from)?;
        let outcome = match admission
            .deadline
            .run(
                self.executor.execute_claimed(claimed, &invocation),
                IngressFailure::ProviderOutcomeUnknown,
            )
            .await?
        {
            Ok(outcome) => outcome,
            Err(error) => return Err(map_journaled_error(error)),
        };
        Ok(IngressResponse::from_outcome(outcome))
    }
}

fn map_admission_failure<E>(error: HttpAdmissionFailure<E>) -> IngressFailure
where
    E: std::error::Error + 'static,
{
    match error {
        HttpAdmissionFailure::Proof(error) => map_proof_failure(error),
        HttpAdmissionFailure::InvalidOwnerFence => IngressFailure::InternalConnectionFailure,
        HttpAdmissionFailure::InvalidInvocation => IngressFailure::GrantMismatch,
        HttpAdmissionFailure::Replay(_) => IngressFailure::RequestReplayed,
        HttpAdmissionFailure::Journal(_) => IngressFailure::AuditUnavailable { retry_after: None },
    }
}

fn map_proof_failure(error: HttpProofError) -> IngressFailure {
    match error {
        HttpProofError::Grant(super::http_admission::HttpGrantError::UnknownGrant)
        | HttpProofError::Grant(super::http_admission::HttpGrantError::UnsupportedHolder)
        | HttpProofError::Grant(super::http_admission::HttpGrantError::BindingMismatch) => {
            IngressFailure::GrantMismatch
        }
        HttpProofError::Grant(super::http_admission::HttpGrantError::GrantUnavailable) => {
            IngressFailure::ConnectionUnavailable
        }
        HttpProofError::Grant(super::http_admission::HttpGrantError::PurposeMismatch)
        | HttpProofError::Grant(super::http_admission::HttpGrantError::ProviderAccountMismatch) => {
            IngressFailure::NotPermitted
        }
        HttpProofError::Grant(
            super::http_admission::HttpGrantError::ConfirmationKeyUnavailable
            | super::http_admission::HttpGrantError::WorkloadKeyAuthorityUnavailable
            | super::http_admission::HttpGrantError::LookupFailed,
        ) => IngressFailure::InternalConnectionFailure,
        HttpProofError::HeaderFormat
        | HttpProofError::DuplicateHeader(_)
        | HttpProofError::TransportProfileRejected
        | HttpProofError::UnsupportedMethod
        | HttpProofError::InvalidTargetUri => IngressFailure::InputRejected,
        _ => IngressFailure::GrantMismatch,
    }
}

fn map_journaled_error(error: JournaledHttpError) -> IngressFailure {
    match error {
        JournaledHttpError::Journal(_) => IngressFailure::AuditUnavailable { retry_after: None },
        JournaledHttpError::Key(_) | JournaledHttpError::Command(_) => IngressFailure::InternalConnectionFailure,
    }
}

fn unix_to_instant(seconds: i64) -> Option<Instant> {
    let seconds = u64::try_from(seconds).ok()?;
    let expiry = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))?;
    let remaining = expiry.duration_since(SystemTime::now()).ok()?;
    Instant::now().checked_add(remaining)
}

fn signature_expires_at(headers: &[(String, String)]) -> Option<i64> {
    let raw = headers
        .iter()
        .find(|(name, _)| name == "signature-input")?
        .1
        .as_str()
        .trim_matches([' ', '\t']);
    let rest = raw.strip_prefix("connection=")?;
    let close = rest.find(')')?;
    let mut parameters = &rest[close + 1..];
    while !parameters.is_empty() {
        let after_semicolon = parameters.strip_prefix(';')?;
        let equals = after_semicolon.find('=')?;
        let key = &after_semicolon[..equals];
        let value = &after_semicolon[equals + 1..];
        let (parsed, consumed) = if let Some(quoted) = value.strip_prefix('"') {
            let end = quoted.find('"')?;
            (&quoted[..end], end + 2)
        } else {
            let end = value.find(';').unwrap_or(value.len());
            (&value[..end], end)
        };
        if key == "expires" {
            return parsed.parse::<i64>().ok();
        }
        parameters = &value[consumed..];
    }
    None
}

#[cfg(test)]
mod tests;

mod constants;
pub use constants::DEFAULT_INGRESS_PROCESS_CONCURRENCY;
