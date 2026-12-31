#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use trogon_decider::Terminal as _;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use ed25519_dalek::{Signer as _, SigningKey};
use nkeys::XKey;
use sha2::{Digest as _, Sha256};
use trogon_aauth_verify::{TimeSource, jwk_thumbprint};
use trogon_decider_runtime::InMemoryStore;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence as AccessExpiryEvidence;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, ApiDestinationId, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef,
    ConnectionRateLimitSource, ConnectionUseResult, CredentialRoleName, Digest, HttpTransportProfile,
    ProjectResourceParent, ProxyBinding, ProxyBindingId, ProxyBindingRef,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::access::v1alpha1::ConnectionProxyFailure;
use trogonai_connections_proto::access::v1alpha1::ProxyRequestContext;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionId, AcquisitionPurpose, AcquisitionRef,
    ConnectorCredentialUse, CredentialReply, SealedCredentialReply, acquisition_purpose, connector_credential_use,
    credential_reply,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::*;
use crate::acquisition::{AcquisitionOutcome, BrokerServiceXkey, ExecutorXkey, RequestDigest, VerifiedCredential};
use crate::execution::http_admission::StaticHttpGrantResolver;
use crate::execution::http_admission::{HttpGrantError, HttpGrantResolver, ResolvedHttpGrant};
use crate::execution::journaled_http::PinnedHttpRequest;
use crate::execution::{
    AcceptanceAcknowledgement, AcquisitionPort, AttestedConfirmationKey, BrokerOnlyAcquisition, HttpEffectPort,
    HttpEffectResponse, HttpInvocationRevalidator, JournaledHttpExecutor, RevalidatedAuthority, RevalidationRequest,
    SendAuthorization, TransportLimits,
};
use crate::journal::{DeciderJournal, RelayInvocationKey, RelayInvocationOutcome, RelayPhase};

const RELAY_ORIGIN: &str = "https://relay.example.invalid";
const TENANT: &str = "fixture-tenant";

struct FixedClock(i64);

impl TimeSource for FixedClock {
    fn now(&self) -> i64 {
        self.0
    }
}

fn fixture() -> serde_json::Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/connector-relay-signatures-v1.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn vector<'a>(artifact: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    artifact["vectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|vector| vector["name"].as_str() == Some(name))
        .unwrap()
}

fn grant_ref(artifact: &serde_json::Value) -> ConnectionGrantRef {
    let attested = &artifact["attested_binding"];
    ConnectionGrantRef {
        grant_id: ConnectionGrantId {
            value: attested["grant_id"].as_str().unwrap().to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: attested["grant_project"].as_str().unwrap().to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn admitted_binding(artifact: &serde_json::Value) -> AdmittedHttpBinding {
    let attested = &artifact["attested_binding"];
    let binding = ProxyBinding {
        binding_id: ProxyBindingId {
            value: attested["binding_id"].as_str().unwrap().to_owned(),
        }
        .into(),
        relay_origin: RELAY_ORIGIN.to_owned(),
        upstream: EgressHost {
            host: "api.linear.app".to_owned(),
            port: 443,
        }
        .into(),
        credential_role: CredentialRoleName {
            value: "access".to_owned(),
        }
        .into(),
        api_destination_id: ApiDestinationId {
            value: "api".to_owned(),
        }
        .into(),
        transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
    };
    AdmittedHttpBinding::new(binding, grant_ref(artifact), 1).unwrap()
}

fn admission(
    artifact: &serde_json::Value,
    vector: &serde_json::Value,
    journal: DeciderJournal<InMemoryStore>,
    binding: AdmittedHttpBinding,
) -> HttpAdmission<DeciderJournal<InMemoryStore>, StaticHttpGrantResolver> {
    let key = AttestedConfirmationKey::from_public_jwk(&artifact["public_jwk"]).unwrap();
    let thumbprint = Digest {
        algorithm: "sha256".to_owned(),
        value: URL_SAFE_NO_PAD.decode(key.key_id()).unwrap(),
    };
    HttpAdmission::new(
        journal,
        TENANT,
        binding,
        key,
        &thumbprint,
        vector["grant_expires_at"].as_i64().unwrap(),
    )
    .unwrap()
    .with_clock(Arc::new(FixedClock(vector["verify_at"].as_i64().unwrap())))
}

fn parsed_request(_artifact: &serde_json::Value, vector: &serde_json::Value) -> ParsedIngressRequest {
    let request = &vector["request"];
    let target_uri = request["target_uri"].as_str().unwrap();
    let path = target_uri.strip_prefix(RELAY_ORIGIN).unwrap();
    let body = STANDARD.decode(request["body_base64"].as_str().unwrap()).unwrap();
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: relay.example.invalid\r\n",
        request["method"].as_str().unwrap(),
        path
    );
    for header in request["headers"].as_array().unwrap() {
        head.push_str(&format!(
            "{}: {}\r\n",
            header[0].as_str().unwrap(),
            header[1].as_str().unwrap()
        ));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let endpoint = TrustedHttpsEndpoint::from_terminated_tls(TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap());
    let limits = IngressLimits::default();
    FiniteHttp1Parser::new(&endpoint, &limits)
        .parse(RawHttpRequest::new(head.as_bytes(), &body))
        .unwrap()
}

fn granted_use(artifact: &serde_json::Value) -> GrantedUse {
    GrantedUse {
        session_id: SessionId {
            value: "session-1".to_owned(),
        }
        .into(),
        execution_attempt_id: "attempt-1".to_owned(),
        plan_digest: Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }
        .into(),
        grant_ref: grant_ref(artifact).into(),
    }
}

fn http_use(artifact: &serde_json::Value) -> ConnectorCredentialUse {
    ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
            ProxyBindingRef {
                grant_ref: grant_ref(artifact).into(),
                binding_id: ProxyBindingId {
                    value: artifact["attested_binding"]["binding_id"].as_str().unwrap().to_owned(),
                }
                .into(),
            },
        ))),
    }
}

fn authoritative_admission(artifact: &serde_json::Value) -> AuthoritativeAdmission {
    AuthoritativeAdmission::new(
        granted_use(artifact),
        http_use(artifact),
        AuditCorrelationId {
            value: "fixture-correlation".to_owned(),
        },
        AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        },
    )
}

fn credential() -> VerifiedCredential {
    let broker = XKey::new();
    let executor = ExecutorXkey::generate();
    let recipient = XKey::from_public_key(&executor.public_key()).unwrap();
    let acquisition_ref = AcquisitionRef {
        tenant_id: NodeId {
            value: TENANT.to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: "fixture-session-project".to_owned(),
            }
            .into(),
        }
        .into(),
        acquisition_id: AcquisitionId { sha256: vec![7; 32] }.into(),
    };
    let digest = RequestDigest::of(b"pinned request");
    let reply = CredentialReply {
        acquisition_ref: acquisition_ref.clone().into(),
        request_digest: digest.as_digest().clone().into(),
        access_metadata: AcquiredAccessMetadata {
            credential_generation: 1,
            provider_expiry: AccessExpiry {
                evidence: Some(AccessExpiryEvidence::Unknown(Box::default())),
            }
            .into(),
            valid_until: Timestamp {
                seconds: 4_000_000_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
        }
        .into(),
        credential: Some(credential_reply::Credential::AccessCredential(b"test-token".to_vec())),
    };
    let sealed = broker.seal(&reply.encode_to_vec(), &recipient).unwrap();
    VerifiedCredential::open(
        &SealedCredentialReply {
            xkey_sealed_reply: sealed,
        },
        &digest,
        &acquisition_ref,
        &executor,
        &BrokerServiceXkey::from_public_key(&broker.public_key()).unwrap(),
        SystemTime::now(),
    )
    .unwrap()
}

#[derive(Debug, thiserror::Error)]
#[error("fake acquisition failure")]
struct FakeError;

struct FakeAcquisition {
    credential: Mutex<Option<VerifiedCredential>>,
    reusable: bool,
    calls: AtomicUsize,
}

impl FakeAcquisition {
    fn new() -> Self {
        Self {
            credential: Mutex::new(Some(credential())),
            reusable: false,
            calls: AtomicUsize::new(0),
        }
    }

    fn reusable() -> Self {
        Self {
            reusable: true,
            ..Self::new()
        }
    }
}

impl AcquisitionPort for FakeAcquisition {
    type Error = FakeError;

    async fn acquire(&self, _request: AcquireCredentialRequest) -> Result<AcquisitionOutcome, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut slot = self.credential.lock().unwrap();
        let next = match slot.take() {
            Some(credential) => Some(credential),
            None if self.reusable => Some(credential()),
            None => None,
        };
        next.map(AcquisitionOutcome::Credential).ok_or(FakeError)
    }
}

struct FakeRevalidator;

impl HttpInvocationRevalidator for FakeRevalidator {
    type Error = FakeError;

    async fn revalidate(&self, _request: RevalidationRequest) -> Result<RevalidatedAuthority, Self::Error> {
        Ok(RevalidatedAuthority::new(1))
    }
}

#[derive(Clone, Copy)]
enum EffectMode {
    Complete,
    Pending,
    RejectInput,
    RejectResponse(HttpResponseRejection),
    Fail,
}

struct FakeEffect {
    mode: EffectMode,
    calls: AtomicUsize,
}

impl FakeEffect {
    fn new(mode: EffectMode) -> Self {
        Self {
            mode,
            calls: AtomicUsize::new(0),
        }
    }
}

impl<'request> HttpEffectPort<HttpAdmissionRequest<'request>> for FakeEffect {
    type Error = FakeError;

    fn validate_request(
        &self,
        _binding: &AdmittedHttpBinding,
        _request: &HttpAdmissionRequest<'request>,
    ) -> Result<(), Self::Error> {
        if matches!(self.mode, EffectMode::RejectInput) {
            Err(FakeError)
        } else {
            Ok(())
        }
    }

    fn response_rejection(&self, _error: &Self::Error) -> Option<HttpResponseRejection> {
        match self.mode {
            EffectMode::RejectResponse(rejection) => Some(rejection),
            _ => None,
        }
    }

    async fn send(
        &self,
        _request: PinnedHttpRequest<HttpAdmissionRequest<'request>>,
        _authorization: SendAuthorization,
    ) -> Result<HttpEffectResponse, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.mode {
            EffectMode::Pending => std::future::pending().await,
            EffectMode::Complete => Ok(HttpEffectResponse::from_provider(
                201,
                vec![
                    ("content-type".to_owned(), b"application/json".to_vec()),
                    ("trogon-connection-response".to_owned(), b"upstream".to_vec()),
                ],
                b"upstream-body".to_vec(),
            )),
            _ => Err(FakeError),
        }
    }
}

struct FakeAuthority {
    admission: Option<AuthoritativeAdmission>,
    admission_error: Option<IngressAdmissionError>,
    acceptance_error: Option<IngressAdmissionError>,
    admissions: AtomicUsize,
    acceptances: AtomicUsize,
}

impl FakeAuthority {
    fn new(admission: AuthoritativeAdmission) -> Self {
        Self {
            admission: Some(admission),
            admission_error: None,
            acceptance_error: None,
            admissions: AtomicUsize::new(0),
            acceptances: AtomicUsize::new(0),
        }
    }

    fn failing_admission(error: IngressAdmissionError) -> Self {
        Self {
            admission: None,
            admission_error: Some(error),
            acceptance_error: None,
            admissions: AtomicUsize::new(0),
            acceptances: AtomicUsize::new(0),
        }
    }

    fn failing_acceptance(admission: AuthoritativeAdmission, error: IngressAdmissionError) -> Self {
        Self {
            admission: Some(admission),
            admission_error: None,
            acceptance_error: Some(error),
            admissions: AtomicUsize::new(0),
            acceptances: AtomicUsize::new(0),
        }
    }
}

impl IngressAdmissionPort for FakeAuthority {
    async fn admit(
        &self,
        context: IngressAdmissionContext<'_>,
    ) -> Result<AuthoritativeAdmission, IngressAdmissionError> {
        self.admissions.fetch_add(1, Ordering::SeqCst);
        assert_eq!(context.tenant(), TENANT);
        assert_eq!(context.owner_fence(), 7);
        assert_eq!(context.binding().binding_id().value, "fixture-binding");
        assert_eq!(context.invocation_id().value, "fixture-invocation");
        assert!(context.binding_ref().grant_ref.is_set());
        if let Some(error) = &self.admission_error {
            return Err(error.clone());
        }
        self.admission.clone().ok_or(IngressAdmissionError::Internal)
    }

    async fn record_acceptance(
        &self,
        context: IngressAdmissionContext<'_>,
        admission: &AuthoritativeAdmission,
    ) -> Result<AcceptanceAcknowledgement, IngressAdmissionError> {
        self.acceptances.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = &self.acceptance_error {
            return Err(error.clone());
        }
        AcceptanceAcknowledgement::from_durable_ack(
            "connection-proxy-audit-v1/acceptance",
            "connection-audit",
            1,
            context.invocation_id().clone(),
            admission.correlation_id().clone(),
        )
        .map_err(|_| IngressAdmissionError::Internal)
    }
}

fn ingress_with(
    artifact: &serde_json::Value,
    vector: &serde_json::Value,
    effect: FakeEffect,
    authority: FakeAuthority,
    budget: Arc<IngressBudget>,
) -> HttpIngress<
    DeciderJournal<InMemoryStore>,
    FakeAcquisition,
    FakeRevalidator,
    FakeEffect,
    FakeAuthority,
    StaticHttpGrantResolver,
> {
    let binding = admitted_binding(artifact);
    let journal = DeciderJournal::new(InMemoryStore::new());
    let admission = admission(artifact, vector, journal.clone(), binding.clone());
    let executor = JournaledHttpExecutor::new(
        journal,
        BrokerOnlyAcquisition::new(FakeAcquisition::new()),
        FakeRevalidator,
        effect,
        binding,
        TENANT,
    )
    .unwrap();
    let endpoint = TrustedHttpsEndpoint::from_terminated_tls(TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap());
    let config = HttpIngressConfig::new(endpoint, budget.clone(), IngressLimits::default()).unwrap();
    assert_eq!(config.endpoint().origin().as_str(), RELAY_ORIGIN);
    assert!(Arc::ptr_eq(config.budget(), &budget));
    assert_eq!(
        config.limits().max_request_content(),
        TransportLimits::platform().max_request_content
    );
    HttpIngress::new(admission, executor, authority, config).unwrap()
}

fn decode_failure(response: &IngressResponse) -> ConnectionProxyFailure {
    let (_, headers, body) = response.clone().into_parts();
    assert!(body.is_empty());
    let encoded = headers
        .iter()
        .find(|(name, _)| name == "trogon-connection-failure")
        .map(|(_, value)| value.clone())
        .unwrap();
    let bytes = URL_SAFE_NO_PAD.decode(encoded).unwrap();
    ConnectionProxyFailure::decode_from_slice(&bytes).unwrap()
}

fn parse_with_limits(head: &[u8], body: &[u8], limits: &IngressLimits) -> Result<ParsedIngressRequest, IngressError> {
    let endpoint = TrustedHttpsEndpoint::from_terminated_tls(TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap());
    FiniteHttp1Parser::new(&endpoint, limits).parse(RawHttpRequest::new(head, body))
}

fn request_head(method: &str, target: &str, headers: &[&str]) -> Vec<u8> {
    let mut head = format!("{method} {target} HTTP/1.1\r\n").into_bytes();
    for header in headers {
        head.extend_from_slice(header.as_bytes());
        head.extend_from_slice(b"\r\n");
    }
    head.extend_from_slice(b"\r\n");
    head
}

fn tight_limits() -> IngressLimits {
    IngressLimits::new(
        TransportLimits {
            max_request_content: 8,
            max_request_header_section: 64,
            max_header_fields: 4,
            max_request_target: 32,
            ..TransportLimits::platform()
        },
        4,
    )
    .unwrap()
}

#[test]
fn trusted_origin_requires_exact_https_authority() {
    let origin = TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap();
    assert_eq!(origin.as_str(), RELAY_ORIGIN);
    assert!(origin.matches_authority("relay.example.invalid"));
    assert!(origin.matches_authority("RELAY.EXAMPLE.INVALID:443"));
    assert!(!origin.matches_authority("relay.example.invalid:444"));
    assert!(!origin.matches_authority("other.example.invalid"));
    assert!(!origin.matches_authority("relay.example.invalid."));
    assert!(TrustedHttpsOrigin::parse("http://relay.example.invalid").is_err());
    assert!(TrustedHttpsOrigin::parse("https://relay.example.invalid/").is_err());
    assert!(TrustedHttpsOrigin::parse("https://user@relay.example.invalid").is_err());
    assert!(TrustedHttpsOrigin::parse("https://relay.example.invalid/path").is_err());
}

#[test]
fn content_length_request_is_parsed_exactly() {
    let head = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &[
            "Host: relay.example.invalid",
            "Content-Type: application/json",
            "Content-Length: 2",
        ],
    );
    let parsed = parse_with_limits(&head, b"{}", &IngressLimits::default()).unwrap();
    assert_eq!(parsed.method(), "POST");
    assert_eq!(
        parsed.target_uri(),
        "https://relay.example.invalid/v1/connection-proxy/issues"
    );
    assert_eq!(parsed.body(), b"{}");
    assert_eq!(
        parsed.headers(),
        &[("content-type".to_owned(), "application/json".to_owned())]
    );
    assert!(parsed.header_section_bytes() > 0);
}

#[test]
fn chunked_request_is_decoded_without_extensions() {
    let head = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "Transfer-Encoding: chunked"],
    );
    let parsed = parse_with_limits(
        &head,
        b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n",
        &IngressLimits::default(),
    )
    .unwrap();
    assert_eq!(parsed.body(), b"Wikipedia");
}

#[test]
fn framing_evidence_is_exposed_before_body_read() {
    let endpoint = TrustedHttpsEndpoint::from_terminated_tls(TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap());
    let limits = IngressLimits::default();
    let parser = FiniteHttp1Parser::new(&endpoint, &limits);
    let head = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "Content-Length: 5"],
    );
    let parsed: ParsedHead = parser.parse_head(&head).unwrap();
    assert_eq!(parsed.method(), "POST");
    assert_eq!(
        parsed.target_uri(),
        "https://relay.example.invalid/v1/connection-proxy/issues"
    );
    assert!(parsed.headers().is_empty());
    assert!(parsed.header_section_bytes() > 0);
    assert_eq!(parsed.body_framing(), BodyFraming::ContentLength(5));
}

#[test]
fn duplicate_and_conflicting_framing_is_refused() {
    let duplicate = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "Content-Length: 1", "Content-Length: 1"],
    );
    assert_eq!(
        parse_with_limits(&duplicate, b"x", &IngressLimits::default()).unwrap_err(),
        IngressError::DuplicateHeader
    );

    let conflicting = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &[
            "Host: relay.example.invalid",
            "Content-Length: 1",
            "Transfer-Encoding: chunked",
        ],
    );
    assert_eq!(
        parse_with_limits(&conflicting, b"0\r\n\r\n", &IngressLimits::default()).unwrap_err(),
        IngressError::InvalidFraming
    );
}

#[test]
fn chunk_extensions_trailers_and_extra_bytes_are_refused() {
    let head = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "Transfer-Encoding: chunked"],
    );
    assert_eq!(
        parse_with_limits(&head, b"4;foo=bar\r\nWiki\r\n0\r\n\r\n", &IngressLimits::default()).unwrap_err(),
        IngressError::ChunkedBody
    );
    assert_eq!(
        parse_with_limits(&head, b"0\r\nX-Trailer: value\r\n\r\n", &IngressLimits::default()).unwrap_err(),
        IngressError::ChunkedBody
    );
    assert_eq!(
        parse_with_limits(&head, b"0\r\n\r\nextra", &IngressLimits::default()).unwrap_err(),
        IngressError::TrailingBytes
    );
}

#[test]
fn header_and_target_bounds_are_enforced() {
    let limits = tight_limits();
    let too_many = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "A: 1", "B: 2", "C: 3", "D: 4"],
    );
    assert_eq!(
        parse_with_limits(&too_many, b"", &limits).unwrap_err(),
        IngressError::TooManyHeaders
    );

    let large_section = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &[
            "Host: relay.example.invalid",
            "X-Long: 0123456789012345678901234567890123456789",
        ],
    );
    assert_eq!(
        parse_with_limits(&large_section, b"", &limits).unwrap_err(),
        IngressError::HeadersTooLarge
    );

    let long_target = request_head(
        "POST",
        "/v1/connection-proxy/this-target-is-longer-than-thirty-two-bytes",
        &["Host: relay.example.invalid"],
    );
    assert_eq!(
        parse_with_limits(&long_target, b"", &limits).unwrap_err(),
        IngressError::RequestTargetTooLarge
    );

    let large_body = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "Content-Length: 9"],
    );
    assert_eq!(
        parse_with_limits(&large_body, b"123456789", &limits).unwrap_err(),
        IngressError::ContentTooLarge
    );
}

#[test]
fn get_head_and_unsupported_representations_are_refused() {
    let get = request_head(
        "GET",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "Content-Length: 1"],
    );
    assert_eq!(
        parse_with_limits(&get, b"x", &IngressLimits::default()).unwrap_err(),
        IngressError::BodyNotAllowed
    );

    let encoded = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "Content-Encoding: gzip"],
    );
    assert_eq!(
        parse_with_limits(&encoded, b"", &IngressLimits::default()).unwrap_err(),
        IngressError::ContentCoding
    );

    let range = request_head(
        "GET",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "Range: bytes=0-1"],
    );
    assert_eq!(
        parse_with_limits(&range, b"", &IngressLimits::default()).unwrap_err(),
        IngressError::UnsupportedHeader
    );
}

#[test]
fn host_and_http_version_must_match_the_trusted_origin() {
    let missing_host = request_head("POST", "/v1/connection-proxy/issues", &[]);
    assert_eq!(
        parse_with_limits(&missing_host, b"", &IngressLimits::default()).unwrap_err(),
        IngressError::MissingHost
    );

    let wrong_host = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &["Host: attacker.example.invalid"],
    );
    assert_eq!(
        parse_with_limits(&wrong_host, b"", &IngressLimits::default()).unwrap_err(),
        IngressError::HostMismatch
    );

    let http10 = b"POST /v1/connection-proxy/issues HTTP/1.0\r\nHost: relay.example.invalid\r\n\r\n";
    assert_eq!(
        parse_with_limits(http10, b"", &IngressLimits::default()).unwrap_err(),
        IngressError::InvalidHead
    );

    let lf_only = b"POST /v1/connection-proxy/issues HTTP/1.1\nHost: relay.example.invalid\n\n";
    assert_eq!(
        parse_with_limits(lf_only, b"", &IngressLimits::default()).unwrap_err(),
        IngressError::InvalidHead
    );
}

#[test]
fn body_length_mismatch_and_trailing_bytes_are_refused() {
    let head = request_head(
        "POST",
        "/v1/connection-proxy/issues",
        &["Host: relay.example.invalid", "Content-Length: 2"],
    );
    assert_eq!(
        parse_with_limits(&head, b"x", &IngressLimits::default()).unwrap_err(),
        IngressError::BodyFraming
    );

    let empty = request_head("POST", "/v1/connection-proxy/issues", &["Host: relay.example.invalid"]);
    assert_eq!(
        parse_with_limits(&empty, b"x", &IngressLimits::default()).unwrap_err(),
        IngressError::TrailingBytes
    );
}

#[test]
fn chunked_decoder_is_incremental() {
    let mut decoder = ChunkedBodyDecoder::new(b"Wikipedia".len());
    let bytes = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
    let mut consumed = 0;
    let mut complete = false;
    for byte in bytes {
        let (progress, used) = decoder.push(std::slice::from_ref(byte)).unwrap();
        consumed += used;
        if progress == ChunkedProgress::Complete {
            complete = true;
            break;
        }
    }
    assert!(complete);
    assert_eq!(consumed, bytes.len());
    assert_eq!(decoder.finish().unwrap(), b"Wikipedia");
}

#[test]
fn ingress_budget_is_non_blocking_and_per_grant() {
    let budget = Arc::new(IngressBudget::new(1).unwrap());
    let first = budget.try_acquire("grant-a", 4).unwrap();
    assert!(budget.try_acquire("grant-a", 4).is_err());
    assert!(budget.try_acquire("grant-b", 4).is_err());
    drop(first);
    assert!(budget.try_acquire("grant-b", 4).is_ok());
}

#[test]
fn shared_deadline_narrows_to_the_earliest_instant() {
    let mut deadline = IngressDeadline::start(Duration::from_secs(30));
    let earlier = Instant::now() + Duration::from_millis(50);
    deadline.narrow_to(earlier);
    assert!(deadline.remaining().unwrap() <= Duration::from_millis(50));
    deadline.narrow_to(Instant::now() + Duration::from_secs(10));
    assert!(deadline.remaining().unwrap() <= Duration::from_millis(50));
}

#[tokio::test]
async fn elapsed_deadline_returns_the_typed_timeout() {
    let deadline = IngressDeadline::at(Instant::now() - Duration::from_millis(1));
    let mut ran = false;
    let result = deadline
        .run(async { ran = true }, IngressFailure::ProviderOutcomeUnknown)
        .await;
    assert_eq!(result, Err(IngressFailure::ProviderOutcomeUnknown));
    assert!(!ran);
}

#[tokio::test]
async fn completed_invocation_releases_exact_buffered_upstream_response() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let effect = FakeEffect::new(EffectMode::Complete);
    let ingress = ingress_with(
        &artifact,
        vector,
        effect,
        FakeAuthority::new(authoritative_admission(&artifact)),
        Arc::new(IngressBudget::default()),
    );
    let admission = ingress.begin().unwrap();
    let response = ingress.handle(admission, parsed_request(&artifact, vector), 7).await;

    assert_eq!(ingress.tenant(), TENANT);
    assert_eq!(ingress.admission().tenant(), TENANT);
    assert_eq!(ingress.endpoint().origin().as_str(), RELAY_ORIGIN);
    assert_eq!(ingress.limits().max_in_flight_per_grant(), 4);
    assert!(Arc::strong_count(ingress.budget()) >= 1);
    assert_eq!(response.status(), 201);
    assert_eq!(response.body(), b"upstream-body");
    assert_eq!(
        response
            .headers()
            .iter()
            .find(|(name, _)| name == "trogon-connection-response")
            .map(|(_, value)| value.as_slice()),
        Some(b"upstream".as_slice())
    );
    assert_eq!(ingress.executor().effect().calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stream_channel_cannot_extend_a_buffered_binding_deadline() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let ingress = ingress_with(
        &artifact,
        vector,
        FakeEffect::new(EffectMode::Pending),
        FakeAuthority::new(authoritative_admission(&artifact)),
        Arc::new(IngressBudget::default()),
    );
    let (sender, _receiver) = crate::execution::http_admission::stream_channel(1);
    let request = parsed_request(&artifact, vector).with_stream_sender(sender);
    let start = Instant::now();
    let admission = ingress.begin().unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    let response = ingress.handle(admission, request, 7).await;
    assert_eq!(response.status(), 504);
    assert_eq!(start.elapsed(), Duration::from_secs(30));
    assert_eq!(ingress.executor().effect().calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn replay_is_a_409_without_a_second_effect() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let effect = FakeEffect::new(EffectMode::Complete);
    let ingress = ingress_with(
        &artifact,
        vector,
        effect,
        FakeAuthority::new(authoritative_admission(&artifact)),
        Arc::new(IngressBudget::default()),
    );
    let parsed = parsed_request(&artifact, vector);

    let first = ingress.begin().unwrap();
    assert_eq!(ingress.handle(first, parsed.clone(), 7).await.status(), 201);
    let second = ingress.begin().unwrap();
    let response = ingress.handle(second, parsed, 7).await;

    assert_eq!(response.status(), 409);
    assert_eq!(
        decode_failure(&response).result.as_known(),
        Some(ConnectionUseResult::CONNECTION_USE_RESULT_REQUEST_REPLAYED)
    );
    assert_eq!(ingress.executor().effect().calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn input_rejection_keeps_the_audit_receipt_and_returns_400_before_custody() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let ingress = ingress_with(
        &artifact,
        vector,
        FakeEffect::new(EffectMode::RejectInput),
        FakeAuthority::new(authoritative_admission(&artifact)),
        Arc::new(IngressBudget::default()),
    );
    let admission = ingress.begin().unwrap();
    let response = ingress.handle(admission, parsed_request(&artifact, vector), 7).await;

    assert_eq!(response.status(), 400);
    assert_eq!(
        decode_failure(&response).result.as_known(),
        Some(ConnectionUseResult::CONNECTION_USE_RESULT_INPUT_REJECTED)
    );
    assert_eq!(ingress.executor().acquisition().port().calls.load(Ordering::SeqCst), 0);
    assert_eq!(ingress.executor().effect().calls.load(Ordering::SeqCst), 0);
    let grant = grant_ref(&artifact);
    let key = RelayInvocationKey::new(
        TENANT,
        &grant.resource_parent.project_id.value,
        &grant.grant_id.value,
        "fixture-invocation",
    )
    .unwrap();
    let recorded = ingress.executor().journal().load(&key).await.unwrap();
    assert_eq!(recorded.phase(), RelayPhase::NotSent);
    assert_eq!(
        recorded.terminal_outcome(),
        Some(&RelayInvocationOutcome::NotSent {
            reason: "INPUT_REJECTED".to_owned(),
        }),
    );
    assert_eq!(
        recorded.acceptance().map(|receipt| receipt.sequence),
        Some(1),
        "the audit outbox must have the accepted fact coordinates to publish this terminal outcome",
    );
}

#[tokio::test]
async fn provider_response_rejection_is_a_502_without_provider_bytes() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let ingress = ingress_with(
        &artifact,
        vector,
        FakeEffect::new(EffectMode::RejectResponse(
            HttpResponseRejection::ProviderResponseRejected,
        )),
        FakeAuthority::new(authoritative_admission(&artifact)),
        Arc::new(IngressBudget::default()),
    );
    let admission = ingress.begin().unwrap();
    let response = ingress.handle(admission, parsed_request(&artifact, vector), 7).await;

    assert_eq!(response.status(), 502);
    assert!(response.body().is_empty());
    assert_eq!(
        decode_failure(&response).result.as_known(),
        Some(ConnectionUseResult::CONNECTION_USE_RESULT_PROVIDER_RESPONSE_REJECTED)
    );
}

#[tokio::test]
async fn response_too_large_uses_its_typed_code() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let ingress = ingress_with(
        &artifact,
        vector,
        FakeEffect::new(EffectMode::RejectResponse(HttpResponseRejection::ResponseTooLarge)),
        FakeAuthority::new(authoritative_admission(&artifact)),
        Arc::new(IngressBudget::default()),
    );
    let admission = ingress.begin().unwrap();
    let response = ingress.handle(admission, parsed_request(&artifact, vector), 7).await;

    assert_eq!(response.status(), 502);
    assert_eq!(
        decode_failure(&response).result.as_known(),
        Some(ConnectionUseResult::CONNECTION_USE_RESULT_RESPONSE_TOO_LARGE)
    );
}

#[tokio::test]
async fn uncertain_effect_is_a_504_without_provider_bytes() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let ingress = ingress_with(
        &artifact,
        vector,
        FakeEffect::new(EffectMode::Fail),
        FakeAuthority::new(authoritative_admission(&artifact)),
        Arc::new(IngressBudget::default()),
    );
    let admission = ingress.begin().unwrap();
    let response = ingress.handle(admission, parsed_request(&artifact, vector), 7).await;

    assert_eq!(response.status(), 504);
    assert!(response.body().is_empty());
    assert_eq!(
        decode_failure(&response).result.as_known(),
        Some(ConnectionUseResult::CONNECTION_USE_RESULT_PROVIDER_OUTCOME_UNKNOWN)
    );
}

#[tokio::test]
async fn authoritative_refusal_stops_before_acceptance_and_effect() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let ingress = ingress_with(
        &artifact,
        vector,
        FakeEffect::new(EffectMode::Complete),
        FakeAuthority::failing_admission(IngressAdmissionError::NotPermitted),
        Arc::new(IngressBudget::default()),
    );
    let admission = ingress.begin().unwrap();
    let response = ingress.handle(admission, parsed_request(&artifact, vector), 7).await;

    assert_eq!(response.status(), 403);
    assert_eq!(
        decode_failure(&response).result.as_known(),
        Some(ConnectionUseResult::CONNECTION_USE_RESULT_NOT_PERMITTED)
    );
    assert_eq!(ingress.authority().acceptances.load(Ordering::SeqCst), 0);
    assert_eq!(ingress.executor().effect().calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn acceptance_failure_is_a_503_without_effect() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let ingress = ingress_with(
        &artifact,
        vector,
        FakeEffect::new(EffectMode::Complete),
        FakeAuthority::failing_acceptance(
            authoritative_admission(&artifact),
            IngressAdmissionError::AuditUnavailable { retry_after: None },
        ),
        Arc::new(IngressBudget::default()),
    );
    let admission = ingress.begin().unwrap();
    let response = ingress.handle(admission, parsed_request(&artifact, vector), 7).await;

    assert_eq!(response.status(), 503);
    assert_eq!(
        decode_failure(&response).result.as_known(),
        Some(ConnectionUseResult::CONNECTION_USE_RESULT_AUDIT_UNAVAILABLE)
    );
    assert_eq!(ingress.executor().effect().calls.load(Ordering::SeqCst), 0);
}

#[test]
fn ingress_budget_refusal_is_a_429() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let budget = Arc::new(IngressBudget::new(1).unwrap());
    let held = budget
        .try_acquire("fixture-tenant:fixture-session-project:fixture-grant", 4)
        .unwrap();
    let ingress = ingress_with(
        &artifact,
        vector,
        FakeEffect::new(EffectMode::Complete),
        FakeAuthority::new(authoritative_admission(&artifact)),
        budget,
    );

    assert!(matches!(
        ingress.begin(),
        Err(IngressFailure::ProviderRateLimited { .. })
    ));
    drop(held);
    assert!(ingress.begin().is_ok());
}

#[test]
fn admission_errors_map_to_contract_statuses() {
    let cases = [
        (
            IngressAdmissionError::GrantMismatch,
            401,
            ConnectionUseResult::CONNECTION_USE_RESULT_GRANT_MISMATCH,
        ),
        (
            IngressAdmissionError::NotPermitted,
            403,
            ConnectionUseResult::CONNECTION_USE_RESULT_NOT_PERMITTED,
        ),
        (
            IngressAdmissionError::ReleaseBlocked,
            403,
            ConnectionUseResult::CONNECTION_USE_RESULT_RELEASE_BLOCKED,
        ),
        (
            IngressAdmissionError::UnsupportedRestriction,
            403,
            ConnectionUseResult::CONNECTION_USE_RESULT_UNSUPPORTED_RESTRICTION,
        ),
        (
            IngressAdmissionError::ConnectionUnavailable,
            409,
            ConnectionUseResult::CONNECTION_USE_RESULT_CONNECTION_UNAVAILABLE,
        ),
        (
            IngressAdmissionError::ConnectionSuperseded,
            409,
            ConnectionUseResult::CONNECTION_USE_RESULT_CONNECTION_SUPERSEDED,
        ),
        (
            IngressAdmissionError::ProjectionStale { retry_after: None },
            503,
            ConnectionUseResult::CONNECTION_USE_RESULT_PROJECTION_STALE,
        ),
        (
            IngressAdmissionError::AuditUnavailable { retry_after: None },
            503,
            ConnectionUseResult::CONNECTION_USE_RESULT_AUDIT_UNAVAILABLE,
        ),
        (
            IngressAdmissionError::ProviderUnavailable { retry_after: None },
            502,
            ConnectionUseResult::CONNECTION_USE_RESULT_PROVIDER_UNAVAILABLE,
        ),
        (
            IngressAdmissionError::RateLimited {
                limited_by: ConnectionRateLimitSource::CONNECTION_RATE_LIMIT_SOURCE_CONNECTION,
                retry_after: Some(Duration::from_secs(1)),
            },
            429,
            ConnectionUseResult::CONNECTION_USE_RESULT_PROVIDER_RATE_LIMITED,
        ),
        (
            IngressAdmissionError::Internal,
            503,
            ConnectionUseResult::CONNECTION_USE_RESULT_INTERNAL_CONNECTION_FAILURE,
        ),
    ];

    for (error, status, result) in cases {
        let failure = IngressFailure::from(error);
        assert_eq!(failure.status(), status);
        assert_eq!(failure.result(), result);
    }

    let credential = IngressFailure::CredentialResponseRejected;
    assert_eq!(credential.status(), 502);
    assert_eq!(
        credential.result(),
        ConnectionUseResult::CONNECTION_USE_RESULT_CREDENTIAL_RESPONSE_REJECTED
    );
}

#[derive(Clone)]
struct MapResolver {
    entries: Vec<(ConnectionGrantRef, AdmittedHttpBinding, AttestedConfirmationKey)>,
}

impl HttpGrantResolver for MapResolver {
    async fn resolve(&self, context: &ProxyRequestContext) -> Result<ResolvedHttpGrant, HttpGrantError> {
        let binding_ref = context.binding_ref.as_option().ok_or(HttpGrantError::UnknownGrant)?;
        let grant_ref = binding_ref.grant_ref.as_option().ok_or(HttpGrantError::UnknownGrant)?;
        let binding_id = binding_ref
            .binding_id
            .as_option()
            .ok_or(HttpGrantError::BindingMismatch)?;
        let (_, binding, key) = self
            .entries
            .iter()
            .find(|(candidate, _, _)| candidate == grant_ref)
            .ok_or(HttpGrantError::UnknownGrant)?;
        if binding.binding_id() != binding_id {
            return Err(HttpGrantError::BindingMismatch);
        }
        Ok(ResolvedHttpGrant::new(binding.clone(), key.clone()))
    }
}

#[derive(Clone)]
struct FailingResolver(HttpGrantError);

impl HttpGrantResolver for FailingResolver {
    async fn resolve(&self, _context: &ProxyRequestContext) -> Result<ResolvedHttpGrant, HttpGrantError> {
        Err(self.0.clone())
    }
}

struct TestSigner {
    signing: SigningKey,
    public_jwk: serde_json::Value,
    key_id: String,
}

impl TestSigner {
    fn new(seed: u8) -> Self {
        let signing = SigningKey::from_bytes(&[seed; 32]);
        let public_jwk = serde_json::json!({
            "crv": "Ed25519",
            "kty": "OKP",
            "x": URL_SAFE_NO_PAD.encode(signing.verifying_key().to_bytes()),
        });
        let key_id = jwk_thumbprint(&public_jwk).unwrap();
        Self {
            signing,
            public_jwk,
            key_id,
        }
    }

    fn key(&self) -> AttestedConfirmationKey {
        AttestedConfirmationKey::from_public_jwk(&self.public_jwk).unwrap()
    }
}

fn signed_request(
    signer: &TestSigner,
    grant: &ConnectionGrantRef,
    binding_id: &ProxyBindingId,
    invocation: &str,
    created: i64,
    expires: i64,
) -> ParsedIngressRequest {
    let context = ProxyRequestContext {
        binding_ref: MessageField::some(ProxyBindingRef {
            grant_ref: MessageField::some(grant.clone()),
            binding_id: MessageField::some(binding_id.clone()),
        }),
        invocation_id: MessageField::some(InvocationId {
            value: invocation.to_owned(),
        }),
        file_import_id: MessageField::none(),
        provider_account: MessageField::none(),
    };
    let context = URL_SAFE_NO_PAD.encode(context.encode_to_vec());
    let body = br#"{"query":"{ viewer { id } }"}"#;
    let digest = STANDARD.encode(Sha256::digest(body));
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/graphql");
    let parameters = format!(
        "(\"@method\" \"@target-uri\" \"content-digest\" \"trogon-connection-context\" \"accept-encoding\" \"content-type\");created={created};expires={expires};nonce=\"{invocation}\";keyid=\"{}\";alg=\"ed25519\"",
        signer.key_id
    );
    let base = format!(
        "\"@method\": POST\n\"@target-uri\": {target}\n\"content-digest\": sha-256=:{digest}:\n\"trogon-connection-context\": {context}\n\"accept-encoding\": identity\n\"content-type\": application/json\n\"@signature-params\": {parameters}"
    );
    let signature = STANDARD.encode(signer.signing.sign(base.as_bytes()).to_bytes());
    let head = format!(
        "POST /v1/connection-proxy/graphql HTTP/1.1\r\nHost: relay.example.invalid\r\nContent-Digest: sha-256=:{digest}:\r\nTrogon-Connection-Context: {context}\r\nAccept-Encoding: identity\r\nContent-Type: application/json\r\nSignature-Input: connection={parameters}\r\nSignature: connection=:{signature}:\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let endpoint = TrustedHttpsEndpoint::from_terminated_tls(TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap());
    FiniteHttp1Parser::new(&endpoint, &IngressLimits::default())
        .parse(RawHttpRequest::new(head.as_bytes(), body))
        .unwrap()
}

#[derive(Clone)]
struct PerRequestAuthority;

impl IngressAdmissionPort for PerRequestAuthority {
    async fn admit(
        &self,
        context: IngressAdmissionContext<'_>,
    ) -> Result<AuthoritativeAdmission, IngressAdmissionError> {
        let grant = context
            .binding_ref()
            .grant_ref
            .as_option()
            .cloned()
            .ok_or(IngressAdmissionError::Internal)?;
        let binding_id = context
            .binding_ref()
            .binding_id
            .as_option()
            .cloned()
            .ok_or(IngressAdmissionError::Internal)?;
        let granted_use = GrantedUse {
            session_id: SessionId {
                value: "session-1".to_owned(),
            }
            .into(),
            execution_attempt_id: "attempt-1".to_owned(),
            plan_digest: Digest {
                algorithm: "sha256".to_owned(),
                value: vec![3; 32],
            }
            .into(),
            grant_ref: MessageField::some(grant.clone()),
        };
        let credential_use = ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: MessageField::some(grant),
                    binding_id: MessageField::some(binding_id),
                },
            ))),
        };
        Ok(AuthoritativeAdmission::new(
            granted_use,
            credential_use,
            AuditCorrelationId {
                value: "correlation-1".to_owned(),
            },
            AcquisitionPurpose {
                purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
            },
        ))
    }

    async fn record_acceptance(
        &self,
        context: IngressAdmissionContext<'_>,
        admission: &AuthoritativeAdmission,
    ) -> Result<AcceptanceAcknowledgement, IngressAdmissionError> {
        AcceptanceAcknowledgement::from_durable_ack(
            "connection-proxy-audit-v1/acceptance",
            "connection-audit",
            1,
            context.invocation_id().clone(),
            admission.correlation_id().clone(),
        )
        .map_err(|_| IngressAdmissionError::Internal)
    }
}

fn ingress_for_resolver<R>(
    resolver: R,
) -> HttpIngress<DeciderJournal<InMemoryStore>, FakeAcquisition, FakeRevalidator, FakeEffect, PerRequestAuthority, R>
where
    R: HttpGrantResolver,
{
    let journal = DeciderJournal::new(InMemoryStore::new());
    let admission = HttpAdmission::with_resolver(journal.clone(), TENANT, resolver)
        .unwrap()
        .with_clock(Arc::new(FixedClock(1_000)));
    let executor = JournaledHttpExecutor::new(
        journal,
        BrokerOnlyAcquisition::new(FakeAcquisition::reusable()),
        FakeRevalidator,
        FakeEffect::new(EffectMode::Complete),
        None::<AdmittedHttpBinding>,
        TENANT,
    )
    .unwrap();
    let endpoint = TrustedHttpsEndpoint::from_terminated_tls(TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap());
    let config =
        HttpIngressConfig::new(endpoint, Arc::new(IngressBudget::default()), IngressLimits::default()).unwrap();
    HttpIngress::new(admission, executor, PerRequestAuthority, config).unwrap()
}

#[tokio::test]
async fn one_relay_serves_two_grants_with_separate_nonce_namespaces() {
    let artifact = fixture();
    let proxy = admitted_binding(&artifact).binding().clone();
    let mut grant_a = grant_ref(&artifact);
    grant_a.grant_id = ConnectionGrantId {
        value: "grant-a".to_owned(),
    }
    .into();
    let mut grant_b = grant_ref(&artifact);
    grant_b.grant_id = ConnectionGrantId {
        value: "grant-b".to_owned(),
    }
    .into();
    let binding_a = AdmittedHttpBinding::new(proxy.clone(), grant_a.clone(), 1)
        .unwrap()
        .with_grant_expiry(2_000);
    let binding_b = AdmittedHttpBinding::new(proxy, grant_b.clone(), 1)
        .unwrap()
        .with_grant_expiry(2_000);
    let signer_a = TestSigner::new(1);
    let signer_b = TestSigner::new(2);
    let resolver = MapResolver {
        entries: vec![
            (grant_a.clone(), binding_a.clone(), signer_a.key()),
            (grant_b.clone(), binding_b.clone(), signer_b.key()),
        ],
    };
    let ingress = ingress_for_resolver(resolver);
    let binding_id = binding_a.binding_id().clone();

    let first = ingress
        .handle(
            ingress.begin().unwrap(),
            signed_request(&signer_a, &grant_a, &binding_id, "shared-invocation", 950, 1_010),
            7,
        )
        .await;
    let second = ingress
        .handle(
            ingress.begin().unwrap(),
            signed_request(&signer_b, &grant_b, &binding_id, "shared-invocation", 950, 1_010),
            7,
        )
        .await;

    assert_eq!(first.status(), 201);
    assert_eq!(second.status(), 201);
    assert_eq!(ingress.executor().effect().calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn unknown_and_unavailable_grants_are_refused_before_nonce_consumption() {
    let artifact = fixture();
    let grant = grant_ref(&artifact);
    let binding = admitted_binding(&artifact);
    let signer = TestSigner::new(3);
    let request = signed_request(&signer, &grant, binding.binding_id(), "fixture-invocation", 900, 960);
    let key = binding
        .journal_key(
            TENANT,
            &InvocationId {
                value: "fixture-invocation".to_owned(),
            },
        )
        .unwrap();

    let unknown = ingress_for_resolver(MapResolver { entries: Vec::new() });
    let response = unknown.handle(unknown.begin().unwrap(), request.clone(), 7).await;
    assert_eq!(response.status(), 401);
    assert_eq!(
        unknown.executor().journal().load(&key).await.unwrap().phase(),
        RelayPhase::Missing
    );

    let revoked = ingress_for_resolver(FailingResolver(HttpGrantError::GrantUnavailable));
    let response = revoked.handle(revoked.begin().unwrap(), request, 7).await;
    assert_eq!(response.status(), 409);
    assert_eq!(
        revoked.executor().journal().load(&key).await.unwrap().phase(),
        RelayPhase::Missing
    );
}
