//! Trusted HTTPS transport for the Connector relay.
//!
//! The transport is the provider-facing half of the relay boundary. It
//! validates the admitted request against the immutable binding, the
//! release-approved destination, the configured HTTP restrictions, and the
//! selected transport profile before any provider dispatch. It also
//! owns response framing, bounds, and credential-echo checks.
//!
//! It never selects a credential, a destination, or a retry. Credential
//! material arrives only from the broker-backed effect layer and is injected
//! after the request has been validated.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use sha2::{Digest as _, Sha256};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    HttpMethod, HttpRequestRestrictions, HttpTransportProfile, ProxyBinding,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::catalog::v1alpha1::{
    ApiDestination, ProxyLimits, ProxyProfile, api_destination::Authentication as ApiDestinationAuthentication,
};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

use super::http_admission::{HttpAdmissionRequest, ResponseMode, StreamSender};
use super::journaled_http::{AdmittedHttpBinding, ProviderResponseObservation};
use super::linear_response_policy::{LinearResponsePolicy, LinearResponsePolicyError};

/// Effective bounds for one relay operation.
///
/// Platform defaults may be lowered by the release profile. Values above the
/// platform default never raise it, and values above the absolute ceiling are
/// rejected when the transport is built.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransportLimits {
    pub max_request_content: usize,
    pub max_response_content: usize,
    pub max_request_header_section: usize,
    pub max_response_header_section: usize,
    pub max_header_fields: usize,
    pub max_request_target: usize,
    pub connect_timeout: Duration,
    pub total_deadline: Duration,
    pub model_stream_deadline: Duration,
    pub max_in_flight_per_grant: usize,
}

impl Default for TransportLimits {
    fn default() -> Self {
        Self::platform()
    }
}

impl TransportLimits {
    #[must_use]
    pub const fn platform() -> Self {
        Self {
            max_request_content: DEFAULT_MAX_REQUEST_CONTENT,
            max_response_content: DEFAULT_MAX_RESPONSE_CONTENT,
            max_request_header_section: DEFAULT_MAX_HEADER_SECTION,
            max_response_header_section: DEFAULT_MAX_HEADER_SECTION,
            max_header_fields: DEFAULT_MAX_HEADER_FIELDS,
            max_request_target: DEFAULT_MAX_REQUEST_TARGET,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            total_deadline: DEFAULT_TOTAL_DEADLINE,
            model_stream_deadline: MAX_MODEL_STREAM_DEADLINE,
            max_in_flight_per_grant: DEFAULT_MAX_IN_FLIGHT_PER_GRANT,
        }
    }

    // Preserve shorter operator limits, including existing configurations that
    // only set total_deadline. An explicit release deadline narrows both budgets.
    pub(super) fn stream_deadline(self) -> Duration {
        if self.total_deadline < DEFAULT_TOTAL_DEADLINE {
            self.model_stream_deadline.min(self.total_deadline)
        } else {
            self.model_stream_deadline
        }
    }

    /// Applies the release's optional lower bounds.
    pub fn narrowed(self, profile: Option<&ProxyLimits>) -> Result<Self, TransportError> {
        let Some(profile) = profile else {
            return Ok(self);
        };
        Ok(Self {
            max_request_content: lower_usize(self.max_request_content, profile.max_request_bytes, true)?,
            max_response_content: lower_usize(self.max_response_content, profile.max_response_bytes, true)?,
            max_request_header_section: lower_usize(
                self.max_request_header_section,
                profile.max_request_header_bytes,
                false,
            )?,
            max_response_header_section: lower_usize(
                self.max_response_header_section,
                profile.max_response_header_bytes,
                false,
            )?,
            max_header_fields: lower_usize(self.max_header_fields, profile.max_header_fields, false)?,
            max_request_target: lower_usize(self.max_request_target, profile.max_request_target_bytes, false)?,
            connect_timeout: lower_duration(self.connect_timeout, profile.connect_timeout.as_option())?,
            total_deadline: lower_duration(self.total_deadline, profile.total_deadline.as_option())?,
            model_stream_deadline: lower_duration(self.stream_deadline(), profile.total_deadline.as_option())?,
            max_in_flight_per_grant: lower_usize(self.max_in_flight_per_grant, profile.max_in_flight_per_grant, false)?,
        })
    }

    fn validated(self) -> Result<Self, TransportError> {
        if self.max_request_content > ABSOLUTE_MAX_REQUEST_CONTENT
            || self.max_response_content > ABSOLUTE_MAX_RESPONSE_CONTENT
            || self.max_request_header_section > ABSOLUTE_MAX_HEADER_SECTION
            || self.max_response_header_section > ABSOLUTE_MAX_HEADER_SECTION
            || self.max_header_fields > ABSOLUTE_MAX_HEADER_FIELDS
            || self.max_request_target > ABSOLUTE_MAX_REQUEST_TARGET
            || self.connect_timeout > ABSOLUTE_CONNECT_TIMEOUT
            || self.total_deadline > ABSOLUTE_TOTAL_DEADLINE
            || self.model_stream_deadline > MAX_MODEL_STREAM_DEADLINE
            || self.model_stream_deadline.is_zero()
            || self.max_in_flight_per_grant > ABSOLUTE_MAX_IN_FLIGHT_PER_GRANT
        {
            return Err(TransportError::InvalidLimits);
        }
        if self.max_request_header_section == 0
            || self.max_response_header_section == 0
            || self.max_header_fields == 0
            || self.max_request_target == 0
            || self.connect_timeout.is_zero()
            || self.total_deadline.is_zero()
            || self.max_in_flight_per_grant == 0
        {
            return Err(TransportError::InvalidLimits);
        }
        Ok(self)
    }
}

fn lower_usize(platform: usize, requested: Option<u32>, allow_zero: bool) -> Result<usize, TransportError> {
    let Some(requested) = requested else {
        return Ok(platform);
    };
    let requested = usize::try_from(requested).map_err(|_| TransportError::InvalidLimits)?;
    if requested == 0 && !allow_zero {
        return Err(TransportError::InvalidLimits);
    }
    Ok(platform.min(requested))
}

fn lower_duration(
    platform: Duration,
    requested: Option<&buffa_types::google::protobuf::Duration>,
) -> Result<Duration, TransportError> {
    let Some(requested) = requested else {
        return Ok(platform);
    };
    if requested.seconds < 0 || requested.nanos < 0 || requested.nanos >= 1_000_000_000 {
        return Err(TransportError::InvalidLimits);
    }
    let requested = Duration::new(requested.seconds as u64, requested.nanos as u32);
    if requested.is_zero() {
        return Err(TransportError::InvalidLimits);
    }
    Ok(platform.min(requested))
}

/// Network admission policy for provider destinations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EgressPolicy {
    require_https: bool,
    allow_non_public: bool,
    #[cfg(feature = "test-support")]
    fixture_port: Option<std::num::NonZeroU16>,
}

impl EgressPolicy {
    /// The reviewed production policy: HTTPS and public addresses only.
    #[must_use]
    pub const fn reviewed() -> Self {
        Self {
            require_https: true,
            allow_non_public: false,
            #[cfg(feature = "test-support")]
            fixture_port: None,
        }
    }

    /// Loopback HTTP for deterministic local fixtures.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn loopback_fixture() -> Self {
        Self {
            require_https: false,
            allow_non_public: true,
            #[cfg(feature = "test-support")]
            fixture_port: None,
        }
    }

    /// Keep the admitted destination intact for grant and broker checks, then
    /// route the network effect exclusively to the loopback test server.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub const fn loopback_fixture_at(port: std::num::NonZeroU16) -> Self {
        Self {
            fixture_port: Some(port),
            ..Self::loopback_fixture()
        }
    }

    #[cfg(test)]
    pub const fn require_https(self) -> bool {
        self.require_https
    }

    #[cfg(test)]
    pub const fn allow_non_public(self) -> bool {
        self.allow_non_public
    }

    fn permits_address(self, address: IpAddr) -> bool {
        if self.allow_non_public {
            address.is_loopback()
        } else {
            is_public_address(address)
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TransportError {
    #[error("transport limits are invalid")]
    InvalidLimits,
    #[error("the reviewed HTTP client could not be built")]
    Client,
    #[error("the admitted binding has an unsupported HTTPS profile")]
    InvalidBinding,
    #[error("the provider destination is not admitted by the connector profile")]
    DestinationNotAdmitted,
    #[error("the provider destination is invalid")]
    InvalidDestination,
    #[error("the provider destination is not publicly routable")]
    EgressRefused,
    #[error("the provider destination did not resolve")]
    Resolve,
    #[error("the HTTP method is not supported")]
    UnsupportedMethod,
    #[error("the request target is not the binding's relay route")]
    InvalidTarget,
    #[error("the request target exceeds the finite bound")]
    RequestTargetTooLarge,
    #[error("the request has too many header fields")]
    TooManyHeaders,
    #[error("the request header section exceeds the finite bound")]
    RequestHeadersTooLarge,
    #[error("the request content exceeds the finite bound")]
    RequestContentTooLarge,
    #[error("an HTTP field is invalid")]
    InvalidHeader,
    #[error("an HTTP field is not permitted on the provider leg")]
    ForbiddenHeader,
    #[error("a required signed HTTP field is missing")]
    MissingSignedField,
    #[error("the request content digest is invalid")]
    ContentDigest,
    #[error("the request content coding is not supported")]
    ContentCoding,
    #[error("the request is not admitted by the HTTP restrictions")]
    RestrictionDenied,
    #[error("the HTTP restriction configuration is invalid")]
    InvalidRestrictions,
    #[error("the provider response header section exceeds the finite bound")]
    ResponseHeadersTooLarge,
    #[error("the provider response content exceeds the finite bound")]
    ResponseContentTooLarge,
    #[error("the provider response framing is not supported")]
    ResponseFraming,
    #[error("the provider response coding is not supported")]
    ResponseCoding,
    #[error("the provider response is not supported by the selected profile")]
    ResponseUnsupported,
    #[error("the provider response echoed credential material")]
    CredentialEcho,
    #[error(transparent)]
    ResponsePolicy(#[from] LinearResponsePolicyError),
    #[error("the relay deadline elapsed")]
    DeadlineExceeded,
    #[error("the provider could not be reached before dispatch")]
    Connect,
    #[error("the provider request was not sent")]
    Send,
    #[error("the provider response timed out")]
    ResponseTimeout,
    #[error("the provider response was not received completely")]
    ResponseIncomplete,
}

impl TransportError {
    /// Whether the failure happened before any provider bytes were sent.
    #[must_use]
    pub const fn is_pre_dispatch(&self) -> bool {
        if let Self::ResponsePolicy(error) = self {
            return error.is_pre_dispatch();
        }
        matches!(
            self,
            Self::InvalidLimits
                | Self::Client
                | Self::InvalidBinding
                | Self::DestinationNotAdmitted
                | Self::InvalidDestination
                | Self::EgressRefused
                | Self::Resolve
                | Self::UnsupportedMethod
                | Self::InvalidTarget
                | Self::RequestTargetTooLarge
                | Self::TooManyHeaders
                | Self::RequestHeadersTooLarge
                | Self::RequestContentTooLarge
                | Self::InvalidHeader
                | Self::ForbiddenHeader
                | Self::MissingSignedField
                | Self::ContentDigest
                | Self::ContentCoding
                | Self::RestrictionDenied
                | Self::InvalidRestrictions
                | Self::Connect
                | Self::DeadlineExceeded
        )
    }

    /// Whether the provider response was rejected by the selected profile.
    #[must_use]
    pub const fn is_response_rejection(&self) -> bool {
        if let Self::ResponsePolicy(error) = self {
            return error.is_response_rejection();
        }
        matches!(
            self,
            Self::ResponseHeadersTooLarge
                | Self::ResponseContentTooLarge
                | Self::ResponseFraming
                | Self::ResponseCoding
                | Self::ResponseUnsupported
                | Self::CredentialEcho
        )
    }
}

/// The validated provider request. The relay constructs the authority and
/// framing; the workload cannot supply them.
#[derive(Clone)]
pub struct PreparedProviderRequest {
    method: String,
    url: reqwest::Url,
    authority: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    response_policy: Option<LinearResponsePolicy>,
    stream_sender: Option<StreamSender>,
}

impl std::fmt::Debug for PreparedProviderRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedProviderRequest")
            .field("method", &self.method)
            .field("authority", &self.authority)
            .field("header_count", &self.headers.len())
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

impl PreparedProviderRequest {
    pub(super) fn deadline(&self, limits: TransportLimits) -> Duration {
        if self.stream_sender.is_some() {
            limits.stream_deadline()
        } else {
            limits.total_deadline
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn method(&self) -> &str {
        &self.method
    }

    #[cfg(test)]
    #[must_use]
    pub fn url(&self) -> &reqwest::Url {
        &self.url
    }

    #[cfg(test)]
    #[must_use]
    pub fn authority(&self) -> &str {
        &self.authority
    }

    #[cfg(test)]
    #[must_use]
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    #[cfg(test)]
    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub(crate) fn push_header(&mut self, name: String, value: String) {
        self.headers.push((name, value));
    }
}

pub(super) enum ProviderReply {
    Buffered(ProviderResponse),
    Streamed(u64),
}

enum CheckedReply {
    Stream,
    Native(native_responses::ContentType),
    Finite(Vec<(String, Vec<u8>)>),
}

/// A fully buffered, policy-checked provider response.
#[derive(Clone, Eq, PartialEq)]
pub struct ProviderResponse {
    pub(super) status: u16,
    pub(super) headers: Vec<(String, Vec<u8>)>,
    pub(super) body: Vec<u8>,
}

impl std::fmt::Debug for ProviderResponse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderResponse")
            .field("status", &self.status)
            .field("header_count", &self.headers.len())
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

impl ProviderResponse {
    #[cfg(test)]
    #[must_use]
    pub const fn status(&self) -> u16 {
        self.status
    }

    #[cfg(test)]
    #[must_use]
    pub fn headers(&self) -> &[(String, Vec<u8>)] {
        &self.headers
    }

    #[cfg(test)]
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&[u8]> {
        self.headers
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_slice())
    }

    #[cfg(test)]
    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

/// The HTTPS transport. One instance may serve one approved origin.
#[derive(Clone)]
pub struct HttpTransport {
    pub(super) native_responses: bool,
    policy: EgressPolicy,
    response_policies: HashMap<String, LinearResponsePolicy>,
    limits: TransportLimits,
    client: reqwest::Client,
}

impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HttpTransport")
            .field("policy", &self.policy)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl HttpTransport {
    pub fn new(policy: EgressPolicy, limits: TransportLimits) -> Result<Self, TransportError> {
        let limits = limits.validated()?;
        trogon_std::install_default_crypto_provider();
        let resolver = PolicyResolver { policy };
        let client = reqwest::Client::builder()
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .https_only(policy.require_https)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
            .connect_timeout(limits.connect_timeout)
            .timeout(limits.total_deadline)
            .dns_resolver(Arc::new(resolver))
            .build()
            .map_err(|_| TransportError::Client)?;
        Ok(Self {
            native_responses: false,
            policy,
            response_policies: HashMap::new(),
            limits,
            client,
        })
    }

    pub fn with_response_policies(mut self, policies: HashMap<String, LinearResponsePolicy>) -> Self {
        self.response_policies = policies;
        self
    }

    #[cfg(test)]
    pub const fn policy(&self) -> &EgressPolicy {
        &self.policy
    }

    #[must_use]
    pub const fn limits(&self) -> &TransportLimits {
        &self.limits
    }

    /// Validates the signed ingress and builds the exact provider request.
    pub fn prepare(
        &self,
        binding: &AdmittedHttpBinding,
        profile: &ProxyProfile,
        restrictions: &[HttpRequestRestrictions],
        request: &HttpAdmissionRequest<'_>,
    ) -> Result<PreparedProviderRequest, TransportError> {
        let proxy = binding.binding();
        if binding.binding_id().value.is_empty() || proxy.transport_profile != profile.transport_profile {
            return Err(TransportError::InvalidBinding);
        }
        validate_relay_origin(&proxy.relay_origin, &self.policy)?;
        let upstream = proxy.upstream.as_option().ok_or(TransportError::InvalidDestination)?;
        self.validate_upstream(upstream)?;
        let destination = validate_destination(profile, proxy)?;
        if proxy.credential_role.is_unset() && !binding.is_storage_redirect() {
            return Err(TransportError::DestinationNotAdmitted);
        }

        let method = request.method();
        if !is_supported_method(method) {
            return Err(TransportError::UnsupportedMethod);
        }
        if request.body().len() > self.limits.max_request_content {
            return Err(TransportError::RequestContentTooLarge);
        }
        if matches!(method, "GET" | "HEAD") && !request.body().is_empty() {
            return Err(TransportError::RequestContentTooLarge);
        }
        let target = self.provider_target(proxy, request.target_uri())?;
        let headers = self.prepare_request_headers(
            request.headers(),
            profile,
            proxy.credential_role.as_option(),
            request.body(),
        )?;
        let stream_sender = match proxy.transport_profile.as_known() {
            Some(HttpTransportProfile::FiniteBufferedHttpsV1) => None,
            Some(HttpTransportProfile::ModelSseHttpsV1) => {
                if (method == "GET" && binding.workload_purpose() != Some(WorkloadPurpose::ModelInference))
                    || destination.file_import_rules.is_set()
                    || profile.response_policy.is_set()
                    || self.response_policies.contains_key(&binding.binding_id().value)
                    || super::linear_response_policy::requires_linear_policy(proxy)
                {
                    return Err(TransportError::InvalidBinding);
                }
                model_sse::validate_request(request, target.path_query, &headers)?
            }
            _ => return Err(TransportError::InvalidBinding),
        };
        match binding.workload_purpose() {
            Some(WorkloadPurpose::ModelInference) => {
                if proxy.transport_profile.as_known() != Some(HttpTransportProfile::ModelSseHttpsV1)
                    || binding.restrictions().is_empty()
                    || !binding
                        .restrictions()
                        .iter()
                        .all(|rules| model_request_allowed(rules, method, upstream, target.path))
                {
                    return Err(TransportError::RestrictionDenied);
                }
            }
            Some(WorkloadPurpose::FileImport) => {
                let rules = destination
                    .file_import_rules
                    .as_option()
                    .ok_or(TransportError::RestrictionDenied)?;
                validate_file_import_rules(proxy, rules)?;
                enforce_restrictions(std::slice::from_ref(rules), method, upstream, target.path)?;
            }
            Some(_) => return Err(TransportError::InvalidBinding),
            None => {}
        }
        if let Some(profile_restrictions) = profile.restrictions.as_option() {
            enforce_restrictions(
                std::slice::from_ref(profile_restrictions),
                method,
                upstream,
                target.path,
            )?;
        }
        enforce_restrictions(restrictions, method, upstream, target.path)?;
        let response_policy = self.response_policies.get(binding.binding_id().value.as_str()).copied();
        if let Some(policy) = &response_policy {
            policy.check_request(method, target.path, request.headers())?;
        }

        let (url, authority) = self.provider_url(upstream, target.path_query)?;
        Ok(PreparedProviderRequest {
            method: method.to_owned(),
            url,
            authority,
            headers,
            body: request.body().to_vec(),
            response_policy,
            stream_sender,
        })
    }

    /// Sends one validated request and returns a fully checked response.
    ///
    /// `secrets` contains the exact credential literals that must never be
    /// released in a header or body. The caller keeps them alive for the
    /// duration of the call.
    #[cfg(test)]
    pub async fn send(
        &self,
        request: &PreparedProviderRequest,
        secrets: &[&[u8]],
        deadline: Duration,
    ) -> Result<ProviderResponse, TransportError> {
        match self.send_observed(request, secrets, deadline, &mut None).await? {
            ProviderReply::Buffered(response) => Ok(response),
            ProviderReply::Streamed(_) => Err(TransportError::ResponseUnsupported),
        }
    }

    pub(super) async fn send_observed(
        &self,
        request: &PreparedProviderRequest,
        secrets: &[&[u8]],
        deadline: Duration,
        observation: &mut Option<ProviderResponseObservation>,
    ) -> Result<ProviderReply, TransportError> {
        if deadline.is_zero() {
            return Err(TransportError::DeadlineExceeded);
        }
        let method =
            reqwest::Method::from_bytes(request.method.as_bytes()).map_err(|_| TransportError::UnsupportedMethod)?;
        let mut builder = self
            .client
            .request(method, request.url.clone())
            .timeout(deadline)
            .header(reqwest::header::HOST, request.authority.as_str());
        for (name, value) in &request.headers {
            let name =
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| TransportError::InvalidHeader)?;
            let value = reqwest::header::HeaderValue::from_bytes(value.as_bytes())
                .map_err(|_| TransportError::InvalidHeader)?;
            builder = builder.header(name, value);
        }
        if !request.body.is_empty() {
            builder = builder.body(request.body.clone());
        }
        let dispatch = async {
            let response = builder.send().await.map_err(classify_send_error)?;
            let received = observation.insert(ProviderResponseObservation {
                status: response.status().as_u16(),
                response_bytes: 0,
            });
            self.read_response(request, response, secrets, received).await
        };
        if let Some(sender) = &request.stream_sender {
            // Only a validated stream dispatch may extend the listener's wait for the first byte.
            sender.mode.send_replace(ResponseMode::ModelStream);
            let result = tokio::select! {
                biased;
                () = sender.chunks.closed() => Err(TransportError::ResponseIncomplete),
                () = tokio::time::sleep(deadline) => Err(TransportError::ResponseTimeout),
                reply = dispatch => reply,
            };
            if !matches!(result, Ok(ProviderReply::Streamed(_))) {
                sender.mark_buffered();
            }
            result
        } else {
            dispatch.await
        }
    }

    async fn read_response(
        &self,
        request: &PreparedProviderRequest,
        response: reqwest::Response,
        secrets: &[&[u8]],
        observation: &mut ProviderResponseObservation,
    ) -> Result<ProviderReply, TransportError> {
        let status = response.status().as_u16();
        let mut raw_headers: Vec<(String, Vec<u8>)> = Vec::new();
        for (name, value) in response.headers() {
            raw_headers.push((name.as_str().to_owned(), value.as_bytes().to_vec()));
        }
        self.check_response_header_bounds(&raw_headers)?;
        let bodyless = is_bodyless(status, request.method == "HEAD");
        if !bodyless
            && response
                .content_length()
                .is_some_and(|length| length > self.limits.max_response_content as u64)
        {
            observation.response_bytes = self.limits.max_response_content as u64;
            return Err(TransportError::ResponseContentTooLarge);
        }
        if let Some(sender) = &request.stream_sender {
            // A close-delimited HTTP/1 response cannot distinguish a broken
            // connection from a successful end to a paid operation.
            if response.version() != reqwest::Version::HTTP_2
                && !response.headers().contains_key(reqwest::header::TRANSFER_ENCODING)
                && !response.headers().contains_key(reqwest::header::CONTENT_LENGTH)
            {
                return Err(TransportError::ResponseFraming);
            }
            let fallback = match self.check_response(request, status, raw_headers, &[], secrets)? {
                CheckedReply::Stream => None,
                CheckedReply::Native(kind) if status == 200 && kind.is_generic() => Some(kind),
                CheckedReply::Native(content_type) => {
                    sender.mark_buffered();
                    let limit = self.limits.max_response_content;
                    let body = Self::read_body(
                        response,
                        observation,
                        if status >= 400 {
                            limit.min(MAX_NATIVE_RESPONSES_ERROR_BYTES)
                        } else {
                            limit
                        },
                    )
                    .await?;
                    return content_type.reply(status, body, secrets);
                }
                CheckedReply::Finite(_) => return Err(TransportError::ResponseUnsupported),
            };
            return model_sse::forward(
                response,
                sender,
                secrets,
                self.limits.max_response_content,
                observation,
                fallback,
            )
            .await;
        }
        let body = Self::read_body(response, observation, self.limits.max_response_content).await?;
        let CheckedReply::Finite(headers) = self.check_response(request, status, raw_headers, &body, secrets)? else {
            return Err(TransportError::ResponseUnsupported);
        };
        Ok(ProviderReply::Buffered(ProviderResponse { status, headers, body }))
    }

    async fn read_body(
        mut response: reqwest::Response,
        observation: &mut ProviderResponseObservation,
        limit: usize,
    ) -> Result<Vec<u8>, TransportError> {
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(classify_response_error)? {
            if body.len().saturating_add(chunk.len()) > limit {
                observation.response_bytes = limit as u64;
                return Err(TransportError::ResponseContentTooLarge);
            }
            body.extend_from_slice(&chunk);
            observation.response_bytes = body.len() as u64;
        }
        Ok(body)
    }

    fn check_response(
        &self,
        request: &PreparedProviderRequest,
        status: u16,
        raw_headers: Vec<(String, Vec<u8>)>,
        body: &[u8],
        secrets: &[&[u8]],
    ) -> Result<CheckedReply, TransportError> {
        if status == 101 || (100..200).contains(&status) {
            return Err(TransportError::ResponseUnsupported);
        }
        if status == 206 {
            return Err(TransportError::ResponseUnsupported);
        }
        let bodyless = is_bodyless(status, request.method == "HEAD");
        if bodyless && !body.is_empty() {
            return Err(TransportError::ResponseFraming);
        }
        if status == 205 && !body.is_empty() {
            return Err(TransportError::ResponseFraming);
        }

        let mut connection_tokens: Vec<String> = Vec::new();
        for (name, value) in &raw_headers {
            if name.eq_ignore_ascii_case("connection") {
                let text = std::str::from_utf8(value).map_err(|_| TransportError::ResponseFraming)?;
                for token in text.split(',') {
                    let token = token.trim().to_ascii_lowercase();
                    if !token.is_empty() {
                        if !is_field_name(&token) {
                            return Err(TransportError::ResponseFraming);
                        }
                        connection_tokens.push(token);
                    }
                }
            }
        }

        let mut content_length: Option<&[u8]> = None;
        let mut content_types: Vec<&[u8]> = Vec::new();
        let mut has_transfer_encoding = false;
        let mut has_trailer = false;
        for (name, value) in &raw_headers {
            let lower = name.to_ascii_lowercase();
            if !is_field_name(&lower) || !is_valid_field_value(value) {
                return Err(TransportError::ResponseFraming);
            }
            match lower.as_str() {
                "content-encoding" => return Err(TransportError::ResponseCoding),
                "content-range" => return Err(TransportError::ResponseUnsupported),
                "trailer" => has_trailer = true,
                "transfer-encoding" => {
                    if has_transfer_encoding || !value.eq_ignore_ascii_case(b"chunked") {
                        return Err(TransportError::ResponseFraming);
                    }
                    has_transfer_encoding = true;
                }
                "content-length" => {
                    if content_length.is_some() || !is_decimal(value) {
                        return Err(TransportError::ResponseFraming);
                    }
                    content_length = Some(value);
                }
                "content-type" => content_types.push(value),
                _ => {}
            }
        }
        if has_trailer {
            return Err(TransportError::ResponseFraming);
        }
        if status == 204 && (content_length.is_some() || has_transfer_encoding) {
            return Err(TransportError::ResponseFraming);
        }
        if status == 205 && content_length.is_some_and(|value| value != b"0") {
            return Err(TransportError::ResponseFraming);
        }
        if request.stream_sender.is_some() {
            if connection_tokens.iter().any(|name| name == "content-type")
                || (has_transfer_encoding && content_length.is_some())
            {
                return Err(TransportError::ResponseUnsupported);
            }
            if raw_headers.iter().any(|(_, value)| contains_secret(value, secrets)) {
                return Err(TransportError::CredentialEcho);
            }
            if self.native_responses && request.url.path() == "/v1/responses" {
                return native_responses::check(status, &content_types);
            }
            if status == 200 && model_sse::content_type(&content_types) {
                return Ok(CheckedReply::Stream);
            }
            return Err(TransportError::ResponseUnsupported);
        }
        for content_type in content_types {
            let media_type = content_type
                .split(|byte| *byte == b';')
                .next()
                .unwrap_or(content_type)
                .trim_ascii();
            if media_type.eq_ignore_ascii_case(b"text/event-stream")
                || media_type.eq_ignore_ascii_case(b"multipart/byteranges")
            {
                return Err(TransportError::ResponseUnsupported);
            }
        }
        if contains_secret(body, secrets) {
            return Err(TransportError::CredentialEcho);
        }
        if let Some(policy) = &request.response_policy {
            policy.check_response(status, &raw_headers, body, secrets)?;
        }

        let mut headers = Vec::new();
        for (name, value) in raw_headers {
            let lower = name.to_ascii_lowercase();
            if lower == "location" {
                if self.location_is_safe(&request.url, &value, secrets) {
                    headers.push((lower, value));
                }
                continue;
            }
            if contains_secret(&value, secrets) {
                return Err(TransportError::CredentialEcho);
            }
            if connection_tokens.iter().any(|token| token == &lower) {
                continue;
            }
            match lower.as_str() {
                "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "set-cookie"
                | "set-cookie2" => continue,
                _ => {}
            }
            if lower.starts_with("trogon-connection-") {
                continue;
            }
            headers.push((lower, value));
        }
        headers.push(("trogon-connection-response".to_owned(), b"upstream".to_vec()));
        Ok(CheckedReply::Finite(headers))
    }

    fn check_response_header_bounds(&self, raw_headers: &[(String, Vec<u8>)]) -> Result<(), TransportError> {
        if raw_headers.len() > self.limits.max_header_fields
            || header_section_len(
                raw_headers
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_slice())),
            ) > self.limits.max_response_header_section
        {
            return Err(TransportError::ResponseHeadersTooLarge);
        }
        Ok(())
    }

    fn location_is_safe(&self, base: &reqwest::Url, value: &[u8], secrets: &[&[u8]]) -> bool {
        if contains_secret(value, secrets) {
            return false;
        }
        let Ok(value) = std::str::from_utf8(value) else {
            return false;
        };
        let Ok(url) = base.join(value) else {
            return false;
        };
        if !url.username().is_empty() || url.password().is_some() {
            return false;
        }
        if self.policy.require_https {
            url.scheme() == "https"
        } else {
            matches!(url.scheme(), "https" | "http")
        }
    }

    fn provider_target<'a>(
        &self,
        binding: &ProxyBinding,
        target_uri: &'a str,
    ) -> Result<ProviderTarget<'a>, TransportError> {
        let prefix = format!("{}{}", binding.relay_origin, RELAY_PATH_PREFIX);
        let rest = target_uri.strip_prefix(&prefix).ok_or(TransportError::InvalidTarget)?;
        if !rest.starts_with('/') || rest.len() > self.limits.max_request_target {
            return Err(if rest.len() > self.limits.max_request_target {
                TransportError::RequestTargetTooLarge
            } else {
                TransportError::InvalidTarget
            });
        }
        let (path, query) = match rest.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (rest, None),
        };
        validate_path(path)?;
        if let Some(query) = query {
            validate_query(query)?;
        }
        Ok(ProviderTarget { path, path_query: rest })
    }

    fn provider_url(&self, upstream: &EgressHost, path_query: &str) -> Result<(reqwest::Url, String), TransportError> {
        #[cfg(feature = "test-support")]
        let upstream = match self.policy.fixture_port {
            Some(port) => &EgressHost {
                host: "127.0.0.1".into(),
                port: u32::from(port.get()),
            },
            None => upstream,
        };
        let port = u16::try_from(upstream.port).map_err(|_| TransportError::InvalidDestination)?;
        let scheme = if self.policy.require_https { "https" } else { "http" };
        let host = if upstream.host.contains(':') {
            format!("[{}]", upstream.host)
        } else {
            upstream.host.clone()
        };
        let default_port = if self.policy.require_https { 443 } else { 80 };
        let authority = if port == default_port {
            host.clone()
        } else {
            format!("{host}:{port}")
        };
        let url = reqwest::Url::parse(&format!("{scheme}://{authority}{path_query}"))
            .map_err(|_| TransportError::InvalidTarget)?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err(TransportError::InvalidTarget);
        }
        let (path, query) = match path_query.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (path_query, None),
        };
        if url.path() != path || url.query() != query {
            return Err(TransportError::InvalidTarget);
        }
        Ok((url, authority))
    }

    fn prepare_request_headers(
        &self,
        raw: &[(String, String)],
        profile: &ProxyProfile,
        role: Option<&trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialRoleName>,
        body: &[u8],
    ) -> Result<Vec<(String, String)>, TransportError> {
        if raw.len() > self.limits.max_header_fields
            || header_section_len(raw.iter().map(|(name, value)| (name.as_str(), value.as_bytes())))
                > self.limits.max_request_header_section
        {
            return Err(if raw.len() > self.limits.max_header_fields {
                TransportError::TooManyHeaders
            } else {
                TransportError::RequestHeadersTooLarge
            });
        }
        let injection_headers = injection_header_names(profile, role)?;
        let mut seen: Vec<String> = Vec::with_capacity(raw.len());
        let mut forwarded: Vec<(String, String)> = Vec::with_capacity(raw.len());
        let mut content_digest: Option<&str> = None;
        let mut saw_context = false;
        let mut saw_signature = false;
        let mut saw_signature_input = false;
        let mut saw_accept_encoding = false;
        let mut saw_content_type = false;

        for (name, value) in raw {
            if !is_field_name(name) || !is_valid_field_value(value.as_bytes()) {
                return Err(TransportError::InvalidHeader);
            }
            let lower = name.to_ascii_lowercase();
            if seen.iter().any(|existing| existing == &lower) {
                return Err(TransportError::InvalidHeader);
            }
            seen.push(lower.clone());
            let trimmed = value.trim_matches([' ', '\t']);
            match lower.as_str() {
                "trogon-connection-context" => {
                    saw_context = true;
                    continue;
                }
                "content-digest" => {
                    content_digest = Some(trimmed);
                    continue;
                }
                "signature" => {
                    saw_signature = true;
                    continue;
                }
                "signature-input" => {
                    saw_signature_input = true;
                    continue;
                }
                "accept-encoding" => {
                    if trimmed != "identity" {
                        return Err(TransportError::ContentCoding);
                    }
                    saw_accept_encoding = true;
                }
                "content-type" => saw_content_type = true,
                "content-encoding" => return Err(TransportError::ContentCoding),
                "host"
                | "content-length"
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
                | "http2-settings" => {
                    return Err(TransportError::ForbiddenHeader);
                }
                _ => {}
            }
            if lower.starts_with("x-forwarded-") || lower.starts_with("trogon-connection-") {
                return Err(TransportError::ForbiddenHeader);
            }
            if injection_headers.contains(&lower.as_str()) {
                return Err(TransportError::ForbiddenHeader);
            }
            forwarded.push((name.clone(), value.clone()));
        }
        if !saw_context || !saw_signature || !saw_signature_input || !saw_accept_encoding || !saw_content_type {
            return Err(TransportError::MissingSignedField);
        }
        verify_content_digest(content_digest.ok_or(TransportError::MissingSignedField)?, body)?;
        Ok(forwarded)
    }

    fn validate_upstream(&self, upstream: &EgressHost) -> Result<(), TransportError> {
        if upstream.port == 0 || upstream.port > u32::from(u16::MAX) {
            return Err(TransportError::InvalidDestination);
        }
        let host = upstream.host.as_str();
        if host.is_empty() || host.ends_with('.') || host.contains(['%', '/', '@', '*', ' ']) {
            return Err(TransportError::InvalidDestination);
        }
        if let Ok(address) = host.parse::<IpAddr>() {
            if address.to_string() != host {
                return Err(TransportError::InvalidDestination);
            }
            if !self.policy.permits_address(address) {
                return Err(TransportError::EgressRefused);
            }
            return Ok(());
        }
        validate_dns_name(host)
    }
}

fn validate_relay_origin(relay_origin: &str, policy: &EgressPolicy) -> Result<(), TransportError> {
    if relay_origin.ends_with('/') {
        return Err(TransportError::InvalidBinding);
    }
    let url = reqwest::Url::parse(relay_origin).map_err(|_| TransportError::InvalidBinding)?;
    let scheme_ok = if policy.require_https {
        url.scheme() == "https"
    } else {
        matches!(url.scheme(), "https" | "http")
    };
    if !scheme_ok
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(TransportError::InvalidBinding);
    }
    Ok(())
}

struct ProviderTarget<'a> {
    path: &'a str,
    path_query: &'a str,
}

fn is_supported_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS")
}

fn injection_header_names<'a>(
    profile: &'a ProxyProfile,
    role: Option<&trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialRoleName>,
) -> Result<Vec<&'a str>, TransportError> {
    let mut names = Vec::new();
    for injection in &profile.credential_injections {
        if role.is_some() && injection.role.as_option() != role {
            continue;
        }
        if let Some(trogonai_connections_proto::catalog::v1alpha1::credential_injection::Placement::Header(header)) =
            injection.placement.as_ref()
        {
            let name = header.name.to_ascii_lowercase();
            if !is_field_name(&name) || name != header.name {
                return Err(TransportError::InvalidHeader);
            }
            if !names.contains(&header.name.as_str()) {
                names.push(header.name.as_str());
            }
        }
    }
    if role.is_some() && names.len() > 1 {
        return Err(TransportError::InvalidHeader);
    }
    Ok(names)
}

fn verify_content_digest(raw: &str, body: &[u8]) -> Result<(), TransportError> {
    let encoded = raw
        .strip_prefix("sha-256=:")
        .and_then(|rest| rest.strip_suffix(':'))
        .ok_or(TransportError::ContentDigest)?;
    let supplied = STANDARD.decode(encoded).map_err(|_| TransportError::ContentDigest)?;
    if supplied.len() != 32 || STANDARD.encode(&supplied) != encoded {
        return Err(TransportError::ContentDigest);
    }
    if Sha256::digest(body).as_slice() != supplied.as_slice() {
        return Err(TransportError::ContentDigest);
    }
    Ok(())
}

// A Messages grant does not implicitly authorize the nested count_tokens endpoint.
pub(crate) fn model_request_allowed(
    restrictions: &HttpRequestRestrictions,
    method: &str,
    upstream: &EgressHost,
    path: &str,
) -> bool {
    let expected = match (method, path) {
        ("POST", "/v1/messages" | "/v1/messages/count_tokens" | "/v1/responses") => HttpMethod::Post,
        ("GET", "/v1/models") if restrictions.rules.len() == 1 => HttpMethod::Get,
        ("GET", "/api/v1/key")
            if upstream.host == "openrouter.ai" && upstream.port == 443 && restrictions.rules.len() == 1 =>
        {
            HttpMethod::Get
        }
        _ => return false,
    };
    restrictions.rules.iter().any(|rule| {
        rule.host.as_option() == Some(upstream)
            && rule.path_prefix == path
            && matches!(rule.methods.as_slice(), [method] if method.as_known() == Some(expected))
    })
}

pub(crate) fn validate_file_import_rules(
    binding: &ProxyBinding,
    restrictions: &HttpRequestRestrictions,
) -> Result<(), TransportError> {
    validate_restrictions(std::slice::from_ref(restrictions))?;
    for rule in &restrictions.rules {
        if rule.host.as_option() != binding.upstream.as_option()
            || !matches!(rule.methods.as_slice(), [method] if method.as_known() == Some(HttpMethod::Get))
        {
            return Err(TransportError::InvalidRestrictions);
        }
    }
    Ok(())
}

pub(crate) fn validate_destination<'a>(
    profile: &'a ProxyProfile,
    binding: &ProxyBinding,
) -> Result<&'a ApiDestination, TransportError> {
    let destination_id = binding
        .api_destination_id
        .as_option()
        .filter(|id| !id.value.is_empty())
        .ok_or(TransportError::DestinationNotAdmitted)?;
    let upstream = binding
        .upstream
        .as_option()
        .ok_or(TransportError::DestinationNotAdmitted)?;
    let mut matches = profile
        .api_destinations
        .iter()
        .filter(|destination| destination.id.as_option() == Some(destination_id));
    let destination = matches.next().ok_or(TransportError::DestinationNotAdmitted)?;
    if matches.next().is_some() || destination.upstream.as_option() != Some(upstream) {
        return Err(TransportError::DestinationNotAdmitted);
    }
    match (destination.authentication.as_ref(), binding.credential_role.as_option()) {
        (Some(ApiDestinationAuthentication::CredentialRole(candidate)), Some(role))
            if !role.value.is_empty() && candidate.as_ref() == role =>
        {
            Ok(destination)
        }
        (Some(ApiDestinationAuthentication::Anonymous(_)), None) => {
            let rules = destination
                .file_import_rules
                .as_option()
                .ok_or(TransportError::RestrictionDenied)?;
            validate_file_import_rules(binding, rules)?;
            Ok(destination)
        }
        _ => Err(TransportError::DestinationNotAdmitted),
    }
}

pub(crate) fn enforce_restrictions(
    restrictions: &[HttpRequestRestrictions],
    method: &str,
    upstream: &EgressHost,
    path: &str,
) -> Result<(), TransportError> {
    for set in restrictions {
        if set.rules.is_empty() {
            return Err(TransportError::InvalidRestrictions);
        }
        let mut admitted = false;
        for rule in &set.rules {
            validate_rule(rule)?;
            if rule_matches(rule, method, upstream, path) {
                admitted = true;
            }
        }
        if !admitted {
            return Err(TransportError::RestrictionDenied);
        }
    }
    Ok(())
}

pub(crate) fn validate_restrictions(restrictions: &[HttpRequestRestrictions]) -> Result<(), TransportError> {
    for set in restrictions {
        if set.rules.is_empty() {
            return Err(TransportError::InvalidRestrictions);
        }
        for rule in &set.rules {
            validate_rule(rule)?;
        }
    }
    Ok(())
}

fn validate_rule(
    rule: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::HttpRequestRule,
) -> Result<(), TransportError> {
    let host = rule.host.as_option().ok_or(TransportError::InvalidRestrictions)?;
    if host.port == 0 || host.port > u32::from(u16::MAX) || host.host.is_empty() {
        return Err(TransportError::InvalidRestrictions);
    }
    if host.host.parse::<IpAddr>().is_err() {
        validate_dns_name(&host.host)?;
    }
    if rule.methods.is_empty() {
        return Err(TransportError::InvalidRestrictions);
    }
    for method in &rule.methods {
        if method
            .as_known()
            .is_none_or(|method| method == HttpMethod::HTTP_METHOD_UNSPECIFIED)
        {
            return Err(TransportError::InvalidRestrictions);
        }
    }
    validate_path_prefix(&rule.path_prefix)
}

fn validate_path_prefix(prefix: &str) -> Result<(), TransportError> {
    if !prefix.starts_with('/') || prefix.contains('?') || prefix.contains('#') {
        return Err(TransportError::InvalidRestrictions);
    }
    validate_path(prefix).map_err(|_| TransportError::InvalidRestrictions)
}

fn rule_matches(
    rule: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::HttpRequestRule,
    method: &str,
    upstream: &EgressHost,
    path: &str,
) -> bool {
    if rule.host.as_option() != Some(upstream) {
        return false;
    }
    let method_matches = rule.methods.iter().any(|candidate| {
        candidate
            .as_known()
            .is_some_and(|candidate| candidate == method_enum(method))
    });
    method_matches && path_has_prefix(path, &rule.path_prefix)
}

fn method_enum(method: &str) -> HttpMethod {
    match method {
        "GET" => HttpMethod::HTTP_METHOD_GET,
        "HEAD" => HttpMethod::HTTP_METHOD_HEAD,
        "POST" => HttpMethod::HTTP_METHOD_POST,
        "PUT" => HttpMethod::HTTP_METHOD_PUT,
        "PATCH" => HttpMethod::HTTP_METHOD_PATCH,
        "DELETE" => HttpMethod::HTTP_METHOD_DELETE,
        "OPTIONS" => HttpMethod::HTTP_METHOD_OPTIONS,
        _ => HttpMethod::HTTP_METHOD_UNSPECIFIED,
    }
}

fn path_has_prefix(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    let Some(rest) = path.strip_prefix(prefix) else {
        return false;
    };
    prefix.ends_with('/') || rest.starts_with('/')
}

fn validate_path(path: &str) -> Result<(), TransportError> {
    if !path.starts_with('/') || path.contains("//") || path.contains('\\') {
        return Err(TransportError::InvalidTarget);
    }
    if path.split('/').any(|segment| segment == "." || segment == "..") {
        return Err(TransportError::InvalidTarget);
    }
    validate_uri_bytes(path, false)
}

fn validate_query(query: &str) -> Result<(), TransportError> {
    validate_uri_bytes(query, true)
}

fn validate_uri_bytes(value: &str, query: bool) -> Result<(), TransportError> {
    let bytes = value.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        let byte = bytes[offset];
        if byte == b'%' {
            let high = hex_value(bytes.get(offset + 1).copied()).ok_or(TransportError::InvalidTarget)?;
            let low = hex_value(bytes.get(offset + 2).copied()).ok_or(TransportError::InvalidTarget)?;
            let decoded = (high << 4) | low;
            if (!query && matches!(decoded, b'/' | b'\\' | b'.')) || matches!(decoded, 0x00..=0x1f | 0x7f) {
                return Err(TransportError::InvalidTarget);
            }
            offset += 3;
            continue;
        }
        let allowed = if query {
            is_pchar(byte) || byte == b'/' || byte == b'?'
        } else {
            is_pchar(byte) || byte == b'/'
        };
        if !allowed {
            return Err(TransportError::InvalidTarget);
        }
        offset += 1;
    }
    Ok(())
}

const fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

const fn is_sub_delim(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
    )
}

const fn is_pchar(byte: u8) -> bool {
    is_unreserved(byte) || is_sub_delim(byte) || matches!(byte, b':' | b'@')
}

const fn hex_value(byte: Option<u8>) -> Option<u8> {
    match byte {
        Some(value @ b'0'..=b'9') => Some(value - b'0'),
        Some(value @ b'a'..=b'f') => Some(value - b'a' + 10),
        Some(value @ b'A'..=b'F') => Some(value - b'A' + 10),
        _ => None,
    }
}

fn validate_dns_name(host: &str) -> Result<(), TransportError> {
    if host.is_empty()
        || host.len() > MAX_DNS_NAME_BYTES
        || !host.is_ascii()
        || host != host.to_ascii_lowercase()
        || host.ends_with('.')
    {
        return Err(TransportError::InvalidDestination);
    }
    let mut labels = host.split('.');
    let mut label_count = 0;
    let mut last = "";
    for label in labels.by_ref() {
        label_count += 1;
        if label.is_empty()
            || label.len() > MAX_DNS_LABEL_BYTES
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(TransportError::InvalidDestination);
        }
        last = label;
    }
    if label_count == 0 || last.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(TransportError::InvalidDestination);
    }
    Ok(())
}

pub(crate) fn is_field_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

pub(crate) fn is_valid_field_value(value: &[u8]) -> bool {
    value
        .iter()
        .all(|byte| *byte == b'\t' || (*byte >= 0x20 && *byte != 0x7f))
}

fn is_decimal(value: &[u8]) -> bool {
    !value.is_empty() && value.iter().all(u8::is_ascii_digit)
}

const fn is_bodyless(status: u16, head: bool) -> bool {
    head || matches!(status, 204 | 205 | 304)
}

fn header_section_len<'a>(headers: impl Iterator<Item = (&'a str, &'a [u8])>) -> usize {
    headers
        .map(|(name, value)| name.len() + 2 + value.len() + 2)
        .sum::<usize>()
        + 2
}

fn contains_secret(haystack: &[u8], secrets: &[&[u8]]) -> bool {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .any(|secret| haystack.windows(secret.len()).any(|window| window == *secret))
}

fn classify_send_error(error: reqwest::Error) -> TransportError {
    if error.is_timeout() {
        TransportError::ResponseTimeout
    } else if error.is_connect() || error.is_builder() {
        TransportError::Connect
    } else {
        TransportError::Send
    }
}

fn classify_response_error(error: reqwest::Error) -> TransportError {
    if error.is_timeout() {
        TransportError::ResponseTimeout
    } else {
        TransportError::ResponseIncomplete
    }
}

struct PolicyResolver {
    policy: EgressPolicy,
}

impl Resolve for PolicyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let policy = self.policy;
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0))
                .await
                .map_err(|_| Box::new(TransportError::Resolve) as Box<dyn std::error::Error + Send + Sync>)?;
            let addresses: Vec<SocketAddr> = addresses.collect();
            if addresses.is_empty() {
                return Err(Box::new(TransportError::Resolve) as Box<dyn std::error::Error + Send + Sync>);
            }
            if addresses.iter().any(|address| !policy.permits_address(address.ip())) {
                return Err(Box::new(TransportError::EgressRefused) as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Whether `address` is public, using the same policy as the reviewed
/// provider fetchers. IPv4-mapped and IPv4-compatible IPv6 forms are
/// classified by the address they carry.
#[must_use]
pub fn is_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_ipv4(address),
        IpAddr::V6(address) => is_public_ipv6(address),
    }
}

fn is_public_ipv4(address: Ipv4Addr) -> bool {
    const BLOCKED: [(Ipv4Addr, u32); 15] = [
        (Ipv4Addr::new(0, 0, 0, 0), 8),
        (Ipv4Addr::new(10, 0, 0, 0), 8),
        (Ipv4Addr::new(100, 64, 0, 0), 10),
        (Ipv4Addr::new(127, 0, 0, 0), 8),
        (Ipv4Addr::new(169, 254, 0, 0), 16),
        (Ipv4Addr::new(172, 16, 0, 0), 12),
        (Ipv4Addr::new(192, 0, 0, 0), 24),
        (Ipv4Addr::new(192, 0, 2, 0), 24),
        (Ipv4Addr::new(192, 88, 99, 0), 24),
        (Ipv4Addr::new(192, 168, 0, 0), 16),
        (Ipv4Addr::new(198, 18, 0, 0), 15),
        (Ipv4Addr::new(198, 51, 100, 0), 24),
        (Ipv4Addr::new(203, 0, 113, 0), 24),
        (Ipv4Addr::new(224, 0, 0, 0), 4),
        (Ipv4Addr::new(240, 0, 0, 0), 4),
    ];
    !BLOCKED
        .iter()
        .any(|(prefix, bits)| ipv4_in_cidr(address, *prefix, *bits))
}

fn ipv4_in_cidr(address: Ipv4Addr, prefix: Ipv4Addr, bits: u32) -> bool {
    let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
    (address.to_bits() & mask) == (prefix.to_bits() & mask)
}

fn is_public_ipv6(address: Ipv6Addr) -> bool {
    let bytes = address.octets();
    let global_unicast = bytes[0] & 0xe0 == 0x20;
    if let Some(ip4) = embedded_ipv4(address) {
        return is_public_ipv4(ip4) && global_unicast;
    }
    if !global_unicast {
        return false;
    }
    if bytes[0] == 0x20 && bytes[1] == 0x01 && bytes[2] & 0xfe == 0x00 {
        return false;
    }
    if bytes[0] == 0x20 && bytes[1] == 0x01 && bytes[2] == 0x0d && bytes[3] == 0xb8 {
        return false;
    }
    if bytes[0] == 0x20 && bytes[1] == 0x02 {
        return false;
    }
    if bytes[0] == 0x3f && bytes[1] & 0xf0 == 0xf0 {
        return false;
    }
    true
}

fn embedded_ipv4(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let bytes = address.octets();
    let is_mapped = bytes[..10].iter().all(|byte| *byte == 0) && bytes[10] == 0xff && bytes[11] == 0xff;
    let is_compatible = bytes[..12].iter().all(|byte| *byte == 0);
    (is_mapped || is_compatible).then(|| Ipv4Addr::new(bytes[12], bytes[13], bytes[14], bytes[15]))
}

#[cfg(test)]
mod tests;

mod constants;
mod model_sse;
mod native_responses;
pub use constants::ABSOLUTE_CONNECT_TIMEOUT;
pub use constants::ABSOLUTE_MAX_HEADER_FIELDS;
pub use constants::ABSOLUTE_MAX_HEADER_SECTION;
pub use constants::ABSOLUTE_MAX_IN_FLIGHT_PER_GRANT;
pub use constants::ABSOLUTE_MAX_REQUEST_CONTENT;
pub use constants::ABSOLUTE_MAX_REQUEST_TARGET;
pub use constants::ABSOLUTE_MAX_RESPONSE_CONTENT;
pub use constants::ABSOLUTE_TOTAL_DEADLINE;
pub use constants::DEFAULT_CONNECT_TIMEOUT;
pub use constants::DEFAULT_MAX_HEADER_FIELDS;
pub use constants::DEFAULT_MAX_HEADER_SECTION;
pub use constants::DEFAULT_MAX_IN_FLIGHT_PER_GRANT;
pub use constants::DEFAULT_MAX_REQUEST_CONTENT;
pub use constants::DEFAULT_MAX_REQUEST_TARGET;
pub use constants::DEFAULT_MAX_RESPONSE_CONTENT;
pub use constants::DEFAULT_TOTAL_DEADLINE;
use constants::MAX_DNS_LABEL_BYTES;
use constants::MAX_DNS_NAME_BYTES;
pub(super) use constants::MAX_MODEL_STREAM_DEADLINE;
pub use constants::MAX_NATIVE_RESPONSES_ERROR_BYTES;
pub(crate) use constants::RELAY_PATH_PREFIX;
pub use native_responses::is_native_responses_content_type;
