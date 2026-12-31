#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::execution::linear_response_policy::{LINEAR_RESPONSE_POLICY_ID, LINEAR_RESPONSE_POLICY_SHA256};
use crate::execution::{ConcurrencyBudget, EgressPolicy, HttpEffect, TransportLimits};
use crate::journal::{RelayInvocationOutcome, RelayJournal};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use trogon_decider::Terminal as _;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    HttpMethod, HttpRequestRestrictions, HttpRequestRule,
};
use trogonai_connections_proto::catalog::v1alpha1::{
    ApiDestination, CredentialInjection, ProxyProfile, api_destination::Authentication, credential_injection::Placement,
};
use trogonai_connections_proto::catalog::v1alpha1::{ResponsePolicyId, ResponsePolicyRef};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use buffa::Message as _;
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use nkeys::XKey;
use serde_json::Value;
use trogon_aauth_verify::TimeSource;
use trogon_decider_runtime::InMemoryStore;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence as AccessExpiryEvidence;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, ApiDestinationId, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName,
    Digest, HttpTransportProfile, InvocationId, ProjectResourceParent, ProviderAccountRef, ProxyBinding,
    ProxyBindingId, ProxyBindingRef, provider_account_ref,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionId, AcquisitionPurpose, AcquisitionRef,
    ConnectorCredentialUse, CredentialReply, SealedCredentialReply, acquisition_purpose, connector_credential_use,
    credential_reply,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::*;
use crate::acquisition::{AcquisitionOutcome, BrokerServiceXkey, ExecutorXkey, RequestDigest, VerifiedCredential};
use crate::execution::journaled_http::PinnedHttpRequest;
use crate::execution::{
    AcceptanceAcknowledgement, AcquisitionPort, AdmittedInvocation, BrokerOnlyAcquisition, HttpEffectPort,
    HttpEffectResponse, HttpInvocationDenial, HttpInvocationRevalidator, JournaledHttpExecutor, JournaledHttpOutcome,
    RevalidatedAuthority, RevalidationRequest, SendAuthorization,
};
use crate::journal::{DeciderJournal, RelayPhase};

const RELAY_ORIGIN: &str = "https://relay.example.invalid";
const TENANT: &str = "fixture-tenant";

#[test]
fn signed_workload_context_round_trips_through_the_strict_descriptor() {
    let context = ProxyRequestContext {
        binding_ref: MessageField::some(ProxyBindingRef {
            grant_ref: MessageField::some(ConnectionGrantRef {
                grant_id: MessageField::some(ConnectionGrantId {
                    value: "grant-1".to_owned(),
                }),
                resource_parent: MessageField::some(ProjectResourceParent {
                    project_id: MessageField::some(ProjectId {
                        value: "custody".to_owned(),
                    }),
                }),
            }),
            binding_id: MessageField::some(ProxyBindingId {
                value: "binding-1".to_owned(),
            }),
        }),
        invocation_id: MessageField::some(InvocationId {
            value: "invocation-1".to_owned(),
        }),
        file_import_id: MessageField::some(FileImportId {
            value: "3f8f0e0a-8c52-5c2e-9e42-d0c2c0e6b1a0".to_owned(),
        }),
        provider_account: MessageField::some(ProviderAccountRef {
            account: Some(provider_account_ref::Account::SlackTeamId("T123".to_owned())),
        }),
    };
    let encoded = URL_SAFE_NO_PAD.encode(context.encode_to_vec());

    let decoded = super::context::ContextDecoder::new()
        .expect("descriptor")
        .decode_header(&encoded)
        .expect("workload context");

    assert_eq!(decoded, context);
}

struct FixedClock(i64);

impl TimeSource for FixedClock {
    fn now(&self) -> i64 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq)]
struct FixtureRequest {
    method: String,
    target_uri: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl FixtureRequest {
    fn from_vector(vector: &Value) -> Self {
        let request = &vector["request"];
        let headers = request["headers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|header| {
                let header = header.as_array().unwrap();
                (
                    header[0].as_str().unwrap().to_owned(),
                    header[1].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        Self {
            method: request["method"].as_str().unwrap().to_owned(),
            target_uri: request["target_uri"].as_str().unwrap().to_owned(),
            headers,
            body: STANDARD.decode(request["body_base64"].as_str().unwrap()).unwrap(),
        }
    }

    fn as_request(&self) -> HttpAdmissionRequest<'_> {
        HttpAdmissionRequest::new(&self.method, &self.target_uri, &self.headers, &self.body)
    }
}

fn fixture() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/connector-relay-signatures-v1.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn vector<'a>(artifact: &'a Value, name: &str) -> &'a Value {
    artifact["vectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|vector| vector["name"].as_str() == Some(name))
        .unwrap()
}

fn grant_ref(artifact: &Value) -> ConnectionGrantRef {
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

fn admitted_binding(artifact: &Value) -> AdmittedHttpBinding {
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

fn admission_with_journal(
    artifact: &Value,
    vector: &Value,
    journal: DeciderJournal<InMemoryStore>,
) -> HttpAdmission<DeciderJournal<InMemoryStore>, StaticHttpGrantResolver> {
    admission_for_binding(artifact, vector, journal, admitted_binding(artifact))
}

fn admission_for_binding(
    artifact: &Value,
    vector: &Value,
    journal: DeciderJournal<InMemoryStore>,
    binding: AdmittedHttpBinding,
) -> HttpAdmission<DeciderJournal<InMemoryStore>, StaticHttpGrantResolver> {
    admission_for_binding_with_expiry(
        artifact,
        vector,
        journal,
        binding,
        vector["grant_expires_at"].as_i64().unwrap(),
    )
}

fn admission_for_binding_with_expiry(
    artifact: &Value,
    vector: &Value,
    journal: DeciderJournal<InMemoryStore>,
    binding: AdmittedHttpBinding,
    grant_expires_at: i64,
) -> HttpAdmission<DeciderJournal<InMemoryStore>, StaticHttpGrantResolver> {
    let key = AttestedConfirmationKey::from_public_jwk(&artifact["public_jwk"]).unwrap();
    let thumbprint = Digest {
        algorithm: "sha256".to_owned(),
        value: base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(key.key_id())
            .unwrap(),
    };
    HttpAdmission::new(journal, TENANT, binding, key, &thumbprint, grant_expires_at)
        .unwrap()
        .with_clock(Arc::new(FixedClock(vector["verify_at"].as_i64().unwrap())))
}

fn admission(
    artifact: &Value,
    vector: &Value,
) -> HttpAdmission<DeciderJournal<InMemoryStore>, StaticHttpGrantResolver> {
    admission_with_journal(artifact, vector, DeciderJournal::new(InMemoryStore::new()))
}

#[tokio::test]
async fn published_signature_vectors_match_the_production_verifier() {
    let artifact = fixture();
    for vector in artifact["vectors"].as_array().unwrap() {
        let name = vector["name"].as_str().unwrap();
        let request = FixtureRequest::from_vector(vector);
        let admission = admission(&artifact, vector);
        let result = admission.verify(&request.as_request()).await;
        let expected = &vector["expected"];
        match expected["outcome"].as_str().unwrap() {
            "accept" => assert!(result.is_ok(), "{name}: {result:?}"),
            "reject" => {
                let error = result.expect_err(name);
                assert_eq!(
                    error.conformance_reason(),
                    expected["reason"].as_str().unwrap(),
                    "{name}"
                );
            }
            outcome => panic!("{name}: unknown expected outcome {outcome}"),
        }
    }
}

#[tokio::test]
async fn tampered_requests_are_refused_before_nonce_consumption() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let request = FixtureRequest::from_vector(vector);
    let admission = admission(&artifact, vector);
    let invocation = InvocationId {
        value: "fixture-invocation".to_owned(),
    };
    let key = admitted_binding(&artifact)
        .journal_key(admission.tenant(), &invocation)
        .unwrap();

    let mut tampered_body = request.clone();
    tampered_body.body[0] ^= 0xff;
    let error = admission.admit(&tampered_body.as_request(), 7).await.unwrap_err();
    assert!(matches!(
        error,
        HttpAdmissionFailure::Proof(HttpProofError::BodyDigestMismatch)
    ));
    assert_eq!(
        admission.journal().load(&key).await.unwrap().phase(),
        RelayPhase::Missing
    );

    let mut tampered_method = request.clone();
    tampered_method.method = "GET".to_owned();
    let error = admission.admit(&tampered_method.as_request(), 7).await.unwrap_err();
    assert!(matches!(
        error,
        HttpAdmissionFailure::Proof(HttpProofError::SignatureInvalid)
    ));
    assert_eq!(
        admission.journal().load(&key).await.unwrap().phase(),
        RelayPhase::Missing
    );

    let claimed = admission.admit(&request.as_request(), 7).await.unwrap();
    assert_eq!(claimed.invocation_id(), &invocation);
    assert_eq!(
        admission.journal().load(&key).await.unwrap().max_acknowledged_expiry(),
        vector["grant_expires_at"].as_i64()
    );
}

#[tokio::test]
async fn duplicate_signed_request_is_refused_durably() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let request = FixtureRequest::from_vector(vector);
    let admission = admission(&artifact, vector);

    let claimed = admission.admit(&request.as_request(), 7).await.unwrap();
    assert_eq!(claimed.invocation_id().value, "fixture-invocation");

    let duplicate = admission.admit(&request.as_request(), 7).await.unwrap_err();
    assert!(matches!(duplicate, HttpAdmissionFailure::Replay(ReplayStatus::Claimed)));
}

#[tokio::test]
async fn concurrent_duplicate_admissions_have_one_winner() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let request = FixtureRequest::from_vector(vector);
    let journal = DeciderJournal::new(InMemoryStore::new());
    let first = admission_with_journal(&artifact, vector, journal.clone());
    let second = admission_with_journal(&artifact, vector, journal);

    let first_request = request.as_request();
    let second_request = request.as_request();
    let (first, second) = tokio::join!(first.admit(&first_request, 1), second.admit(&second_request, 2));
    let admitted = [&first, &second].into_iter().filter(|result| result.is_ok()).count();
    assert_eq!(admitted, 1);
    for result in [&first, &second] {
        if let Err(error) = result {
            assert!(matches!(error, HttpAdmissionFailure::Replay(ReplayStatus::Claimed)));
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("fake failure")]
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

impl AcquisitionPort for FakeAcquisition {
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

struct FakeRevalidator;

impl HttpInvocationRevalidator for FakeRevalidator {
    type Error = FakeError;

    async fn revalidate(&self, _request: RevalidationRequest) -> Result<RevalidatedAuthority, Self::Error> {
        Ok(RevalidatedAuthority::new(1))
    }
}

struct FakeEffect {
    calls: AtomicUsize,
    seen: Mutex<Vec<FixtureRequest>>,
}

impl FakeEffect {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl<'request> HttpEffectPort<HttpAdmissionRequest<'request>> for FakeEffect {
    type Error = FakeError;

    async fn send(
        &self,
        request: PinnedHttpRequest<HttpAdmissionRequest<'request>>,
        authorization: SendAuthorization,
    ) -> Result<HttpEffectResponse, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(authorization.invocation_id(), request.invocation_id());
        assert!(
            request.credential().expect("Session credential").material().as_bearer() == Some(b"test-token".as_slice())
        );
        let request = request.request();
        self.seen.lock().unwrap().push(FixtureRequest {
            method: request.method().to_owned(),
            target_uri: request.target_uri().to_owned(),
            headers: request.headers().to_vec(),
            body: request.body().to_vec(),
        });
        Ok(HttpEffectResponse::new(200, b"provider".to_vec()))
    }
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

fn admitted_invocation(artifact: &Value, claimed: &AdmittedHttpRequest<'_>) -> AdmittedInvocation {
    claimed
        .admit_invocation(
            GrantedUse {
                session_id: SessionId {
                    value: "fixture-session".to_owned(),
                }
                .into(),
                execution_attempt_id: "attempt-1".to_owned(),
                plan_digest: Digest {
                    algorithm: "sha256".to_owned(),
                    value: vec![3; 32],
                }
                .into(),
                grant_ref: grant_ref(artifact).into(),
            },
            ConnectorCredentialUse {
                binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                    ProxyBindingRef {
                        grant_ref: grant_ref(artifact).into(),
                        binding_id: ProxyBindingId {
                            value: "fixture-binding".to_owned(),
                        }
                        .into(),
                    },
                ))),
            },
            AuditCorrelationId {
                value: "fixture-correlation".to_owned(),
            },
            AcquisitionPurpose {
                purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
            },
            AcceptanceAcknowledgement::from_durable_ack(
                "connection-proxy-audit-v1/acceptance",
                "connection-audit",
                1,
                InvocationId {
                    value: "fixture-invocation".to_owned(),
                },
                AuditCorrelationId {
                    value: "fixture-correlation".to_owned(),
                },
            )
            .unwrap(),
        )
        .unwrap()
}

fn provider_profile(binding: &AdmittedHttpBinding) -> trogonai_connections_proto::catalog::v1alpha1::ProxyProfile {
    let role = binding.binding().credential_role.as_option().unwrap().clone();
    ProxyProfile {
        api_destinations: vec![ApiDestination {
            id: binding.binding().api_destination_id.clone(),
            upstream: binding.binding().upstream.clone(),
            authentication: Some(Authentication::CredentialRole(Box::new(role.clone()))),
            ..Default::default()
        }],
        credential_injections: vec![CredentialInjection {
            role: role.into(),
            placement: Some(Placement::Bearer(Box::default())),
        }],
        transport_profile: binding.binding().transport_profile,
        ..Default::default()
    }
}

#[tokio::test]
async fn signed_request_outside_provider_restrictions_never_reaches_custody() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let request = FixtureRequest::from_vector(vector);
    let journal = DeciderJournal::new(InMemoryStore::new());
    let admission = admission_with_journal(&artifact, vector, journal.clone());
    let claimed = admission.admit(&request.as_request(), 7).await.unwrap();
    let invocation = admitted_invocation(&artifact, &claimed);
    let binding = admitted_binding(&artifact);
    let restrictions = HttpRequestRestrictions {
        rules: vec![HttpRequestRule {
            host: binding.binding().upstream.clone(),
            methods: vec![HttpMethod::HTTP_METHOD_POST.into()],
            path_prefix: "/graphql".to_owned(),
        }],
    };
    let mut profile = provider_profile(&binding);
    profile.response_policy = ResponsePolicyRef {
        policy_id: ResponsePolicyId {
            value: LINEAR_RESPONSE_POLICY_ID.to_owned(),
        }
        .into(),
        policy_digest: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::Digest {
            algorithm: "sha256".to_owned(),
            value: LINEAR_RESPONSE_POLICY_SHA256.to_vec(),
        }
        .into(),
    }
    .into();
    let effect = HttpEffect::new(
        binding.clone(),
        profile,
        vec![restrictions],
        EgressPolicy::reviewed(),
        TransportLimits::platform(),
        Arc::new(ConcurrencyBudget::default()),
    )
    .unwrap();
    let executor = JournaledHttpExecutor::new(
        journal,
        BrokerOnlyAcquisition::new(FakeAcquisition::new()),
        FakeRevalidator,
        effect,
        binding,
        TENANT,
    )
    .unwrap();

    let outcome = executor.execute_claimed(claimed, &invocation).await.unwrap();

    assert_eq!(executor.acquisition().port().calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        outcome,
        JournaledHttpOutcome::Denied(HttpInvocationDenial::InputRejected)
    );
    assert!(matches!(
        admission.admit(&request.as_request(), 7).await,
        Err(HttpAdmissionFailure::Replay(ReplayStatus::NotSent))
    ));
}

#[tokio::test]
async fn rejected_provider_response_is_durable_without_upstream_content() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = EgressHost {
        host: "127.0.0.1".to_owned(),
        port: u32::from(listener.local_addr().unwrap().port()),
    };
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(|| async { ([("content-encoding", "identity")], "fixture-body") }),
        )
        .await
        .unwrap();
    });

    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let request = FixtureRequest::from_vector(vector);
    let mut proxy = admitted_binding(&artifact).binding().clone();
    proxy.upstream = upstream.into();
    let binding = AdmittedHttpBinding::new(proxy, grant_ref(&artifact), 1).unwrap();
    let journal = DeciderJournal::new(InMemoryStore::new());
    let admission =
        admission_for_binding_with_expiry(&artifact, vector, journal.clone(), binding.clone(), 4_000_000_000);
    let claimed = admission.admit(&request.as_request(), 7).await.unwrap();
    let invocation = admitted_invocation(&artifact, &claimed);
    let key = claimed.key().clone();
    let effect = HttpEffect::new(
        binding.clone(),
        provider_profile(&binding),
        Vec::new(),
        EgressPolicy::loopback_fixture(),
        TransportLimits::platform(),
        Arc::new(ConcurrencyBudget::default()),
    )
    .unwrap();
    let executor = JournaledHttpExecutor::new(
        journal.clone(),
        BrokerOnlyAcquisition::new(FakeAcquisition::new()),
        FakeRevalidator,
        effect,
        binding,
        TENANT,
    )
    .unwrap();

    let outcome = executor.execute_claimed(claimed, &invocation).await.unwrap();
    server.abort();

    let JournaledHttpOutcome::ResponseRejected(rejection) = outcome else {
        panic!("expected the safe provider response rejection, got {outcome:?}");
    };
    assert_eq!(rejection.code(), "PROVIDER_RESPONSE_REJECTED");
    assert_eq!(rejection.status(), 502);
    let terminal = journal.load(&key).await.unwrap();
    assert_eq!(
        terminal.terminal_outcome(),
        Some(&RelayInvocationOutcome::Completed {
            result: "PROVIDER_RESPONSE_REJECTED".to_owned(),
            response_bytes: 0,
        }),
        "{outcome:?}"
    );
    assert_eq!(terminal.terminal_provider_status(), Some(200));
    assert_eq!(
        terminal.terminal_provider_bytes_read(),
        Some("fixture-body".len() as u64)
    );
    assert!(matches!(
        admission.admit(&request.as_request(), 7).await,
        Err(HttpAdmissionFailure::Replay(ReplayStatus::Completed))
    ));
}

#[tokio::test]
async fn claimed_invocation_runs_the_broker_exclusive_executor() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let request = FixtureRequest::from_vector(vector);
    let journal = DeciderJournal::new(InMemoryStore::new());
    let admission = admission_with_journal(&artifact, vector, journal.clone());

    let claimed = admission.admit(&request.as_request(), 7).await.unwrap();
    let invocation = admitted_invocation(&artifact, &claimed);
    let executor = JournaledHttpExecutor::new(
        journal,
        BrokerOnlyAcquisition::new(FakeAcquisition::new()),
        FakeRevalidator,
        FakeEffect::new(),
        admitted_binding(&artifact),
        TENANT,
    )
    .unwrap();

    let outcome = executor.execute_claimed(claimed, &invocation).await.unwrap();
    assert!(matches!(outcome, JournaledHttpOutcome::Completed(_)));
    assert_eq!(executor.effect().calls(), 1);
    assert_eq!(
        executor.effect().seen.lock().unwrap().as_slice(),
        std::slice::from_ref(&request)
    );

    let replay = admission.admit(&request.as_request(), 7).await.unwrap_err();
    assert!(matches!(replay, HttpAdmissionFailure::Replay(ReplayStatus::Completed)));
    assert_eq!(executor.effect().calls(), 1);
}

#[tokio::test]
async fn executor_refuses_a_claim_from_another_tenant() {
    let artifact = fixture();
    let vector = vector(&artifact, "valid-buffered-json-request");
    let request = FixtureRequest::from_vector(vector);
    let journal = DeciderJournal::new(InMemoryStore::new());
    let admission = admission_with_journal(&artifact, vector, journal.clone());
    let claimed = admission.admit(&request.as_request(), 7).await.unwrap();
    let invocation = admitted_invocation(&artifact, &claimed);
    let executor = JournaledHttpExecutor::new(
        journal,
        BrokerOnlyAcquisition::new(FakeAcquisition::new()),
        FakeRevalidator,
        FakeEffect::new(),
        admitted_binding(&artifact),
        "another-tenant",
    )
    .unwrap();

    let outcome = executor.execute_claimed(claimed, &invocation).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::Denied(HttpInvocationDenial::ClaimMismatch)
    );
    assert_eq!(executor.effect().calls(), 0);
}
