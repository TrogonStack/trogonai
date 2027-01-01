//! Provider effect for the Connector relay.
//!
//! The effect is the only implementation of [`HttpEffectPort`] that touches
//! the provider network. It binds one admitted binding, one reviewed
//! `ProxyProfile`, and one process-wide concurrency budget. Credential bytes
//! come exclusively from the `VerifiedCredential` released by the broker and
//! are injected only after the transport has validated the exact signed
//! request.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantRef, CredentialRoleName, HttpRequestRestrictions, HttpTransportProfile, InvocationId, ProxyBinding,
};
use trogonai_connections_proto::catalog::v1alpha1::{ProxyProfile, credential_injection::Placement};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;
use zeroize::Zeroizing;

use super::http_admission::HttpAdmissionRequest;
use super::http_transport::{
    self, EgressPolicy, HttpTransport, PreparedProviderRequest, ProviderReply, TransportError, TransportLimits,
    is_field_name, is_valid_field_value,
};
use super::journaled_http::{
    AdmittedHttpBinding, HttpEffectPort, HttpEffectResponse, HttpRequestFacts, HttpResponseRejection,
    PinnedHttpRequest, ProviderResponseObservation, SendAuthorization,
};
use super::linear_response_policy::{LinearResponsePolicy, LinearResponsePolicyError, requires_linear_policy};
use crate::acquisition::{CredentialMaterial, VerifiedCredential};

#[derive(Debug, thiserror::Error)]
pub enum HttpEffectError {
    #[error("the effect binding does not match the pinned request")]
    AuthorityMismatch,
    #[error("the send authorization does not match the pinned request")]
    AuthorizationMismatch,
    #[error("the relay concurrency budget is exhausted")]
    AtCapacity,
    #[error("the connector profile is invalid for this effect")]
    InvalidProfile,
    #[error("the connector profile requires an unsupported response policy")]
    UnsupportedResponsePolicy,
    #[error("the reviewed credential injection is not configured for the binding role")]
    InjectionNotConfigured,
    #[error("the released credential cannot use the reviewed injection placement")]
    CredentialPlacement,
    #[error("the released credential is not valid at dispatch")]
    CredentialExpired,
    #[error("the relay deadline elapsed before dispatch")]
    DeadlineExceeded,
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("{source}")]
    ProviderResponse {
        #[source]
        source: TransportError,
        observation: ProviderResponseObservation,
    },
}

impl HttpEffectError {
    /// Whether the failure happened before any provider bytes were sent.
    #[must_use]
    pub fn is_pre_dispatch(&self) -> bool {
        match self {
            Self::Transport(error) => error.is_pre_dispatch(),
            Self::ProviderResponse { .. } => false,
            _ => true,
        }
    }

    /// Whether the provider response was rejected by the selected profile.
    #[must_use]
    pub fn is_response_rejection(&self) -> bool {
        matches!(self, Self::Transport(error) | Self::ProviderResponse { source: error, .. }
            if error.is_response_rejection())
    }
}

#[derive(Clone, Debug)]
enum InjectionPlacement {
    Bearer,
    Basic,
    Header { name: String, prefix: String },
}

#[derive(Clone, Debug)]
struct ResolvedInjection {
    placement: InjectionPlacement,
}

/// Process-wide and per-grant concurrency budget.
///
/// Acquisition is non-blocking: a caller at capacity is refused rather than
/// placed on an unbounded wait queue.
#[derive(Debug)]
pub struct ConcurrencyBudget {
    process: Arc<Semaphore>,
    per_grant: Mutex<HashMap<String, (usize, Weak<Semaphore>)>>,
}

impl Default for ConcurrencyBudget {
    fn default() -> Self {
        Self {
            process: Arc::new(Semaphore::new(DEFAULT_PROCESS_CONCURRENCY)),
            per_grant: Mutex::new(HashMap::new()),
        }
    }
}

impl ConcurrencyBudget {
    pub fn new(process_limit: usize) -> Result<Self, HttpEffectError> {
        if process_limit == 0 {
            return Err(HttpEffectError::InvalidProfile);
        }
        Ok(Self {
            process: Arc::new(Semaphore::new(process_limit)),
            per_grant: Mutex::new(HashMap::new()),
        })
    }

    fn try_acquire(&self, grant_id: &str, per_grant_limit: usize) -> Result<ConcurrencyPermit, HttpEffectError> {
        if per_grant_limit == 0 {
            return Err(HttpEffectError::InvalidProfile);
        }
        let process = self
            .process
            .clone()
            .try_acquire_owned()
            .map_err(|_| HttpEffectError::AtCapacity)?;
        let semaphore = {
            let mut grants = self.per_grant.lock().map_err(|_| HttpEffectError::AtCapacity)?;
            grants.retain(|_, (_, weak)| weak.strong_count() > 0);
            let live_budget = grants
                .get(grant_id)
                .and_then(|(limit, weak)| weak.upgrade().map(|semaphore| (*limit, semaphore)));
            match live_budget {
                Some((limit, semaphore)) if limit == per_grant_limit => semaphore,
                // A replacement would admit requests outside the live semaphore's budget.
                Some(_) => return Err(HttpEffectError::AtCapacity),
                None => {
                    let semaphore = Arc::new(Semaphore::new(per_grant_limit));
                    grants.insert(grant_id.to_owned(), (per_grant_limit, Arc::downgrade(&semaphore)));
                    semaphore
                }
            }
        };
        let grant = semaphore.try_acquire_owned().map_err(|_| HttpEffectError::AtCapacity)?;
        Ok(ConcurrencyPermit {
            _process: process,
            _grant: grant,
        })
    }
}

#[derive(Debug)]
struct ConcurrencyPermit {
    _process: OwnedSemaphorePermit,
    _grant: OwnedSemaphorePermit,
}

/// The single provider effect for the relay's configured bindings.
///
/// The binding used for one invocation comes from the grant named by its
/// signed context, so one effect serves every grant the relay admits.
#[derive(Clone, Debug)]
pub struct HttpEffectBinding {
    binding: ProxyBinding,
    profile: ProxyProfile,
    response_policy: Option<LinearResponsePolicy>,
}

impl HttpEffectBinding {
    #[must_use]
    pub fn new(binding: ProxyBinding, profile: ProxyProfile) -> Self {
        Self {
            binding,
            profile,
            response_policy: None,
        }
    }

    #[must_use]
    pub fn with_response_policy(mut self, response_policy: LinearResponsePolicy) -> Self {
        self.response_policy = Some(response_policy);
        self
    }

    #[must_use]
    pub const fn response_policy(&self) -> Option<&LinearResponsePolicy> {
        self.response_policy.as_ref()
    }
}

#[derive(Clone, Debug)]
struct BindingProfile {
    binding: ProxyBinding,
    profile: ProxyProfile,
}

/// Observe only the admitted request identity and validated method. The
/// completion receives the upstream status even if response policy rejects
/// the reply, or None when no response headers arrived.
pub trait HttpSendObserver: Send + Sync {
    fn start(
        &self,
        grant: &ConnectionGrantRef,
        invocation: &InvocationId,
        method: &str,
    ) -> Option<Box<dyn FnOnce(Option<u16>) + Send>>;
}

impl std::fmt::Debug for dyn HttpSendObserver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("HttpSendObserver")
    }
}

#[derive(Clone, Debug)]
pub struct HttpEffect {
    transport: HttpTransport,
    profiles: HashMap<String, BindingProfile>,
    restrictions: Vec<HttpRequestRestrictions>,
    concurrency: Arc<ConcurrencyBudget>,
    observer: Option<Arc<dyn HttpSendObserver>>,
    #[cfg(test)]
    grant_expiry_override: Option<SystemTime>,
}

impl HttpEffect {
    pub fn new(
        binding: AdmittedHttpBinding,
        profile: ProxyProfile,
        restrictions: Vec<HttpRequestRestrictions>,
        policy: EgressPolicy,
        limits: TransportLimits,
        concurrency: Arc<ConcurrencyBudget>,
    ) -> Result<Self, HttpEffectError> {
        Self::for_bindings(
            std::slice::from_ref(binding.binding()),
            profile,
            restrictions,
            policy,
            limits,
            concurrency,
        )
    }

    pub fn for_bindings(
        bindings: &[ProxyBinding],
        profile: ProxyProfile,
        restrictions: Vec<HttpRequestRestrictions>,
        policy: EgressPolicy,
        limits: TransportLimits,
        concurrency: Arc<ConcurrencyBudget>,
    ) -> Result<Self, HttpEffectError> {
        let response_policy = match profile.response_policy.as_option() {
            Some(reference) => Some(
                LinearResponsePolicy::resolve(Some(reference))
                    .map_err(|_| HttpEffectError::UnsupportedResponsePolicy)?,
            ),
            None if bindings.iter().any(requires_linear_policy) => {
                return Err(HttpEffectError::UnsupportedResponsePolicy);
            }
            None => None,
        };
        let entries = bindings
            .iter()
            .cloned()
            .map(|binding| HttpEffectBinding {
                binding,
                profile: profile.clone(),
                response_policy,
            })
            .collect();
        Self::for_binding_profiles(entries, restrictions, policy, limits, concurrency)
    }

    /// Builds one effect whose response policy is owned by each binding's
    /// pinned profile, so a shared relay never applies one binding's policy
    /// to another.
    pub fn for_binding_profiles(
        bindings: Vec<HttpEffectBinding>,
        restrictions: Vec<HttpRequestRestrictions>,
        policy: EgressPolicy,
        limits: TransportLimits,
        concurrency: Arc<ConcurrencyBudget>,
    ) -> Result<Self, HttpEffectError> {
        if bindings.is_empty() {
            return Err(HttpEffectError::InvalidProfile);
        }
        http_transport::validate_restrictions(&restrictions)?;
        let mut limits = limits;
        let mut profiles = HashMap::with_capacity(bindings.len());
        let mut response_policies = HashMap::new();
        for entry in bindings {
            if entry.profile.transport_profile != entry.binding.transport_profile
                || !matches!(
                    entry.profile.transport_profile.as_known(),
                    Some(HttpTransportProfile::FiniteBufferedHttpsV1 | HttpTransportProfile::ModelSseHttpsV1)
                )
            {
                return Err(HttpEffectError::InvalidProfile);
            }
            let binding_id = entry
                .binding
                .binding_id
                .as_option()
                .filter(|binding_id| !binding_id.value.is_empty())
                .ok_or(HttpEffectError::InvalidProfile)?
                .value
                .clone();
            if profiles.contains_key(&binding_id) {
                return Err(HttpEffectError::InvalidProfile);
            }
            let destination = http_transport::validate_destination(&entry.profile, &entry.binding)?;
            let injection = entry
                .binding
                .credential_role
                .as_option()
                .map(|role| resolve_injection(&entry.profile, Some(role)))
                .transpose()?;
            if entry.profile.transport_profile == HttpTransportProfile::ModelSseHttpsV1
                && (requires_linear_policy(&entry.binding)
                    || entry.response_policy.is_some()
                    || entry.profile.response_policy.is_set()
                    || destination.file_import_rules.is_set()
                    || !matches!(injection.map(|value| value.placement), Some(InjectionPlacement::Bearer)))
            {
                return Err(HttpEffectError::InvalidProfile);
            }
            if let Some(profile_restrictions) = entry.profile.restrictions.as_option() {
                http_transport::validate_restrictions(std::slice::from_ref(profile_restrictions))?;
            }
            limits = limits.narrowed(entry.profile.limits.as_option())?;
            match (entry.profile.response_policy.as_option(), entry.response_policy) {
                (Some(reference), Some(policy)) => {
                    policy
                        .admit(reference)
                        .map_err(|_| HttpEffectError::UnsupportedResponsePolicy)?;
                    response_policies.insert(binding_id.clone(), policy);
                }
                (Some(_), None) | (None, Some(_)) => {
                    return Err(HttpEffectError::UnsupportedResponsePolicy);
                }
                (None, None) => {}
            }
            profiles.insert(
                binding_id,
                BindingProfile {
                    binding: entry.binding,
                    profile: entry.profile,
                },
            );
        }
        let transport = HttpTransport::new(policy, limits)?.with_response_policies(response_policies);
        Ok(Self {
            transport,
            profiles,
            restrictions,
            concurrency,
            observer: None,
            #[cfg(test)]
            grant_expiry_override: None,
        })
    }

    pub(super) const fn limits(&self) -> &TransportLimits {
        self.transport.limits()
    }

    /// Allow bounded native replies before a stream starts on the approved Responses route.
    pub fn enable_native_responses(&mut self) {
        self.transport.native_responses = true;
    }

    #[must_use]
    pub fn with_send_observer(mut self, observer: impl HttpSendObserver + 'static) -> Self {
        self.observer = Some(Arc::new(observer));
        self
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_grant_expiry(mut self, expires_at: SystemTime) -> Self {
        self.grant_expiry_override = Some(
            self.grant_expiry_override
                .map_or(expires_at, |current| current.min(expires_at)),
        );
        self
    }

    #[cfg(test)]
    #[must_use]
    const fn transport(&self) -> &HttpTransport {
        &self.transport
    }

    /// Validates the signed request and builds the provider request without
    /// performing any network or credential operation.
    fn prepare_request(
        &self,
        binding: &AdmittedHttpBinding,
        request: &HttpAdmissionRequest<'_>,
    ) -> Result<PreparedProviderRequest, HttpEffectError> {
        let profile = self
            .profiles
            .get(binding.binding_id().value.as_str())
            .ok_or(HttpEffectError::InvalidProfile)?;
        if &profile.binding != binding.binding() {
            return Err(HttpEffectError::AuthorityMismatch);
        }
        let mut restrictions = Vec::with_capacity(self.restrictions.len() + binding.restrictions().len());
        restrictions.extend(self.restrictions.iter().cloned());
        restrictions.extend(binding.restrictions().iter().cloned());
        self.transport
            .prepare(binding, &profile.profile, &restrictions, request)
            .map_err(HttpEffectError::from)
    }

    /// Injects the broker-released credential into a prepared request.
    fn inject_credential(
        &self,
        binding: &AdmittedHttpBinding,
        request: &PreparedProviderRequest,
        credential: &VerifiedCredential,
    ) -> Result<(PreparedProviderRequest, InjectedSecret), HttpEffectError> {
        if binding.workload_purpose() == Some(WorkloadPurpose::ModelInference)
            && !matches!(credential.material(), CredentialMaterial::AccessCredential(_))
        {
            return Err(HttpEffectError::CredentialPlacement);
        }
        if credential.valid_until() <= SystemTime::now() {
            return Err(HttpEffectError::CredentialExpired);
        }
        let profile = self
            .profiles
            .get(binding.binding_id().value.as_str())
            .ok_or(HttpEffectError::InvalidProfile)?;
        let injection = resolve_injection(&profile.profile, binding.binding().credential_role.as_option())?;
        let mut request = request.clone();
        let mut secrets: Vec<Zeroizing<Vec<u8>>> = Vec::new();
        match &injection.placement {
            InjectionPlacement::Bearer => {
                let token = credential
                    .material()
                    .as_bearer()
                    .ok_or(HttpEffectError::CredentialPlacement)?;
                let token_text = validate_bearer(token)?;
                let value = format!("Bearer {token_text}");
                request.push_header("authorization".to_owned(), value);
                secrets.push(Zeroizing::new(token.to_vec()));
            }
            InjectionPlacement::Basic => {
                let (username, password) = credential
                    .material()
                    .basic_parts()
                    .ok_or(HttpEffectError::CredentialPlacement)?;
                let username = validate_basic_part(username, true)?;
                let password = validate_basic_part(password, false)?;
                let mut joined = Vec::with_capacity(username.len() + 1 + password.len());
                joined.extend_from_slice(username);
                joined.push(b':');
                joined.extend_from_slice(password);
                let value = format!("Basic {}", STANDARD.encode(&joined));
                request.push_header("authorization".to_owned(), value);
                secrets.push(Zeroizing::new(password.to_vec()));
                secrets.push(Zeroizing::new(joined));
            }
            InjectionPlacement::Header { name, prefix } => {
                let token = credential
                    .material()
                    .as_bearer()
                    .ok_or(HttpEffectError::CredentialPlacement)?;
                let token_text = std::str::from_utf8(token).map_err(|_| HttpEffectError::CredentialPlacement)?;
                if !is_valid_field_value(token) {
                    return Err(HttpEffectError::CredentialPlacement);
                }
                let value = format!("{prefix}{token_text}");
                if !is_valid_field_value(value.as_bytes()) {
                    return Err(HttpEffectError::CredentialPlacement);
                }
                request.push_header(name.clone(), value);
                secrets.push(Zeroizing::new(token.to_vec()));
            }
        }
        Ok((request, InjectedSecret { values: secrets }))
    }

    #[cfg(test)]
    async fn dispatch(
        &self,
        binding: &AdmittedHttpBinding,
        request: HttpAdmissionRequest<'_>,
        credential: Option<&VerifiedCredential>,
    ) -> Result<HttpEffectResponse, HttpEffectError> {
        self.dispatch_authorized(binding, request, credential, &InvocationId::default())
            .await
    }

    async fn dispatch_authorized(
        &self,
        binding: &AdmittedHttpBinding,
        request: HttpAdmissionRequest<'_>,
        credential: Option<&VerifiedCredential>,
        invocation: &InvocationId,
    ) -> Result<HttpEffectResponse, HttpEffectError> {
        let prepared = self.prepare_request(binding, &request)?;
        let (prepared, secrets) = match (binding.is_storage_redirect(), credential) {
            (true, None) => (prepared, InjectedSecret { values: Vec::new() }),
            (false, Some(credential)) => self.inject_credential(binding, &prepared, credential)?,
            _ => return Err(HttpEffectError::AuthorityMismatch),
        };
        let _permit = self
            .concurrency
            .try_acquire(binding.grant_id(), self.transport.limits().max_in_flight_per_grant)?;
        let secret_refs: Vec<&[u8]> = secrets.values.iter().map(|value| value.as_slice()).collect();
        let budget = prepared.deadline(*self.transport.limits());
        let mut observation = None;
        let finish = if let Some(observer) = &self.observer {
            self.effective_deadline(binding, credential, budget)?;
            observer.start(binding.grant(), invocation, request.method())
        } else {
            None
        };
        // Time spent starting telemetry must never extend a grant or credential deadline.
        let deadline = self.effective_deadline(binding, credential, budget)?;
        let result = self
            .transport
            .send_observed(&prepared, &secret_refs, deadline, &mut observation)
            .await;
        if let Some(finish) = finish {
            finish(observation.map(|value| value.status));
        }
        let response = match result {
            Ok(response) => response,
            Err(source) => match observation {
                Some(observation) => return Err(HttpEffectError::ProviderResponse { source, observation }),
                None => return Err(HttpEffectError::Transport(source)),
            },
        };
        Ok(match response {
            ProviderReply::Buffered(response) => {
                let mut reply = HttpEffectResponse::from_provider(response.status, response.headers, response.body);
                // A filtered diagnostic can be shorter than the provider reply.
                reply.provider_bytes_read = observation
                    .map(|value| value.response_bytes)
                    .filter(|bytes| *bytes != reply.body().len() as u64);
                reply
            }
            ProviderReply::Streamed(bytes) => HttpEffectResponse::from_stream(bytes),
        })
    }

    fn effective_deadline(
        &self,
        binding: &AdmittedHttpBinding,
        credential: Option<&VerifiedCredential>,
        mut deadline: Duration,
    ) -> Result<Duration, HttpEffectError> {
        let now = SystemTime::now();
        let grant_expiry = binding
            .grant_expires_at()
            .map(|seconds| {
                let seconds = u64::try_from(seconds).map_err(|_| HttpEffectError::DeadlineExceeded)?;
                SystemTime::UNIX_EPOCH
                    .checked_add(Duration::from_secs(seconds))
                    .ok_or(HttpEffectError::DeadlineExceeded)
            })
            .transpose()?;
        #[cfg(test)]
        let grant_expiry = match (grant_expiry, self.grant_expiry_override) {
            (Some(grant), Some(override_expiry)) => Some(grant.min(override_expiry)),
            (None, Some(override_expiry)) => Some(override_expiry),
            (grant, None) => grant,
        };
        if let Some(expires_at) = grant_expiry {
            let remaining = expires_at
                .duration_since(now)
                .map_err(|_| HttpEffectError::DeadlineExceeded)?;
            deadline = deadline.min(remaining);
        }
        if let Some(credential) = credential {
            let credential_remaining = credential
                .valid_until()
                .duration_since(now)
                .map_err(|_| HttpEffectError::CredentialExpired)?;
            deadline = deadline.min(credential_remaining);
        }
        if deadline.is_zero() {
            return Err(HttpEffectError::DeadlineExceeded);
        }
        Ok(deadline)
    }
}

impl<'request> HttpEffectPort<HttpAdmissionRequest<'request>> for HttpEffect {
    type Error = HttpEffectError;

    fn request_facts(&self, request: &HttpAdmissionRequest<'request>) -> Option<HttpRequestFacts> {
        Some(HttpRequestFacts::new(request.method(), request.target_uri()))
    }

    fn validate_request(
        &self,
        binding: &AdmittedHttpBinding,
        request: &HttpAdmissionRequest<'request>,
    ) -> Result<(), Self::Error> {
        self.prepare_request(binding, request).map(|_| ())
    }

    fn response_rejection(&self, error: &Self::Error) -> Option<HttpResponseRejection> {
        let source = match error {
            HttpEffectError::Transport(source) | HttpEffectError::ProviderResponse { source, .. } => source,
            _ => return None,
        };
        match source {
            TransportError::CredentialEcho
            | TransportError::ResponsePolicy(LinearResponsePolicyError::CredentialEcho) => {
                Some(HttpResponseRejection::CredentialResponseRejected)
            }
            TransportError::ResponseContentTooLarge => Some(HttpResponseRejection::ResponseTooLarge),
            source if source.is_response_rejection() => Some(HttpResponseRejection::ProviderResponseRejected),
            _ => None,
        }
    }

    fn response_observation(&self, error: &Self::Error) -> Option<ProviderResponseObservation> {
        match error {
            HttpEffectError::ProviderResponse { observation, .. } => Some(*observation),
            _ => None,
        }
    }

    async fn send(
        &self,
        request: PinnedHttpRequest<HttpAdmissionRequest<'request>>,
        authorization: SendAuthorization,
    ) -> Result<HttpEffectResponse, Self::Error> {
        if authorization.invocation_id() != request.invocation_id()
            || authorization.owner_fence() != request.owner_fence()
        {
            return Err(HttpEffectError::AuthorizationMismatch);
        }
        let binding = request.binding().clone();
        let (request, credential) = request.into_parts();
        self.dispatch_authorized(&binding, request, credential.as_ref(), authorization.invocation_id())
            .await
    }
}

/// Credential literals that must not appear in a provider response.
struct InjectedSecret {
    values: Vec<Zeroizing<Vec<u8>>>,
}

impl std::fmt::Debug for InjectedSecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InjectedSecret")
            .field("value_count", &self.values.len())
            .finish()
    }
}

fn resolve_injection(
    profile: &ProxyProfile,
    role: Option<&CredentialRoleName>,
) -> Result<ResolvedInjection, HttpEffectError> {
    let role = role
        .filter(|role| !role.value.is_empty())
        .ok_or(HttpEffectError::InjectionNotConfigured)?;
    let mut matches = profile
        .credential_injections
        .iter()
        .filter(|injection| injection.role.as_option() == Some(role));
    let injection = matches.next().ok_or(HttpEffectError::InjectionNotConfigured)?;
    if matches.next().is_some() {
        return Err(HttpEffectError::InvalidProfile);
    }
    let placement = match injection.placement.as_ref() {
        Some(Placement::Bearer(_)) => InjectionPlacement::Bearer,
        Some(Placement::Basic(_)) => InjectionPlacement::Basic,
        Some(Placement::Header(header)) => {
            let name = header.name.as_str();
            if name.is_empty()
                || name != name.to_ascii_lowercase()
                || !is_field_name(name)
                || is_forbidden_injection_header(name)
            {
                return Err(HttpEffectError::InvalidProfile);
            }
            let prefix = header.prefix.clone().unwrap_or_default();
            if !is_valid_field_value(prefix.as_bytes()) {
                return Err(HttpEffectError::InvalidProfile);
            }
            InjectionPlacement::Header {
                name: name.to_owned(),
                prefix,
            }
        }
        None => return Err(HttpEffectError::InvalidProfile),
    };
    Ok(ResolvedInjection { placement })
}

fn is_forbidden_injection_header(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "content-length"
            | "content-type"
            | "content-encoding"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "upgrade"
            | "expect"
            | "range"
            | "if-range"
            | "cookie"
            | "cookie2"
            | "set-cookie"
            | "authorization"
            | "forwarded"
            | "via"
            | "accept-encoding"
            | "content-digest"
            | "signature"
            | "signature-input"
            | "http2-settings"
    ) || name.starts_with("x-forwarded-")
        || name.starts_with("trogon-connection-")
}

fn validate_bearer(token: &[u8]) -> Result<&str, HttpEffectError> {
    let token = std::str::from_utf8(token).map_err(|_| HttpEffectError::CredentialPlacement)?;
    if token.is_empty()
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'='))
    {
        return Err(HttpEffectError::CredentialPlacement);
    }
    Ok(token)
}

fn validate_basic_part(value: &[u8], username: bool) -> Result<&[u8], HttpEffectError> {
    if !is_valid_field_value(value) || (username && value.contains(&b':')) {
        return Err(HttpEffectError::CredentialPlacement);
    }
    Ok(value)
}

#[cfg(test)]
mod tests;

mod constants;
pub use constants::DEFAULT_PROCESS_CONCURRENCY;
