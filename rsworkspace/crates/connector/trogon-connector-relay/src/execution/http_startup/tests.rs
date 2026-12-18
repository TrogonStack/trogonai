#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_nats::jetstream::{self, kv};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use nkeys::XKey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use trogon_aauth_verify::TimeSource;
use trogon_connection_audit::{CONNECTION_AUDIT_SUBJECT_PREFIX, connection_audit_stream_config};
use trogon_decider_runtime::InMemoryStore;
use trogon_nats::mocks::MockNatsClient;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_nats::{NatsAuth, NatsConfig, NatsTls};
use trogonai_proto::connections::access::v1alpha1::ConnectionProxyFailure;
use trogonai_proto::connections::audit::v1alpha1::GrantedUse;
use trogonai_proto::connections::catalog::v1alpha1::{
    ApiDestination, CredentialInjection, ProxyProfile, ResponsePolicyId, ResponsePolicyRef,
    api_destination::Authentication as ApiDestinationAuthentication, credential_injection::Placement,
};
use trogonai_proto::connections::types::v1alpha1::access_expiry::Evidence as AccessExpiryEvidence;
use trogonai_proto::connections::types::v1alpha1::{
    AccessExpiry, ApiDestinationId, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, ConnectionUseResult,
    CredentialRoleName, Digest, HttpMethod, HttpRequestRestrictions, HttpRequestRule, HttpTransportProfile,
    InvocationId, ProjectResourceParent, ProxyBinding, ProxyBindingId, ProxyBindingRef,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::broker::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionId, AcquisitionPurpose, AcquisitionRef,
    ConnectorCredentialUse, CredentialReply, SealedCredentialReply, acquisition_purpose, connector_credential_use,
    credential_reply,
};
use trogonai_proto::session::sessions::v1alpha1::SessionId;

use super::*;
use crate::acquisition::{
    AcquisitionOutcome, BrokerAcquisitionConfig, BrokerRoute, BrokerServiceXkey, ExecutorXkey, RequestDigest,
    VerifiedCredential,
};
use crate::execution::http_ingress::{AuthoritativeAdmission, IngressAdmissionContext, IngressAdmissionError};
use crate::execution::http_listener::OwnerFence;
use crate::execution::{
    AcceptanceAcknowledgement, AttestedConfirmationKey, ConfirmationKeyring, HttpInvocationRevalidator,
    RevalidatedAuthority, RevalidationRequest, StaticHttpGrantResolver,
};
use crate::journal::{
    ClaimInvocation, DeciderJournal, RESTORE_FENCE_BUCKET, RelayInvocationKey, RelayJournal, RelayJournalError,
    RestoreFence, protected_relay_stream_config,
};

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

fn admitted_binding(artifact: &serde_json::Value, provider_port: u16) -> AdmittedHttpBinding {
    AdmittedHttpBinding::new(
        ProxyBinding {
            binding_id: ProxyBindingId {
                value: artifact["attested_binding"]["binding_id"].as_str().unwrap().to_owned(),
            }
            .into(),
            relay_origin: RELAY_ORIGIN.to_owned(),
            upstream: EgressHost {
                host: "127.0.0.1".to_owned(),
                port: u32::from(provider_port),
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
        },
        grant_ref(artifact),
        1,
    )
    .unwrap()
}

fn role() -> CredentialRoleName {
    CredentialRoleName {
        value: "access".to_owned(),
    }
}

fn restrictions(provider_port: u16) -> HttpRequestRestrictions {
    HttpRequestRestrictions {
        rules: vec![HttpRequestRule {
            host: EgressHost {
                host: "127.0.0.1".to_owned(),
                port: u32::from(provider_port),
            }
            .into(),
            methods: vec![HttpMethod::HTTP_METHOD_POST.into()],
            path_prefix: "/issues".to_owned(),
        }],
    }
}

fn profile(provider_port: u16) -> ProxyProfile {
    ProxyProfile {
        credential_injections: vec![CredentialInjection {
            role: role().into(),
            placement: Some(Placement::Bearer(Box::default())),
        }],
        restrictions: restrictions(provider_port).into(),
        api_destinations: vec![ApiDestination {
            id: ApiDestinationId {
                value: "api".to_owned(),
            }
            .into(),
            upstream: EgressHost {
                host: "127.0.0.1".to_owned(),
                port: u32::from(provider_port),
            }
            .into(),
            default_for_authentication: true,
            authentication: Some(ApiDestinationAuthentication::CredentialRole(Box::new(role()))),
            file_import_rules: MessageField::none(),
        }],
        transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
        ..Default::default()
    }
}

fn response_policy_ref() -> ResponsePolicyRef {
    ResponsePolicyRef {
        policy_id: ResponsePolicyId {
            value: super::super::response_policy::LINEAR_RESPONSE_POLICY_ID.to_owned(),
        }
        .into(),
        policy_digest: Digest {
            algorithm: "sha256".to_owned(),
            value: super::super::response_policy::LINEAR_RESPONSE_POLICY_SHA256.to_vec(),
        }
        .into(),
    }
}

fn authoritative_admission(artifact: &serde_json::Value) -> AuthoritativeAdmission {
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
        grant_ref: grant_ref(artifact).into(),
    };
    let credential_use = ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
            ProxyBindingRef {
                grant_ref: grant_ref(artifact).into(),
                binding_id: ProxyBindingId {
                    value: artifact["attested_binding"]["binding_id"].as_str().unwrap().to_owned(),
                }
                .into(),
            },
        ))),
    };
    AuthoritativeAdmission::new(
        granted_use,
        credential_use,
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
    calls: AtomicUsize,
}

impl FakeAcquisition {
    fn new() -> Self {
        Self {
            credential: Mutex::new(Some(credential())),
            calls: AtomicUsize::new(0),
        }
    }
}

impl AcquisitionPort for Arc<FakeAcquisition> {
    type Error = FakeError;

    async fn acquire(&self, _request: AcquireCredentialRequest) -> Result<AcquisitionOutcome, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.credential
            .lock()
            .unwrap()
            .take()
            .map(AcquisitionOutcome::Credential)
            .ok_or(FakeError)
    }
}

#[derive(Clone, Copy)]
struct FakeRevalidator;

impl HttpInvocationRevalidator for FakeRevalidator {
    type Error = FakeError;

    async fn revalidate(&self, _request: RevalidationRequest) -> Result<RevalidatedAuthority, Self::Error> {
        Ok(RevalidatedAuthority::new(1))
    }
}

struct FakeAuthority {
    admission: Option<AuthoritativeAdmission>,
    admissions: AtomicUsize,
    acceptances: AtomicUsize,
}

impl FakeAuthority {
    fn new(admission: AuthoritativeAdmission) -> Self {
        Self {
            admission: Some(admission),
            admissions: AtomicUsize::new(0),
            acceptances: AtomicUsize::new(0),
        }
    }
}

impl IngressAdmissionPort for Arc<FakeAuthority> {
    async fn admit(
        &self,
        context: IngressAdmissionContext<'_>,
    ) -> Result<AuthoritativeAdmission, IngressAdmissionError> {
        self.admissions.fetch_add(1, Ordering::SeqCst);
        assert_eq!(context.tenant(), TENANT);
        assert_eq!(context.owner_fence(), 7);
        assert_eq!(context.binding().binding_id().value, "fixture-binding");
        assert_eq!(context.invocation_id().value, "fixture-invocation");
        self.admission.clone().ok_or(IngressAdmissionError::Internal)
    }

    async fn record_acceptance(
        &self,
        context: IngressAdmissionContext<'_>,
        admission: &AuthoritativeAdmission,
    ) -> Result<AcceptanceAcknowledgement, IngressAdmissionError> {
        self.acceptances.fetch_add(1, Ordering::SeqCst);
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

struct TestPki {
    _dir: tempfile::TempDir,
    files: RelayTlsFiles,
    cert_pem: String,
}

fn pki(host: &str) -> TestPki {
    let generated = rcgen::generate_simple_self_signed(vec![host.to_owned()]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cert_pem = generated.cert.pem();
    std::fs::write(dir.path().join("cert.pem"), &cert_pem).unwrap();
    std::fs::write(dir.path().join("key.pem"), generated.signing_key.serialize_pem()).unwrap();
    let files = RelayTlsFiles::new(dir.path().join("cert.pem"), dir.path().join("key.pem"));
    TestPki {
        _dir: dir,
        files,
        cert_pem,
    }
}

fn client_config(cert_pem: &str) -> rustls::ClientConfig {
    trogon_std::tls::install_default_crypto_provider();
    let mut reader = io::Cursor::new(cert_pem.as_bytes());
    let certificates = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    for certificate in certificates {
        roots.add(certificate).unwrap();
    }
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

async fn send_raw(
    address: std::net::SocketAddr,
    server_name: &str,
    cert_pem: &str,
    raw: &[u8],
) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client_config(cert_pem)));
    let tcp = TcpStream::connect(address).await?;
    let name = rustls::pki_types::ServerName::try_from(server_name.to_owned())?;
    let mut tls = connector.connect(name, tcp).await?;
    tls.write_all(raw).await?;
    tls.flush().await?;
    let mut response = Vec::new();
    tls.read_to_end(&mut response).await?;
    Ok(response)
}

fn signed_request(vector: &serde_json::Value) -> Vec<u8> {
    let request = &vector["request"];
    let target_uri = request["target_uri"].as_str().unwrap();
    let path = target_uri.strip_prefix(RELAY_ORIGIN).unwrap();
    let body = STANDARD.decode(request["body_base64"].as_str().unwrap()).unwrap();
    let mut raw = format!(
        "{} {} HTTP/1.1\r\nHost: relay.example.invalid\r\n",
        request["method"].as_str().unwrap(),
        path
    )
    .into_bytes();
    for header in request["headers"].as_array().unwrap() {
        raw.extend_from_slice(
            format!("{}: {}\r\n", header[0].as_str().unwrap(), header[1].as_str().unwrap()).as_bytes(),
        );
    }
    raw.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    raw.extend_from_slice(&body);
    raw
}

async fn start_provider() -> (std::net::SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let task = tokio::spawn({
        let calls = Arc::clone(&calls);
        async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let calls = Arc::clone(&calls);
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 64 * 1024];
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).to_ascii_lowercase();
                    assert!(request.contains("authorization: bearer test-token"), "{request}");
                    calls.fetch_add(1, Ordering::SeqCst);
                    let body = br#"{"data":{"ok":true}}"#;
                    let head = format!(
                        "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\nx-provider: fixture\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                    let _ = stream.shutdown().await;
                });
            }
        }
    });
    (address, calls, task)
}

fn live_authority(
    artifact: &serde_json::Value,
    provider_port: u16,
    authority: Arc<FakeAuthority>,
) -> LiveAuthority<Arc<FakeAuthority>, FakeRevalidator, StaticHttpGrantResolver> {
    let key = AttestedConfirmationKey::from_public_jwk(&artifact["public_jwk"]).unwrap();
    let thumbprint = Digest {
        algorithm: "sha256".to_owned(),
        value: URL_SAFE_NO_PAD.decode(key.key_id()).unwrap(),
    };
    let resolver = StaticHttpGrantResolver::new(
        admitted_binding(artifact, provider_port).with_grant_expiry(4_000_000_000),
        key,
        thumbprint,
    )
    .unwrap();
    LiveAuthority::Connected(Box::new(LiveAuthorityInputs::new(authority, FakeRevalidator, resolver)))
}

fn proxy_bindings(artifact: &serde_json::Value, provider_port: u16) -> Vec<ProxyBinding> {
    vec![admitted_binding(artifact, provider_port).binding().clone()]
}

fn validated(pki: &TestPki, provider_port: u16, profile: ProxyProfile) -> ValidatedRelayStartup {
    let artifact = fixture();
    let listener = HttpsListenerConfig::new(
        TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap(),
        OwnerFence::new(7).unwrap(),
        IngressLimits::default(),
    );
    RelayStartupConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        pki.files.clone(),
        listener,
        TENANT,
        proxy_bindings(&artifact, provider_port),
        profile,
    )
    .validate()
    .unwrap()
}

async fn start_relay(
    pki: &TestPki,
    provider_port: u16,
    authority: Arc<FakeAuthority>,
    acquisition: Arc<FakeAcquisition>,
) -> (std::net::SocketAddr, CancellationToken, tokio::task::JoinHandle<()>) {
    let artifact = fixture();
    let runtime = validated(pki, provider_port, profile(provider_port))
        .build_with_loopback_for_test(
            ProtectedJournal::Connected(DeciderJournal::new(InMemoryStore::new())),
            ProtectedBroker::Connected(acquisition),
            live_authority(&artifact, provider_port, authority),
        )
        .unwrap()
        .with_clock(Arc::new(FixedClock(
            vector(&artifact, "valid-buffered-json-request")["verify_at"]
                .as_i64()
                .unwrap(),
        )));
    let listener = runtime.bind().await.unwrap();
    let address = listener.local_addr().unwrap();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(listener.run(shutdown.clone()));
    (address, shutdown, task)
}

fn response_body(response: &[u8]) -> &[u8] {
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
        .unwrap();
    &response[split..]
}

#[test]
fn response_policy_registration_is_required_and_digest_pinned() {
    let pki = pki("relay.example.invalid");
    let mut profile = profile(9);
    profile.response_policy = response_policy_ref().into();
    let listener = HttpsListenerConfig::new(
        TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap(),
        OwnerFence::new(7).unwrap(),
        IngressLimits::default(),
    );
    let artifact = fixture();
    let config = RelayStartupConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        pki.files.clone(),
        listener.clone(),
        TENANT,
        proxy_bindings(&artifact, 9),
        profile.clone(),
    );
    assert!(matches!(
        config.validate().unwrap_err(),
        RelayStartupError::ResponsePolicyRequired
    ));

    let wrong_bytes = RelayStartupConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        pki.files.clone(),
        listener.clone(),
        TENANT,
        proxy_bindings(&artifact, 9),
        profile.clone(),
    )
    .with_registered_response_policy(RegisteredResponsePolicy::new(b"not the reviewed policy".to_vec()));
    assert!(matches!(
        wrong_bytes.validate().unwrap_err(),
        RelayStartupError::ResponsePolicy(ResponsePolicyError::DigestMismatch)
    ));

    let validated = RelayStartupConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        pki.files.clone(),
        listener,
        TENANT,
        proxy_bindings(&artifact, 9),
        profile,
    )
    .with_registered_response_policy(RegisteredResponsePolicy::new(
        super::super::response_policy::LINEAR_RESPONSE_POLICY_BYTES.to_vec(),
    ))
    .validate()
    .unwrap();
    assert!(validated.effect_bindings[0].response_policy().is_some());
}

#[test]
fn startup_requires_response_policy_for_reviewed_host_even_when_profile_omits_it() {
    let pki = pki("relay.example.invalid");
    let mut bindings = proxy_bindings(&fixture(), 443);
    bindings[0].upstream = EgressHost {
        host: "api.linear.app".into(),
        port: 443,
    }
    .into();
    let mut release = profile(443);
    release.api_destinations[0].upstream = bindings[0].upstream.clone();
    release.restrictions = None.into();
    let listener = HttpsListenerConfig::new(
        TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap(),
        OwnerFence::new(7).unwrap(),
        IngressLimits::default(),
    );
    let config = RelayStartupConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        pki.files.clone(),
        listener,
        TENANT,
        bindings,
        release,
    );
    assert!(matches!(
        config.validate(),
        Err(RelayStartupError::ResponsePolicyRequired)
    ));
}

#[test]
fn startup_keeps_response_policy_with_its_pinned_binding() {
    let pki = pki("relay.example.invalid");
    let artifact = fixture();
    let first_binding = admitted_binding(&artifact, 9).binding().clone();
    let mut second_binding = first_binding.clone();
    second_binding.binding_id = ProxyBindingId {
        value: "binding-2".to_owned(),
    }
    .into();
    let mut first_profile = profile(9);
    first_profile.response_policy = response_policy_ref().into();
    let second_profile = profile(9);
    let listener = HttpsListenerConfig::new(
        TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap(),
        OwnerFence::new(7).unwrap(),
        IngressLimits::default(),
    );
    let validated = RelayStartupConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        pki.files.clone(),
        listener,
        TENANT,
        vec![first_binding.clone()],
        profile(9),
    )
    .with_binding_profiles(vec![
        RelayBindingProfile::new(first_binding, first_profile).with_registered_response_policy(
            RegisteredResponsePolicy::new(super::super::response_policy::LINEAR_RESPONSE_POLICY_BYTES.to_vec()),
        ),
        RelayBindingProfile::new(second_binding, second_profile),
    ])
    .validate()
    .unwrap();

    assert_eq!(validated.effect_bindings.len(), 2);
    assert!(validated.effect_bindings[0].response_policy().is_some());
    assert!(validated.effect_bindings[1].response_policy().is_none());
}

#[test]
fn startup_rejects_unregistered_policy_and_destination_mismatch() {
    let pki = pki("relay.example.invalid");
    let artifact = fixture();
    let listener = HttpsListenerConfig::new(
        TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap(),
        OwnerFence::new(7).unwrap(),
        IngressLimits::default(),
    );
    let unexpected = RelayStartupConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        pki.files.clone(),
        listener.clone(),
        TENANT,
        proxy_bindings(&artifact, 9),
        profile(9),
    )
    .with_registered_response_policy(RegisteredResponsePolicy::new(
        super::super::response_policy::LINEAR_RESPONSE_POLICY_BYTES.to_vec(),
    ));
    assert!(matches!(
        unexpected.validate().unwrap_err(),
        RelayStartupError::UnexpectedResponsePolicy
    ));

    let mut wrong_destination = profile(9);
    wrong_destination.api_destinations[0].upstream = EgressHost {
        host: "127.0.0.1".to_owned(),
        port: 10,
    }
    .into();
    let error = RelayStartupConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        pki.files.clone(),
        listener,
        TENANT,
        proxy_bindings(&artifact, 9),
        wrong_destination,
    )
    .validate()
    .unwrap_err();
    assert!(matches!(
        error,
        RelayStartupError::Destination(TransportError::DestinationNotAdmitted)
    ));
}

#[test]
fn startup_requires_live_authority_broker_and_journal() {
    let pki = pki("relay.example.invalid");
    let artifact = fixture();
    let authority = Arc::new(FakeAuthority::new(authoritative_admission(&artifact)));
    let acquisition = Arc::new(FakeAcquisition::new());
    let live = live_authority(&artifact, 9, Arc::clone(&authority));

    type Runtime = RelayRuntime<
        DeciderJournal<InMemoryStore>,
        Arc<FakeAcquisition>,
        FakeRevalidator,
        Arc<FakeAuthority>,
        StaticHttpGrantResolver,
    >;

    let journal_missing: Result<Runtime, _> = validated(&pki, 9, profile(9)).build(
        ProtectedJournal::Unwired,
        ProtectedBroker::Connected(Arc::clone(&acquisition)),
        live.clone(),
    );
    assert!(matches!(journal_missing, Err(RelayStartupError::JournalUnwired)));

    let broker_missing: Result<Runtime, _> = validated(&pki, 9, profile(9)).build(
        ProtectedJournal::Connected(DeciderJournal::new(InMemoryStore::new())),
        ProtectedBroker::Unwired,
        live.clone(),
    );
    assert!(matches!(broker_missing, Err(RelayStartupError::BrokerUnwired)));

    let authority_missing: Result<Runtime, _> = validated(&pki, 9, profile(9)).build(
        ProtectedJournal::Connected(DeciderJournal::new(InMemoryStore::new())),
        ProtectedBroker::Connected(acquisition),
        LiveAuthority::Unwired,
    );
    assert!(matches!(
        authority_missing,
        Err(RelayStartupError::LiveAuthorityUnwired)
    ));
}

#[tokio::test(start_paused = true)]
async fn release_deadlines_include_upload_time_for_buffered_and_streaming_requests() {
    let artifact = fixture();
    let pki = pki("relay.example.invalid");
    let origin = TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap();
    let authority = Arc::new(FakeAuthority::new(authoritative_admission(&artifact)));
    for (release, (total, stream), (finite_left, stream_left)) in [
        (None, (30, 60), (28, 58)),
        (Some(30), (30, 60), (28, 28)),
        (Some(12), (30, 60), (10, 10)),
        (Some(30), (8, 60), (6, 6)),
        (Some(30), (30, 15), (28, 13)),
    ] {
        let mut limits = IngressLimits::default().transport();
        limits.total_deadline = Duration::from_secs(total);
        limits.model_stream_deadline = Duration::from_secs(stream);
        let listener = HttpsListenerConfig::new(
            origin.clone(),
            OwnerFence::new(7).unwrap(),
            IngressLimits::new(limits, 1).unwrap(),
        );
        let mut binding = admitted_binding(&artifact, 9).binding().clone();
        let mut catalog = profile(9);
        binding.transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
        catalog.transport_profile = binding.transport_profile;
        if let Some(seconds) = release {
            let limits = catalog.limits.get_or_insert_default();
            limits.total_deadline.get_or_insert_default().seconds = seconds;
        }
        let runtime = RelayStartupConfig::new(
            "127.0.0.1:0".parse().unwrap(),
            pki.files.clone(),
            listener,
            TENANT,
            vec![binding],
            catalog,
        )
        .validate()
        .unwrap()
        .build(
            ProtectedJournal::Connected(DeciderJournal::new(InMemoryStore::new())),
            ProtectedBroker::Connected(Arc::new(FakeAcquisition::new())),
            live_authority(&artifact, 9, Arc::clone(&authority)),
        )
        .unwrap();
        let endpoint = TrustedHttpsEndpoint::from_terminated_tls(origin.clone());
        let ingress = runtime.ingress_factory().build(endpoint).unwrap();
        let admission = ingress.begin().unwrap();
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(admission.remaining(), Some(Duration::from_secs(finite_left)));
        assert_eq!(
            admission.stream_deadline().remaining(),
            Some(Duration::from_secs(stream_left))
        );
    }
}

#[tokio::test]
async fn local_https_ingress_composes_production_adapters() {
    let pki = pki("relay.example.invalid");
    let (provider, provider_calls, provider_task) = start_provider().await;
    let authority = Arc::new(FakeAuthority::new(authoritative_admission(&fixture())));
    let acquisition = Arc::new(FakeAcquisition::new());
    let (address, shutdown, server) =
        start_relay(&pki, provider.port(), Arc::clone(&authority), Arc::clone(&acquisition)).await;
    let artifact = fixture();
    let request = signed_request(vector(&artifact, "valid-buffered-json-request"));

    let response = tokio::time::timeout(
        Duration::from_secs(5),
        send_raw(address, "relay.example.invalid", &pki.cert_pem, &request),
    )
    .await
    .unwrap()
    .unwrap();
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 201 Created\r\n"), "{text}");
    assert!(text.contains("trogon-connection-response: upstream"), "{text}");
    assert_eq!(response_body(&response), br#"{"data":{"ok":true}}"#);
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
    assert_eq!(acquisition.calls.load(Ordering::SeqCst), 1);
    assert_eq!(authority.admissions.load(Ordering::SeqCst), 1);
    assert_eq!(authority.acceptances.load(Ordering::SeqCst), 1);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    provider_task.abort();
}

#[tokio::test]
async fn wrong_trust_and_plain_http_are_refused() {
    let relay_pki = pki("relay.example.invalid");
    let (provider, _calls, provider_task) = start_provider().await;
    let authority = Arc::new(FakeAuthority::new(authoritative_admission(&fixture())));
    let acquisition = Arc::new(FakeAcquisition::new());
    let (address, shutdown, server) = start_relay(&relay_pki, provider.port(), authority, acquisition).await;

    let other = pki("relay.example.invalid");
    let artifact = fixture();
    let request = signed_request(vector(&artifact, "valid-buffered-json-request"));
    let wrong_trust = send_raw(address, "relay.example.invalid", &other.cert_pem, &request).await;
    assert!(wrong_trust.is_err());

    let mut plain = TcpStream::connect(address).await.unwrap();
    plain
        .write_all(b"GET / HTTP/1.1\r\nHost: relay.example.invalid\r\n\r\n")
        .await
        .unwrap();
    let mut response = Vec::new();
    plain.read_to_end(&mut response).await.unwrap();
    assert!(!response.starts_with(b"HTTP/1.1"));

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    provider_task.abort();
}

#[tokio::test]
async fn malformed_framing_is_a_typed_empty_400_before_admission() {
    let pki = pki("relay.example.invalid");
    let (provider, provider_calls, provider_task) = start_provider().await;
    let authority = Arc::new(FakeAuthority::new(authoritative_admission(&fixture())));
    let acquisition = Arc::new(FakeAcquisition::new());
    let (address, shutdown, server) =
        start_relay(&pki, provider.port(), Arc::clone(&authority), Arc::clone(&acquisition)).await;

    let malformed = b"POST /v1/connection-proxy/issues HTTP/1.1\r\nHost: relay.example.invalid\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx";
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        send_raw(address, "relay.example.invalid", &pki.cert_pem, malformed),
    )
    .await
    .unwrap()
    .unwrap();
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{text}");
    assert!(response_body(&response).is_empty());
    let encoded = text
        .lines()
        .find_map(|line| line.strip_prefix("trogon-connection-failure: "))
        .unwrap();
    let failure = ConnectionProxyFailure::decode_from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap();
    assert_eq!(
        failure.result.as_known(),
        Some(ConnectionUseResult::CONNECTION_USE_RESULT_INPUT_REJECTED)
    );
    assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    assert_eq!(acquisition.calls.load(Ordering::SeqCst), 0);
    assert_eq!(authority.admissions.load(Ordering::SeqCst), 0);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    provider_task.abort();
}

#[test]
fn listener_config_rejects_zero_limits() {
    let origin = TrustedHttpsOrigin::parse(RELAY_ORIGIN).unwrap();
    let owner = OwnerFence::new(7).unwrap();
    assert!(OwnerFence::new(0).is_err());
    assert!(matches!(
        HttpsListenerConfig::new(origin.clone(), owner, IngressLimits::default())
            .with_handshake_timeout(Duration::ZERO)
            .unwrap_err(),
        super::super::http_listener::HttpsListenerConfigError::InvalidHandshakeTimeout
    ));
    assert!(matches!(
        HttpsListenerConfig::new(origin, owner, IngressLimits::default())
            .with_max_connections(0)
            .unwrap_err(),
        super::super::http_listener::HttpsListenerConfigError::InvalidMaxConnections
    ));
}

struct ProtectedAuthorityFixture {
    _server: JetStreamTestServer,
    js: jetstream::Context,
}

impl ProtectedAuthorityFixture {
    async fn start() -> Self {
        let server = JetStreamTestServer::start().await;
        let js = server.jetstream().await;
        let mut stream = protected_relay_stream_config("AUTHORITY", "authority.grants").unwrap();
        stream.subjects = vec![
            "authority.grants.>".to_owned(),
            "authority.permissions.>".to_owned(),
            "catalog.>".to_owned(),
            "app.>".to_owned(),
            "connection.>".to_owned(),
        ];
        js.create_stream(stream).await.unwrap();
        let mut audit = connection_audit_stream_config(NonZeroUsize::MIN);
        audit.name = "AUDIT".to_owned();
        js.create_stream(audit).await.unwrap();
        for bucket in ["SNAPSHOTS", "PROJECTIONS"] {
            js.create_key_value(kv::Config {
                bucket: bucket.to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
        }
        Self { _server: server, js }
    }

    fn config(&self) -> ConnectorAuthorityConfig {
        ConnectorAuthorityConfig::new(
            ConnectorHistoryConfig::new("AUTHORITY", "SNAPSHOTS", "authority.grants"),
            ConnectorHistoryConfig::new("AUTHORITY", "SNAPSHOTS", "authority.permissions"),
            ConnectorRuntimeConfig::new("AUTHORITY", "SNAPSHOTS", "PROJECTIONS", "catalog", "app", "connection"),
            ConnectionAuditConfig::new("AUDIT", CONNECTION_AUDIT_SUBJECT_PREFIX),
        )
    }
}

fn restore_nats(server: &JetStreamTestServer) -> NatsConfig {
    NatsConfig::new(vec![server.address().to_owned()], NatsAuth::None).with_tls(NatsTls::Disabled)
}

async fn initialize_restore_fence(server: &JetStreamTestServer) -> RestoreFence {
    let js = server.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let fence = RestoreFence::new(bucket);
    assert_eq!(fence.advance().await.unwrap(), 1);
    fence
}

#[tokio::test]
async fn connector_authority_config_opens_the_real_readers() {
    let authority = ProtectedAuthorityFixture::start().await;
    let _admission = authority
        .config()
        .connect(&authority.js)
        .await
        .expect("real Connector authority");
}

#[tokio::test]
async fn connector_authority_config_rejects_a_missing_history_stream() {
    let authority = ProtectedAuthorityFixture::start().await;
    let config = ConnectorAuthorityConfig::new(
        ConnectorHistoryConfig::new("MISSING", "SNAPSHOTS", "authority.grants"),
        ConnectorHistoryConfig::new("AUTHORITY", "SNAPSHOTS", "authority.permissions"),
        ConnectorRuntimeConfig::new("AUTHORITY", "SNAPSHOTS", "PROJECTIONS", "catalog", "app", "connection"),
        ConnectionAuditConfig::new("AUDIT", CONNECTION_AUDIT_SUBJECT_PREFIX),
    );
    let error = match config.connect(&authority.js).await {
        Ok(_) => panic!("missing stream must refuse"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        ConnectorAuthorityConfigError::Stream { name, .. } if name == "MISSING"
    ));
}

#[tokio::test]
async fn live_authority_uses_the_real_adapter_for_admission_and_revalidation() {
    let authority = ProtectedAuthorityFixture::start().await;
    let artifact = fixture();
    let key = AttestedConfirmationKey::from_public_jwk(&artifact["public_jwk"]).unwrap();
    let bindings = vec![admitted_binding(&artifact, 9).binding().clone()];
    let LiveAuthority::Connected(inputs) = authority
        .config()
        .live_authority(
            &authority.js,
            ConfirmationKeyring::new(vec![key]).unwrap(),
            bindings,
            "tenant-a",
        )
        .await
        .expect("live authority")
    else {
        panic!("live authority must be connected");
    };

    let binding = admitted_binding(&artifact, 9);
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let binding_ref = ProxyBindingRef {
        grant_ref: grant_ref(&artifact).into(),
        binding_id: binding.binding_id().clone().into(),
    };
    let context = IngressAdmissionContext::for_test(
        TENANT,
        &binding,
        &invocation,
        &binding_ref,
        7,
        123,
        "POST",
        "/v1/connection-proxy/issues",
    );
    assert_eq!(
        inputs.admission().admit(context).await.unwrap_err(),
        IngressAdmissionError::GrantMismatch
    );

    let request = RevalidationRequest::new(TENANT.to_owned(), invocation, &binding);
    assert_eq!(
        inputs.revalidator().revalidate(request).await.unwrap_err(),
        IngressAdmissionError::ConnectionUnavailable
    );
}

#[test]
fn restore_fence_config_rejects_a_zero_timeout() {
    let nats = NatsConfig::new(vec!["127.0.0.1:4222".to_owned()], NatsAuth::None);
    assert!(matches!(
        RestoreFenceConfig::new(nats, Duration::ZERO).unwrap_err(),
        RestoreFenceConfigError::ConnectTimeout
    ));
}

#[tokio::test]
async fn restore_fence_config_opens_the_independent_authority() {
    let restore = JetStreamTestServer::start().await;
    let expected = initialize_restore_fence(&restore).await;
    let config = RestoreFenceConfig::new(restore_nats(&restore), Duration::from_secs(5)).unwrap();
    let fence = config.open().await.expect("restore fence");
    assert_eq!(fence.current().await.unwrap(), expected.current().await.unwrap());
}

#[tokio::test]
async fn relay_journal_config_fences_history_with_the_independent_epoch() {
    let history = JetStreamTestServer::start_with_atomic_batches().await;
    let history_js = history.jetstream().await;
    let restore = JetStreamTestServer::start().await;
    let operator = initialize_restore_fence(&restore).await;
    let config = RelayJournalConfig::new(
        "RELAY_JOURNAL",
        "relay.journal",
        "relay-journal-snapshots",
        RestoreFenceConfig::new(restore_nats(&restore), Duration::from_secs(5)).unwrap(),
    );
    let journal = config.open(&history_js).await.expect("journal");
    assert!(journal.restore_fence().is_some());

    let key = RelayInvocationKey::new(TENANT, "session-project", "grant-1", "invocation-1").unwrap();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 7))
        .await
        .unwrap();
    assert_eq!(journal.load(&key).await.unwrap().restore_epoch(), 1);

    assert_eq!(operator.advance().await.unwrap(), 2);
    assert!(matches!(
        journal.load(&key).await.unwrap_err(),
        RelayJournalError::RestoreEpochMismatch {
            state_epoch: 1,
            current_epoch: 2
        }
    ));
}

#[tokio::test]
async fn production_startup_composes_the_real_typed_providers() {
    let authority = ProtectedAuthorityFixture::start().await;
    let artifact = fixture();
    let key = AttestedConfirmationKey::from_public_jwk(&artifact["public_jwk"]).unwrap();
    let authority_config = authority.config();

    let history = JetStreamTestServer::start_with_atomic_batches().await;
    let history_js = history.jetstream().await;
    let restore = JetStreamTestServer::start().await;
    initialize_restore_fence(&restore).await;
    let journal_config = RelayJournalConfig::new(
        "RELAY_JOURNAL",
        "relay.journal",
        "relay-journal-snapshots",
        RestoreFenceConfig::new(restore_nats(&restore), Duration::from_secs(5)).unwrap(),
    );

    let broker_xkey = XKey::new();
    let broker_config = BrokerAcquisitionConfig::new(
        BrokerRoute::new(TENANT, "connection-relay").unwrap(),
        BrokerServiceXkey::from_public_key(&broker_xkey.public_key()).unwrap(),
        ExecutorXkey::generate(),
        Duration::from_secs(5),
    )
    .unwrap();
    let broker_nats = MockNatsClient::new();
    let pki = pki("relay.example.invalid");

    let inputs = RelayProductionInputs {
        journal: journal_config,
        journal_js: history_js,
        broker_nats: broker_nats.clone(),
        broker: broker_config,
        authority: authority_config,
        authority_js: authority.js,
        confirmation_keys: ConfirmationKeyring::new(vec![key]).unwrap(),
    };
    let runtime = validated(&pki, 9, profile(9))
        .build_production(inputs)
        .await
        .expect("production relay runtime");

    assert_eq!(runtime.listen_address(), "127.0.0.1:0".parse().unwrap());
    assert_eq!(runtime.listener_config().owner_fence().get(), 7);
    assert!(runtime.completion_audit.is_some());
    assert!(broker_nats.published_messages().is_empty());
}

#[tokio::test]
async fn production_startup_fails_closed_when_authority_is_missing() {
    let authority = ProtectedAuthorityFixture::start().await;
    let artifact = fixture();
    let key = AttestedConfirmationKey::from_public_jwk(&artifact["public_jwk"]).unwrap();
    let authority_config = ConnectorAuthorityConfig::new(
        ConnectorHistoryConfig::new("MISSING", "SNAPSHOTS", "authority.grants"),
        ConnectorHistoryConfig::new("AUTHORITY", "SNAPSHOTS", "authority.permissions"),
        ConnectorRuntimeConfig::new("AUTHORITY", "SNAPSHOTS", "PROJECTIONS", "catalog", "app", "connection"),
        ConnectionAuditConfig::new("AUDIT", CONNECTION_AUDIT_SUBJECT_PREFIX),
    );

    let history = JetStreamTestServer::start_with_atomic_batches().await;
    let history_js = history.jetstream().await;
    let restore = JetStreamTestServer::start().await;
    initialize_restore_fence(&restore).await;
    let journal_config = RelayJournalConfig::new(
        "RELAY_JOURNAL",
        "relay.journal",
        "relay-journal-snapshots",
        RestoreFenceConfig::new(restore_nats(&restore), Duration::from_secs(5)).unwrap(),
    );
    let broker_xkey = XKey::new();
    let broker_config = BrokerAcquisitionConfig::new(
        BrokerRoute::new(TENANT, "connection-relay").unwrap(),
        BrokerServiceXkey::from_public_key(&broker_xkey.public_key()).unwrap(),
        ExecutorXkey::generate(),
        Duration::from_secs(5),
    )
    .unwrap();
    let pki = pki("relay.example.invalid");

    let result = validated(&pki, 9, profile(9))
        .build_production(RelayProductionInputs {
            journal: journal_config,
            journal_js: history_js,
            broker_nats: MockNatsClient::new(),
            broker: broker_config,
            authority: authority_config,
            authority_js: authority.js,
            confirmation_keys: ConfirmationKeyring::new(vec![key]).unwrap(),
        })
        .await;
    assert!(matches!(
        result,
        Err(RelayStartupError::Authority(
            ConnectorAuthorityConfigError::Stream { .. }
        ))
    ));
}
use buffa::MessageField;
