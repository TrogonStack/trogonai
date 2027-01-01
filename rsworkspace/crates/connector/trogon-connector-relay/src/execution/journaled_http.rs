//! Journal-protected, transport-neutral composition for admitted Connector
//! HTTP invocations.
//!
//! The executor is the only path from an admitted invocation to a provider
//! effect. It claims the invocation in the relay journal, records the durable
//! acceptance, acquires any required credential through the broker, revalidates
//! live authority, appends the send intent, and only then invokes the typed
//! single-effect port. A lost send-intent acknowledgement never authorizes a
//! send, and a replay returns safe status without a provider response body.

use std::future::Future;

use trogon_decider_runtime::StreamPosition;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantRef, HttpRequestRestrictions, HttpTransportProfile, InvocationId, ProxyBinding, ProxyBindingId,
};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

use super::{AcquisitionPort, AdmissionError, AdmittedInvocation, BrokerOnlyAcquisition, WorkloadUse};
use crate::acquisition::VerifiedCredential;
use crate::journal::{
    ClaimInvocation, RecordAcceptance, RecordSendIntent, RecordTerminal, RelayCompletionDetails, RelayInvocationKey,
    RelayInvocationKeyError, RelayInvocationState, RelayJournal, RelayPhase,
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum HttpHolder {
    Session,
    Files,
    LlmGateway { grant_revision: u64 },
}

/// The immutable HTTP binding selected by grant admission.
///
/// A request cannot replace its destination, credential role, grant, or
/// authorization generation. The value must come from the admission result,
/// never from request input.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedHttpBinding {
    binding: ProxyBinding,
    grant: ConnectionGrantRef,
    binding_id: ProxyBindingId,
    grant_id: String,
    grant_project: String,
    authorization_generation: u64,
    grant_expires_at: Option<i64>,
    restrictions: Vec<HttpRequestRestrictions>,
    holder: HttpHolder,
}

impl AdmittedHttpBinding {
    pub fn new(
        binding: ProxyBinding,
        grant: ConnectionGrantRef,
        authorization_generation: u64,
    ) -> Result<Self, HttpAdmissionError> {
        Self::from_grant(binding, grant, authorization_generation, HttpHolder::Session)
    }

    pub(super) fn new_file_import(
        binding: ProxyBinding,
        grant: ConnectionGrantRef,
        authorization_generation: u64,
    ) -> Result<Self, HttpAdmissionError> {
        if binding.transport_profile != HttpTransportProfile::FiniteBufferedHttpsV1 {
            return Err(HttpAdmissionError::UnsupportedTransport);
        }
        Self::from_grant(binding, grant, authorization_generation, HttpHolder::Files)
    }

    fn from_grant(
        binding: ProxyBinding,
        grant: ConnectionGrantRef,
        authorization_generation: u64,
        holder: HttpHolder,
    ) -> Result<Self, HttpAdmissionError> {
        let binding_id = binding
            .binding_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .cloned()
            .ok_or(AdmissionError::MissingBinding)?;
        if binding
            .credential_role
            .as_option()
            .map_or(holder != HttpHolder::Files, |role| role.value.is_empty())
        {
            return Err(AdmissionError::MissingCredentialRole.into());
        }
        if binding.relay_origin.is_empty() {
            return Err(HttpAdmissionError::MissingRelayOrigin);
        }
        if binding
            .upstream
            .as_option()
            .is_none_or(|upstream| upstream.host.is_empty() || upstream.port == 0)
        {
            return Err(HttpAdmissionError::MissingDestination);
        }
        if !matches!(
            binding.transport_profile.as_known(),
            Some(HttpTransportProfile::FiniteBufferedHttpsV1 | HttpTransportProfile::ModelSseHttpsV1)
        ) {
            return Err(HttpAdmissionError::UnsupportedTransport);
        }
        let grant_id = grant
            .grant_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .map(|id| id.value.clone())
            .ok_or(AdmissionError::MissingGrant)?;
        let grant_project = grant
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .filter(|project| !project.value.is_empty())
            .map(|project| project.value.clone())
            .ok_or(AdmissionError::MissingGrant)?;
        if authorization_generation == 0 {
            return Err(HttpAdmissionError::MissingGeneration);
        }
        Ok(Self {
            binding,
            grant,
            binding_id,
            grant_id,
            grant_project,
            authorization_generation,
            grant_expires_at: None,
            restrictions: Vec::new(),
            holder,
        })
    }

    /// Records the grant's maximum acknowledged expiry for nonce retention.
    #[must_use]
    pub const fn with_grant_expiry(mut self, grant_expires_at: i64) -> Self {
        self.grant_expires_at = Some(grant_expires_at);
        self
    }

    /// Adds the grant's request ceiling. The transport enforces it beside the
    /// relay's configured restrictions.
    #[must_use]
    pub fn with_restrictions(mut self, restrictions: Vec<HttpRequestRestrictions>) -> Self {
        self.restrictions = restrictions;
        self
    }

    #[must_use]
    pub fn is_storage_redirect(&self) -> bool {
        self.holder == HttpHolder::Files && self.binding.credential_role.is_unset()
    }

    pub(super) const fn with_model_grant(mut self, grant_revision: u64) -> Self {
        self.holder = HttpHolder::LlmGateway { grant_revision };
        self
    }

    pub(super) const fn model_grant_revision(&self) -> Option<u64> {
        match self.holder {
            HttpHolder::LlmGateway { grant_revision } => Some(grant_revision),
            HttpHolder::Files | HttpHolder::Session => None,
        }
    }

    pub const fn binding(&self) -> &ProxyBinding {
        &self.binding
    }

    pub const fn grant(&self) -> &ConnectionGrantRef {
        &self.grant
    }

    pub const fn binding_id(&self) -> &ProxyBindingId {
        &self.binding_id
    }

    pub fn grant_id(&self) -> &str {
        &self.grant_id
    }

    pub const fn authorization_generation(&self) -> u64 {
        self.authorization_generation
    }

    pub const fn grant_expires_at(&self) -> Option<i64> {
        self.grant_expires_at
    }

    pub fn restrictions(&self) -> &[HttpRequestRestrictions] {
        &self.restrictions
    }

    #[must_use]
    pub const fn is_workload(&self) -> bool {
        self.workload_purpose().is_some()
    }

    pub const fn workload_purpose(&self) -> Option<WorkloadPurpose> {
        match self.holder {
            HttpHolder::Session => None,
            HttpHolder::Files => Some(WorkloadPurpose::FileImport),
            HttpHolder::LlmGateway { .. } => Some(WorkloadPurpose::ModelInference),
        }
    }

    pub fn authorize(&self, invocation: &AdmittedInvocation) -> Result<(), AdmissionError> {
        if self.workload_purpose() != invocation.workload_use().map(|usage| usage.purpose) {
            return Err(AdmissionError::GrantMismatch);
        }
        if let Some(workload) = invocation.workload_use()
            && workload.purpose == WorkloadPurpose::FileImport
            && self.is_storage_redirect() != workload.provider_account.is_none()
        {
            return Err(AdmissionError::BindingMismatch);
        }
        invocation.require_http_binding(&self.binding, &self.grant)
    }

    pub(crate) fn journal_key(
        &self,
        tenant: &str,
        invocation: &InvocationId,
    ) -> Result<RelayInvocationKey, RelayInvocationKeyError> {
        RelayInvocationKey::new(tenant, &self.grant_project, &self.grant_id, invocation.value.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum HttpAdmissionError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("admitted binding has no relay origin")]
    MissingRelayOrigin,
    #[error("admitted binding has no provider destination")]
    MissingDestination,
    #[error("admitted binding does not use the finite buffered HTTPS profile")]
    UnsupportedTransport,
    #[error("admitted authorization generation is missing")]
    MissingGeneration,
    #[error("tenant is required")]
    MissingTenant,
}

/// A request pinned to the admitted binding, invocation, generation, and
/// owner fence. The credential is attached only after broker acquisition.
pub struct PinnedHttpRequest<R> {
    binding: AdmittedHttpBinding,
    invocation_id: InvocationId,
    binding_id: ProxyBindingId,
    grant: ConnectionGrantRef,
    authorization_generation: u64,
    owner_fence: u64,
    request: R,
    credential: Option<VerifiedCredential>,
}

impl<R> PinnedHttpRequest<R> {
    pub const fn binding(&self) -> &AdmittedHttpBinding {
        &self.binding
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn binding_id(&self) -> &ProxyBindingId {
        &self.binding_id
    }

    pub const fn grant(&self) -> &ConnectionGrantRef {
        &self.grant
    }

    pub const fn authorization_generation(&self) -> u64 {
        self.authorization_generation
    }

    pub const fn owner_fence(&self) -> u64 {
        self.owner_fence
    }

    pub const fn request(&self) -> &R {
        &self.request
    }

    pub const fn credential(&self) -> Option<&VerifiedCredential> {
        self.credential.as_ref()
    }

    pub fn into_parts(self) -> (R, Option<VerifiedCredential>) {
        (self.request, self.credential)
    }
}

impl<R: std::fmt::Debug> std::fmt::Debug for PinnedHttpRequest<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedHttpRequest")
            .field("invocation_id", &self.invocation_id)
            .field("binding_id", &self.binding_id)
            .field("authorization_generation", &self.authorization_generation)
            .field("owner_fence", &self.owner_fence)
            .finish_non_exhaustive()
    }
}

struct RequestPin<R> {
    binding: AdmittedHttpBinding,
    invocation_id: InvocationId,
    binding_id: ProxyBindingId,
    grant: ConnectionGrantRef,
    authorization_generation: u64,
    owner_fence: u64,
    request: R,
}

impl<R> RequestPin<R> {
    fn new(invocation: &AdmittedInvocation, binding: &AdmittedHttpBinding, owner_fence: u64, request: R) -> Self {
        Self {
            binding: binding.clone(),
            invocation_id: invocation.invocation_id().clone(),
            binding_id: binding.binding_id.clone(),
            grant: binding.grant.clone(),
            authorization_generation: binding.authorization_generation,
            owner_fence,
            request,
        }
    }

    fn with_credential(self, credential: Option<VerifiedCredential>) -> PinnedHttpRequest<R> {
        PinnedHttpRequest {
            binding: self.binding,
            invocation_id: self.invocation_id,
            binding_id: self.binding_id,
            grant: self.grant,
            authorization_generation: self.authorization_generation,
            owner_fence: self.owner_fence,
            request: self.request,
            credential,
        }
    }
}

/// Proof that this caller's send-intent append was acknowledged.
///
/// The constructor is private to this module. A recovery worker that only
/// observes `SEND_INTENT` cannot obtain one, so it cannot send.
#[derive(Debug)]
pub struct SendAuthorization {
    invocation_id: InvocationId,
    owner_fence: u64,
    stream_position: StreamPosition,
    restore_epoch: u64,
}

impl SendAuthorization {
    const fn new(
        invocation_id: InvocationId,
        owner_fence: u64,
        stream_position: StreamPosition,
        restore_epoch: u64,
    ) -> Self {
        Self {
            invocation_id,
            owner_fence,
            stream_position,
            restore_epoch,
        }
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn owner_fence(&self) -> u64 {
        self.owner_fence
    }

    /// The acknowledged journal position of the send-intent append.
    pub const fn stream_position(&self) -> StreamPosition {
        self.stream_position
    }

    pub const fn restore_epoch(&self) -> u64 {
        self.restore_epoch
    }
}

/// A finite response or the byte count of a provisional SSE stream.
/// The listener only finishes the HTTP response after the durable receipt.
#[derive(Clone, Eq, PartialEq)]
pub struct HttpEffectResponse {
    pub(super) streamed_bytes: Option<u64>,
    pub(super) provider_bytes_read: Option<u64>,
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
}

impl HttpEffectResponse {
    pub const fn new(status: u16, body: Vec<u8>) -> Self {
        Self::from_provider(status, Vec::new(), body)
    }

    pub(super) const fn from_provider(status: u16, headers: Vec<(String, Vec<u8>)>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            body,
            streamed_bytes: None,
            provider_bytes_read: None,
        }
    }

    pub(super) const fn from_stream(total_bytes: u64) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: Vec::new(),
            streamed_bytes: Some(total_bytes),
            provider_bytes_read: None,
        }
    }

    pub const fn status(&self) -> u16 {
        self.status
    }

    pub fn headers(&self) -> &[(String, Vec<u8>)] {
        &self.headers
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn into_body(self) -> Vec<u8> {
        self.body
    }
}

impl std::fmt::Debug for HttpEffectResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpEffectResponse")
            .field("status", &self.status)
            .field("header_count", &self.headers.len())
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProviderResponseObservation {
    pub status: u16,
    pub response_bytes: u64,
}

/// The single provider effect available to this composition.
///
/// Implementations must not retry, follow redirects, or otherwise repeat the
/// effect. The `SendAuthorization` is consumed so only the caller whose
/// send-intent append was acknowledged can invoke it.
pub trait HttpEffectPort<R>: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    /// Validates the pinned request without accessing custody or the provider.
    fn validate_request(&self, _binding: &AdmittedHttpBinding, _request: &R) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Returns the signed request facts used for live restriction
    /// revalidation. Transport implementations that cannot expose them return
    /// `None`; revalidation then keeps the admission-time restrictions.
    fn request_facts(&self, _request: &R) -> Option<HttpRequestFacts> {
        None
    }

    fn response_rejection(&self, _error: &Self::Error) -> Option<HttpResponseRejection> {
        None
    }

    fn response_observation(&self, _error: &Self::Error) -> Option<ProviderResponseObservation> {
        None
    }

    fn send(
        &self,
        request: PinnedHttpRequest<R>,
        authorization: SendAuthorization,
    ) -> impl Future<Output = Result<HttpEffectResponse, Self::Error>> + Send;
}

/// Method and target URI of the signed HTTP request being revalidated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpRequestFacts {
    method: String,
    target_uri: String,
}

impl HttpRequestFacts {
    #[must_use]
    pub fn new(method: impl Into<String>, target_uri: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            target_uri: target_uri.into(),
        }
    }

    #[must_use]
    pub fn method(&self) -> &str {
        &self.method
    }

    #[must_use]
    pub fn target_uri(&self) -> &str {
        &self.target_uri
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RevalidationRequest {
    tenant: String,
    invocation_id: InvocationId,
    binding: AdmittedHttpBinding,
    request_facts: Option<HttpRequestFacts>,
    pub(super) workload_use: Option<WorkloadUse>,
    pub(super) model_grant_revision: Option<u64>,
}

impl RevalidationRequest {
    pub(super) fn new(tenant: String, invocation_id: InvocationId, binding: &AdmittedHttpBinding) -> Self {
        Self {
            tenant,
            invocation_id,
            binding: binding.clone(),
            request_facts: None,
            workload_use: None,
            model_grant_revision: binding.model_grant_revision(),
        }
    }

    pub(super) const fn pinned_binding(&self) -> &ProxyBinding {
        self.binding.binding()
    }

    pub(super) fn with_workload_use(mut self, workload_use: Option<&WorkloadUse>) -> Self {
        self.workload_use = workload_use.cloned();
        self
    }

    #[must_use]
    pub fn with_request_facts(mut self, request_facts: Option<HttpRequestFacts>) -> Self {
        self.request_facts = request_facts;
        self
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub const fn grant(&self) -> &ConnectionGrantRef {
        self.binding.grant()
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn binding_id(&self) -> &ProxyBindingId {
        self.binding.binding_id()
    }

    pub const fn authorization_generation(&self) -> u64 {
        self.binding.authorization_generation()
    }

    #[must_use]
    pub const fn request_facts(&self) -> Option<&HttpRequestFacts> {
        self.request_facts.as_ref()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevalidatedAuthority {
    authorization_generation: u64,
}

impl RevalidatedAuthority {
    pub const fn new(authorization_generation: u64) -> Self {
        Self {
            authorization_generation,
        }
    }

    pub const fn authorization_generation(&self) -> u64 {
        self.authorization_generation
    }
}

/// Live authority check performed immediately before the send intent.
pub trait HttpInvocationRevalidator: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn revalidate(
        &self,
        request: RevalidationRequest,
    ) -> impl Future<Output = Result<RevalidatedAuthority, Self::Error>> + Send;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayStatus {
    Claimed,
    Audited,
    SendIntent,
    Completed,
    NotSent,
    OutcomeUnknown,
}

impl ReplayStatus {
    pub(crate) const fn from_phase(phase: RelayPhase) -> Option<Self> {
        match phase {
            RelayPhase::Missing => None,
            RelayPhase::Claimed => Some(Self::Claimed),
            RelayPhase::Audited => Some(Self::Audited),
            RelayPhase::SendIntent => Some(Self::SendIntent),
            RelayPhase::Completed => Some(Self::Completed),
            RelayPhase::NotSent => Some(Self::NotSent),
            RelayPhase::OutcomeUnknown => Some(Self::OutcomeUnknown),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HttpInvocationDenial {
    Admission(AdmissionError),
    InputRejected,
    ClaimMismatch,
    InvalidOwnerFence,
    GenerationSuperseded { admitted: u64, live: u64 },
    AuthorityUnavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotSentReason {
    AcceptanceNotAcknowledged,
    CredentialUnavailable,
    SendIntentNotAcknowledged,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnknownOutcomeReason {
    SendIntentAcknowledgementLost,
    ProviderEffectUncertain,
    TerminalNotAcknowledged,
    OwnerReplaced,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HttpResponseRejection {
    CredentialResponseRejected,
    ProviderResponseRejected,
    ResponseTooLarge,
}

impl HttpResponseRejection {
    pub const fn code(self) -> &'static str {
        match self {
            Self::CredentialResponseRejected => "CREDENTIAL_RESPONSE_REJECTED",
            Self::ProviderResponseRejected => "PROVIDER_RESPONSE_REJECTED",
            Self::ResponseTooLarge => "RESPONSE_TOO_LARGE",
        }
    }

    pub const fn status(self) -> u16 {
        502
    }
}

/// Safe result of one journaled invocation.
///
/// Only `Completed` carries provider content, and only after durable terminal
/// acceptance. Replay and lost-acknowledgement outcomes never carry a body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JournaledHttpOutcome {
    Completed(HttpEffectResponse),
    Denied(HttpInvocationDenial),
    ResponseRejected(HttpResponseRejection),
    Replay(ReplayStatus),
    NotSent(NotSentReason),
    OutcomeUnknown(UnknownOutcomeReason),
}

#[derive(Debug, thiserror::Error)]
pub enum JournaledHttpError {
    #[error("relay journal is unavailable")]
    Journal(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("relay invocation key is invalid")]
    Key(#[from] RelayInvocationKeyError),
    #[error("invalid relay journal command: {0}")]
    Command(#[from] crate::RelayCommandError),
}

/// Transport-neutral production composition for admitted HTTP invocations.
///
/// HTTP requests carry the grant-selected binding resolved from their signed
/// context. The optional configured binding is only for non-HTTP callers.
pub struct JournaledHttpExecutor<J, P, A, E> {
    journal: J,
    acquisition: BrokerOnlyAcquisition<P>,
    revalidator: A,
    effect: E,
    binding: Option<AdmittedHttpBinding>,
    tenant: String,
}

impl<J, P, A, E> JournaledHttpExecutor<J, P, A, E> {
    pub fn new(
        journal: J,
        acquisition: BrokerOnlyAcquisition<P>,
        revalidator: A,
        effect: E,
        binding: impl Into<Option<AdmittedHttpBinding>>,
        tenant: impl Into<String>,
    ) -> Result<Self, HttpAdmissionError> {
        let tenant = tenant.into();
        if tenant.is_empty() {
            return Err(HttpAdmissionError::MissingTenant);
        }
        Ok(Self {
            journal,
            acquisition,
            revalidator,
            effect,
            binding: binding.into(),
            tenant,
        })
    }

    pub const fn journal(&self) -> &J {
        &self.journal
    }

    pub const fn acquisition(&self) -> &BrokerOnlyAcquisition<P> {
        &self.acquisition
    }

    pub const fn revalidator(&self) -> &A {
        &self.revalidator
    }

    pub const fn effect(&self) -> &E {
        &self.effect
    }

    pub const fn binding(&self) -> Option<&AdmittedHttpBinding> {
        self.binding.as_ref()
    }

    fn claim_command(
        binding: &AdmittedHttpBinding,
        key: RelayInvocationKey,
        owner_fence: u64,
    ) -> Result<ClaimInvocation, JournaledHttpError> {
        let command = ClaimInvocation::new(key, binding.binding_id.value.as_str(), owner_fence)?;
        Ok(match binding.grant_expires_at {
            Some(expiry) => command.with_max_acknowledged_expiry(expiry),
            None => command,
        }
        .with_workload(binding.is_workload()))
    }
}

impl<J, P, A, E> JournaledHttpExecutor<J, P, A, E>
where
    J: RelayJournal,
    P: AcquisitionPort,
    A: HttpInvocationRevalidator,
{
    /// Runs one admitted invocation. A second call with the same invocation
    /// identity is a replay and never reaches acquisition or the effect.
    pub async fn execute<R>(
        &self,
        invocation: &AdmittedInvocation,
        request: R,
        owner_fence: u64,
    ) -> Result<JournaledHttpOutcome, JournaledHttpError>
    where
        R: Send + 'static,
        E: HttpEffectPort<R>,
    {
        let Some(binding) = self.binding.as_ref() else {
            return Ok(JournaledHttpOutcome::Denied(HttpInvocationDenial::Admission(
                AdmissionError::MissingBinding,
            )));
        };
        if let Err(error) = binding.authorize(invocation) {
            return Ok(JournaledHttpOutcome::Denied(HttpInvocationDenial::Admission(error)));
        }
        if owner_fence == 0 {
            return Ok(JournaledHttpOutcome::Denied(HttpInvocationDenial::InvalidOwnerFence));
        }
        let key = binding.journal_key(&self.tenant, invocation.invocation_id())?;
        if let Err(error) = self
            .journal
            .claim(Self::claim_command(binding, key.clone(), owner_fence)?)
            .await
        {
            return self.claim_failed(&key, error).await;
        }
        self.execute_claimed_inner(invocation, request, owner_fence, binding)
            .await
    }

    /// Runs an invocation whose nonce was consumed by the trusted HTTP
    /// admission boundary. The claim carries the verified request and must
    /// belong to this executor's tenant, grant, binding, and invocation.
    pub async fn execute_claimed<'request>(
        &self,
        claimed: super::http_admission::AdmittedHttpRequest<'request>,
        invocation: &AdmittedInvocation,
    ) -> Result<JournaledHttpOutcome, JournaledHttpError>
    where
        E: HttpEffectPort<super::http_admission::HttpAdmissionRequest<'request>>,
    {
        let binding = claimed.binding().clone();
        if let Err(error) = binding.authorize(invocation) {
            return Ok(JournaledHttpOutcome::Denied(HttpInvocationDenial::Admission(error)));
        }
        if claimed.owner_fence() == 0 {
            return Ok(JournaledHttpOutcome::Denied(HttpInvocationDenial::InvalidOwnerFence));
        }
        let key = binding.journal_key(&self.tenant, invocation.invocation_id())?;
        if claimed.key() != &key || claimed.invocation_id() != invocation.invocation_id() {
            return Ok(JournaledHttpOutcome::Denied(HttpInvocationDenial::ClaimMismatch));
        }
        let owner_fence = claimed.owner_fence();
        self.execute_claimed_inner(invocation, claimed.into_request(), owner_fence, &binding)
            .await
    }

    async fn execute_claimed_inner<R>(
        &self,
        invocation: &AdmittedInvocation,
        request: R,
        owner_fence: u64,
        binding: &AdmittedHttpBinding,
    ) -> Result<JournaledHttpOutcome, JournaledHttpError>
    where
        R: Send,
        E: HttpEffectPort<R>,
    {
        let key = binding.journal_key(&self.tenant, invocation.invocation_id())?;
        let input_rejected = self.effect.validate_request(binding, &request).is_err();
        let acceptance = RecordAcceptance::new(key.clone(), owner_fence, invocation.acceptance().clone())?;
        let acceptance = match invocation.workload_use() {
            Some(workload) if workload.purpose == WorkloadPurpose::ModelInference => {
                let Some(model) = workload.model_audit() else {
                    return Ok(JournaledHttpOutcome::Denied(HttpInvocationDenial::Admission(
                        AdmissionError::WrongUseMode,
                    )));
                };
                acceptance.with_model_use(model)?
            }
            Some(workload) => acceptance.with_workload_use(workload.files_audit())?,
            None => acceptance,
        };
        let acceptance = if input_rejected {
            acceptance.with_input_rejection()
        } else {
            acceptance
        };
        if let Err(error) = self.journal.record_acceptance(acceptance).await {
            return self.acceptance_not_acknowledged(&key, owner_fence, error).await;
        }

        if input_rejected {
            return Ok(JournaledHttpOutcome::Denied(HttpInvocationDenial::InputRejected));
        }
        let request_facts = self.effect.request_facts(&request);
        let pin = RequestPin::new(invocation, binding, owner_fence, request);

        let credential = match self.acquisition.for_http_binding(binding, invocation).await {
            Ok(credential) => credential,
            Err(_) => {
                self.record_not_sent(&key, owner_fence, "credential acquisition did not complete")
                    .await?;
                return Ok(JournaledHttpOutcome::NotSent(NotSentReason::CredentialUnavailable));
            }
        };

        let revalidation = RevalidationRequest::new(self.tenant.clone(), invocation.invocation_id().clone(), binding)
            .with_workload_use(invocation.workload_use())
            .with_request_facts(request_facts);
        let authority = match self.revalidator.revalidate(revalidation).await {
            Ok(authority) => authority,
            Err(_) => {
                self.record_not_sent(&key, owner_fence, "live authority revalidation failed")
                    .await?;
                return Ok(JournaledHttpOutcome::Denied(HttpInvocationDenial::AuthorityUnavailable));
            }
        };
        if authority.authorization_generation() != binding.authorization_generation {
            self.record_not_sent(&key, owner_fence, "authorization generation was superseded")
                .await?;
            return Ok(JournaledHttpOutcome::Denied(
                HttpInvocationDenial::GenerationSuperseded {
                    admitted: binding.authorization_generation,
                    live: authority.authorization_generation(),
                },
            ));
        }

        let pinned = pin.with_credential(credential);
        let send_intent_position = match self
            .journal
            .record_send_intent(RecordSendIntent::new(key.clone(), owner_fence)?)
            .await
        {
            Ok(position) => position,
            Err(error) => return self.send_intent_not_acknowledged(&key, owner_fence, error).await,
        };

        // The owner may have been replaced after the intent committed. Only
        // the current owner may turn that intent into a provider effect.
        let state = self.load(&key).await?;
        if state.phase() != RelayPhase::SendIntent || state.owner_fence() != owner_fence {
            return Ok(
                Self::replay_outcome(state.phase()).unwrap_or(JournaledHttpOutcome::OutcomeUnknown(
                    UnknownOutcomeReason::OwnerReplaced,
                )),
            );
        }

        let authorization = SendAuthorization::new(
            invocation.invocation_id().clone(),
            owner_fence,
            send_intent_position,
            state.restore_epoch(),
        );
        match self.effect.send(pinned, authorization).await {
            Ok(response) => Ok(self.finish_response(&key, owner_fence, Ok(response)).await),
            Err(error) => {
                if let Some(rejection) = self.effect.response_rejection(&error) {
                    let observation = self.effect.response_observation(&error);
                    return Ok(self
                        .finish_response(&key, owner_fence, Err((rejection, observation)))
                        .await);
                }
                let _ = self
                    .record_outcome_unknown(&key, owner_fence, "provider effect is uncertain")
                    .await;
                Ok(JournaledHttpOutcome::OutcomeUnknown(
                    UnknownOutcomeReason::ProviderEffectUncertain,
                ))
            }
        }
    }

    async fn claim_failed(
        &self,
        key: &RelayInvocationKey,
        error: J::Error,
    ) -> Result<JournaledHttpOutcome, JournaledHttpError> {
        let error = JournaledHttpError::Journal(Box::new(error));
        match self.load(key).await {
            Ok(state) => Self::replay_outcome(state.phase()).ok_or(error),
            Err(_) => Err(error),
        }
    }

    async fn acceptance_not_acknowledged(
        &self,
        key: &RelayInvocationKey,
        owner_fence: u64,
        error: J::Error,
    ) -> Result<JournaledHttpOutcome, JournaledHttpError> {
        let error = JournaledHttpError::Journal(Box::new(error));
        let state = match self.load(key).await {
            Ok(state) => state,
            Err(_) => return Err(error),
        };
        if state.owner_fence() != owner_fence {
            return Self::replay_outcome(state.phase()).ok_or(error);
        }
        match state.phase() {
            RelayPhase::Claimed | RelayPhase::Audited => {
                self.journal
                    .record_terminal(RecordTerminal::new(
                        key.clone(),
                        owner_fence,
                        RelayCompletionDetails::NotSent {
                            reason: "durable acceptance was not acknowledged".to_owned(),
                        },
                    )?)
                    .await
                    .map_err(|error| JournaledHttpError::Journal(Box::new(error)))?;
                Ok(JournaledHttpOutcome::NotSent(NotSentReason::AcceptanceNotAcknowledged))
            }
            phase => Self::replay_outcome(phase).ok_or(error),
        }
    }

    async fn send_intent_not_acknowledged(
        &self,
        key: &RelayInvocationKey,
        owner_fence: u64,
        error: J::Error,
    ) -> Result<JournaledHttpOutcome, JournaledHttpError> {
        let error = JournaledHttpError::Journal(Box::new(error));
        let state = match self.load(key).await {
            Ok(state) => state,
            Err(_) => return Err(error),
        };
        if state.owner_fence() != owner_fence {
            return Self::replay_outcome(state.phase()).ok_or(error);
        }
        match state.phase() {
            RelayPhase::Claimed | RelayPhase::Audited => {
                self.journal
                    .record_terminal(RecordTerminal::new(
                        key.clone(),
                        owner_fence,
                        RelayCompletionDetails::NotSent {
                            reason: "send intent was not acknowledged".to_owned(),
                        },
                    )?)
                    .await
                    .map_err(|error| JournaledHttpError::Journal(Box::new(error)))?;
                Ok(JournaledHttpOutcome::NotSent(NotSentReason::SendIntentNotAcknowledged))
            }
            RelayPhase::SendIntent => {
                self.journal
                    .record_terminal(RecordTerminal::new(
                        key.clone(),
                        owner_fence,
                        RelayCompletionDetails::OutcomeUnknown {
                            reason: "send intent acknowledgement was lost; no provider request was sent".to_owned(),
                        },
                    )?)
                    .await
                    .map_err(|error| JournaledHttpError::Journal(Box::new(error)))?;
                Ok(JournaledHttpOutcome::OutcomeUnknown(
                    UnknownOutcomeReason::SendIntentAcknowledgementLost,
                ))
            }
            phase => Self::replay_outcome(phase).ok_or(error),
        }
    }

    async fn record_not_sent(
        &self,
        key: &RelayInvocationKey,
        owner_fence: u64,
        reason: &str,
    ) -> Result<(), JournaledHttpError> {
        let state = self.load(key).await?;
        if state.owner_fence() != owner_fence {
            return Ok(());
        }
        if matches!(state.phase(), RelayPhase::Claimed | RelayPhase::Audited) {
            self.journal
                .record_terminal(RecordTerminal::new(
                    key.clone(),
                    owner_fence,
                    RelayCompletionDetails::NotSent {
                        reason: reason.to_owned(),
                    },
                )?)
                .await
                .map_err(|error| JournaledHttpError::Journal(Box::new(error)))?;
        }
        Ok(())
    }

    async fn record_outcome_unknown(
        &self,
        key: &RelayInvocationKey,
        owner_fence: u64,
        reason: &str,
    ) -> Result<(), JournaledHttpError> {
        let state = self.load(key).await?;
        if state.owner_fence() != owner_fence || state.phase() != RelayPhase::SendIntent {
            return Ok(());
        }
        self.journal
            .record_terminal(RecordTerminal::new(
                key.clone(),
                owner_fence,
                RelayCompletionDetails::OutcomeUnknown {
                    reason: reason.to_owned(),
                },
            )?)
            .await
            .map_err(|error| JournaledHttpError::Journal(Box::new(error)))
    }

    async fn finish_response(
        &self,
        key: &RelayInvocationKey,
        owner_fence: u64,
        response: Result<HttpEffectResponse, (HttpResponseRejection, Option<ProviderResponseObservation>)>,
    ) -> JournaledHttpOutcome {
        let (result, response_bytes, provider_status, provider_bytes_read, outcome) = match response {
            Ok(response) => (
                "upstream",
                response
                    .streamed_bytes
                    .unwrap_or_else(|| u64::try_from(response.body().len()).unwrap_or(u64::MAX)),
                Some(response.status()),
                response.provider_bytes_read,
                JournaledHttpOutcome::Completed(response),
            ),
            Err((rejection, observation)) => (
                rejection.code(),
                0,
                observation
                    .map(|observation| observation.status)
                    .filter(|status| (200..=599).contains(status)),
                observation.map(|observation| observation.response_bytes),
                JournaledHttpOutcome::ResponseRejected(rejection),
            ),
        };
        let terminal = RelayCompletionDetails::Completed {
            result: result.to_owned(),
            response_bytes,
        };
        let command = RecordTerminal::new(key.clone(), owner_fence, terminal)
            .and_then(|command| match provider_status {
                Some(status) => command.with_provider_status(status),
                None => Ok(command),
            })
            .and_then(|command| match provider_bytes_read {
                Some(bytes) => command.with_provider_bytes_read(bytes),
                None => Ok(command),
            });
        let Ok(command) = command else {
            return JournaledHttpOutcome::OutcomeUnknown(UnknownOutcomeReason::TerminalNotAcknowledged);
        };
        if self.journal.record_terminal(command).await.is_ok() {
            return outcome;
        }
        match self.load(key).await {
            Ok(state)
                if state.phase() == RelayPhase::Completed
                    && state.owner_fence() == owner_fence
                    && state.completion().is_some_and(|completion| {
                        completion.provider_status == provider_status
                            && completion.provider_bytes_read == provider_bytes_read
                            && matches!(&completion.details,
                                RelayCompletionDetails::Completed { result: recorded, response_bytes: bytes }
                                    if recorded == result && *bytes == response_bytes
                            )
                    }) =>
            {
                outcome
            }
            _ => JournaledHttpOutcome::OutcomeUnknown(UnknownOutcomeReason::TerminalNotAcknowledged),
        }
    }

    async fn load(&self, key: &RelayInvocationKey) -> Result<RelayInvocationState, JournaledHttpError> {
        self.journal
            .load(key)
            .await
            .map_err(|error| JournaledHttpError::Journal(Box::new(error)))
    }

    fn replay_outcome(phase: RelayPhase) -> Option<JournaledHttpOutcome> {
        ReplayStatus::from_phase(phase).map(JournaledHttpOutcome::Replay)
    }
}

#[cfg(test)]
mod tests;
