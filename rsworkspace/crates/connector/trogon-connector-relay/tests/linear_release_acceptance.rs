#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use trogon_decider::Terminal as _;

use async_nats::ConnectOptions;
use buffa::Message as _;
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use trogon_connector_relay::execution::journaled_http::{PinnedHttpRequest, UnknownOutcomeReason};
use trogon_connector_relay::{
    AcceptanceAcknowledgement, AcquisitionClientError, AcquisitionOutcome, AcquisitionPort, AdmittedHttpBinding,
    AdmittedInvocation, BrokerAcquisitionClient, BrokerAcquisitionConfig, BrokerOnlyAcquisition, BrokerRoute,
    BrokerServiceXkey, ClaimInvocation, DeciderJournal, ExecutorXkey, FenceOwner, HttpEffectPort, HttpEffectResponse,
    HttpInvocationDenial, HttpInvocationRevalidator, JournaledHttpExecutor, JournaledHttpOutcome,
    LinearProviderTransport, LinearReadClient, ProviderHttpResponse, RecordAcceptance, RecordSendIntent,
    RecordTerminal, RelayInvocationKey, RelayInvocationOutcome, RelayInvocationState, RelayJournal, RelayPhase,
    RevalidatedAuthority, RevalidationRequest, SendAuthorization,
};
use trogon_decider_runtime::{InMemoryStore, StreamPosition};
use trogon_nats::test_support::CoreTestServer;
use trogon_secrets_service::AdmissionLimit;
use trogon_secrets_service::broker::ports::{
    AcquisitionCustody, AdmissionLease, BrokerAdmission, CustodyDispatchOutcome, CustodyReceiptOutcome, KeyPolicy,
    KeyPolicyDecision, KeyPolicyRequest, RestoreFencePort, TenantDirectory,
};
use trogon_secrets_service::broker::runtime::{BrokerRuntime, LiveCustodyDispatch};
use trogon_secrets_service::broker_nats::serve;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, ApiDestinationId, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName,
    Digest, HttpTransportProfile, InvocationId, ProjectResourceParent, ProxyBinding, ProxyBindingId, ProxyBindingRef,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CustodyOperationRef, CustodyRequestFailure, LiveCustodyResult,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionEvidence, AcquisitionMethod, AcquisitionPurpose,
    AcquisitionRecipient, AcquisitionRef, CredentialReply, ReplaceRejectedAccess, SealedCredentialReply,
    StaticCredentialAcquisition, StaticCredentialKind, acquisition_method, acquisition_purpose,
    connector_credential_use, credential_reply,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

const SERVICE: &str = "connection-relay";
const PROJECT: &str = "execution";
const GRANT: &str = "grant-1";
const BINDING: &str = "binding-1";
const CORRELATION: &str = "correlation-1";
const OWNER_FENCE: u64 = 7;

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: ConnectionGrantId {
            value: GRANT.to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: PROJECT.to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn proxy_binding() -> ProxyBinding {
    ProxyBinding {
        binding_id: ProxyBindingId {
            value: BINDING.to_owned(),
        }
        .into(),
        relay_origin: "https://relay.example.invalid".to_owned(),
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
    }
}

fn admitted_binding() -> AdmittedHttpBinding {
    AdmittedHttpBinding::new(proxy_binding(), grant_ref(), 1).unwrap()
}

fn initial_purpose() -> AcquisitionPurpose {
    AcquisitionPurpose {
        purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
    }
}

fn replacement_purpose(original: &AcquisitionRef) -> AcquisitionPurpose {
    // The Broker fixture models the replacement generation locally. It does
    // not perform an OAuth refresh against Linear.
    AcquisitionPurpose {
        purpose: Some(acquisition_purpose::Purpose::Replacement(Box::new(
            ReplaceRejectedAccess {
                original_acquisition_ref: original.clone().into(),
                rejected_credential_generation: 1,
            },
        ))),
    }
}

fn admitted_invocation(invocation: &str, purpose: AcquisitionPurpose) -> AdmittedInvocation {
    let invocation_id = InvocationId {
        value: invocation.to_owned(),
    };
    let correlation_id = AuditCorrelationId {
        value: CORRELATION.to_owned(),
    };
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
        grant_ref: grant_ref().into(),
    };
    let credential_use = trogonai_credential_broker_proto::v1alpha1::ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
            ProxyBindingRef {
                grant_ref: grant_ref().into(),
                binding_id: ProxyBindingId {
                    value: BINDING.to_owned(),
                }
                .into(),
            },
        ))),
    };
    let acknowledgement = AcceptanceAcknowledgement::from_durable_ack(
        "connection-proxy-audit-v1/acceptance",
        "connection-audit",
        1,
        invocation_id.clone(),
        correlation_id.clone(),
    )
    .unwrap();
    AdmittedInvocation::from_acknowledged(
        granted_use,
        credential_use,
        invocation_id,
        correlation_id,
        purpose,
        acknowledgement,
    )
    .unwrap()
}

#[derive(Clone)]
struct FixtureMaterial {
    request_digest: Digest,
    generation: u64,
    token: Vec<u8>,
}

#[derive(Clone, Default)]
struct FixtureState {
    materials: Arc<Mutex<Vec<(AcquisitionRef, FixtureMaterial)>>>,
    custody_calls: Arc<AtomicUsize>,
}

impl FixtureState {
    fn insert(&self, acquisition: AcquisitionRef, material: FixtureMaterial) {
        self.materials.lock().unwrap().push((acquisition, material));
    }

    fn material(&self, acquisition: &AcquisitionRef) -> Option<FixtureMaterial> {
        self.materials
            .lock()
            .unwrap()
            .iter()
            .find(|(candidate, _)| candidate == acquisition)
            .map(|(_, material)| material.clone())
    }
}

struct FixtureAdmission {
    executor_public: String,
    state: FixtureState,
}

impl BrokerAdmission for FixtureAdmission {
    type Error = Infallible;
    type Lease = FixtureLease;

    async fn admit(
        &self,
        context: &trogon_secrets_service::broker::ports::AdmissionContext,
        request: &AcquireCredentialRequest,
    ) -> Result<trogon_secrets_service::broker::ports::AdmittedAcquisition<Self::Lease>, Self::Error> {
        let generation = match request.purpose.as_option().and_then(|purpose| purpose.purpose.as_ref()) {
            Some(acquisition_purpose::Purpose::Replacement(_)) => 2,
            _ => 1,
        };
        let request_digest = context.request_digest().cloned().expect("admitted request digest");
        self.state.insert(
            context.acquisition_ref().clone(),
            FixtureMaterial {
                request_digest: request_digest.clone(),
                generation,
                token: format!("linear-read-token-{generation}").into_bytes(),
            },
        );
        let acceptance = AcquisitionEvidence {
            r#use: request.r#use.clone(),
            granted_use: GrantedUse {
                grant_ref: grant_ref().into(),
                ..Default::default()
            }
            .into(),
            workload_use: Default::default(),
            delegated_use: Default::default(),
            connection_ref: Default::default(),
            authorization_generation: 1,
            credential_role: CredentialRoleName {
                value: "access".to_owned(),
            }
            .into(),
            destination: EgressHost {
                host: "api.linear.app".to_owned(),
                port: 443,
            }
            .into(),
            method: AcquisitionMethod {
                method: Some(acquisition_method::Method::StaticCredential(Box::new(
                    StaticCredentialAcquisition {
                        kind: StaticCredentialKind::ApiKey.into(),
                        binding_generation: 1,
                    },
                ))),
            }
            .into(),
            recipient: AcquisitionRecipient {
                principal_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::PrincipalId {
                    value: SERVICE.to_owned(),
                }
                .into(),
                registration_revision: 1,
                recovery_fence: 1,
                reply_key_sha256: Sha256::digest(self.executor_public.as_bytes()).to_vec(),
            }
            .into(),
            correlation_id: request.correlation_id.clone(),
            invocation_id: request.invocation_id.clone(),
            request_digest: request_digest.into(),
            deadline: Timestamp {
                seconds: 4_000_000_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
            purpose: request.purpose.clone(),
            permit_ref: Default::default(),
            egress_policy_ref: Default::default(),
        };
        Ok(trogon_secrets_service::broker::ports::AdmittedAcquisition {
            acceptance,
            lease: FixtureLease,
        })
    }

    async fn authorize_status(
        &self,
        _context: &trogon_secrets_service::broker::ports::AdmissionContext,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn reauthorize(
        &self,
        _context: &trogon_secrets_service::broker::ports::AdmissionContext,
        _lease: &Self::Lease,
        _acceptance: &AcquisitionEvidence,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct FixtureLease;

impl AdmissionLease for FixtureLease {
    type Error = Infallible;

    fn require_live(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_secs(60)
    }
}

struct FixtureCustody {
    broker_xkey: XKey,
    executor_public: String,
    state: FixtureState,
}

impl AcquisitionCustody for FixtureCustody {
    type Error = Infallible;

    async fn dispatch(&self, dispatch: LiveCustodyDispatch<'_>) -> Result<CustodyDispatchOutcome, Self::Error> {
        self.state.custody_calls.fetch_add(1, Ordering::SeqCst);
        let operation = dispatch.operation().clone();
        let acquisition_ref = operation
            .acquisition_ref
            .as_option()
            .cloned()
            .expect("custody acquisition reference");
        let Some(material) = self.state.material(&acquisition_ref) else {
            return Ok(CustodyDispatchOutcome::RequestFailure(
                CustodyRequestFailure::CUSTODY_REQUEST_FAILURE_DENIED,
            ));
        };
        let metadata = AcquiredAccessMetadata {
            credential_generation: material.generation,
            provider_expiry: AccessExpiry {
                evidence: Some(Evidence::Unknown(Box::default())),
            }
            .into(),
            valid_until: Timestamp {
                seconds: 4_000_000_000,
                nanos: 0,
                ..Default::default()
            }
            .into(),
        };
        let reply = CredentialReply {
            acquisition_ref: MessageField::some(acquisition_ref),
            request_digest: MessageField::some(material.request_digest),
            access_metadata: MessageField::some(metadata.clone()),
            credential: Some(credential_reply::Credential::AccessCredential(material.token)),
        };
        let recipient = XKey::from_public_key(&self.executor_public).unwrap();
        let sealed = self.broker_xkey.seal(&reply.encode_to_vec(), &recipient).unwrap();
        Ok(CustodyDispatchOutcome::Acquired(LiveCustodyResult {
            operation: MessageField::some(operation),
            access_metadata: MessageField::some(metadata),
            credential: MessageField::some(SealedCredentialReply {
                xkey_sealed_reply: sealed,
            }),
        }))
    }

    async fn receipt(&self, _operation: &CustodyOperationRef) -> Result<CustodyReceiptOutcome, Self::Error> {
        Ok(CustodyReceiptOutcome::Unobserved)
    }
}

struct FixtureKeyPolicy;

impl KeyPolicy for FixtureKeyPolicy {
    type Error = Infallible;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        Ok(KeyPolicyDecision::Eligible)
    }
}

struct FixtureTenants {
    tenant: String,
}

impl TenantDirectory for FixtureTenants {
    type Error = Infallible;

    async fn tenant_node(&self, _tenant: &trogon_secrets_service::TenantAccount) -> Result<NodeId, Self::Error> {
        Ok(NodeId {
            value: self.tenant.clone(),
        })
    }
}

struct FixtureFence;

impl RestoreFencePort for FixtureFence {
    type Error = Infallible;

    async fn current(&self) -> Result<u64, Self::Error> {
        Ok(1)
    }
}

#[derive(Clone)]
struct SharedBroker {
    client: Arc<BrokerAcquisitionClient<async_nats::Client>>,
}

impl SharedBroker {
    async fn acquire_outcome(&self, request: &AcquireCredentialRequest) -> AcquisitionOutcome {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match self.client.acquire(request.clone()).await {
                    Ok(outcome) => return outcome,
                    Err(AcquisitionClientError::Transport(error))
                        if error.kind() == async_nats::RequestErrorKind::NoResponders =>
                    {
                        tokio::task::yield_now().await;
                    }
                    Err(error) => panic!("broker acquisition failed: {error}"),
                }
            }
        })
        .await
        .unwrap()
    }
}

impl AcquisitionPort for SharedBroker {
    type Error = AcquisitionClientError<async_nats::client::RequestError>;

    async fn acquire(&self, request: AcquireCredentialRequest) -> Result<AcquisitionOutcome, Self::Error> {
        loop {
            match self.client.acquire(request.clone()).await {
                Ok(outcome) => return Ok(outcome),
                Err(AcquisitionClientError::Transport(error))
                    if error.kind() == async_nats::RequestErrorKind::NoResponders =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

struct TestBed {
    _nats: CoreTestServer,
    broker: SharedBroker,
    tenant: String,
    state: FixtureState,
    shutdown: CancellationToken,
    serving: tokio::task::JoinHandle<()>,
}

impl TestBed {
    async fn start() -> Self {
        let nats = CoreTestServer::start().await;
        let server = ConnectOptions::new().connect(nats.address()).await.unwrap();
        let tenant = KeyPair::new_account().public_key();
        let broker_xkey = XKey::new();
        let executor_xkey = ExecutorXkey::generate();
        let state = FixtureState::default();
        let runtime = BrokerRuntime::new(
            InMemoryStore::new(),
            FixtureAdmission {
                executor_public: executor_xkey.public_key(),
                state: state.clone(),
            },
            FixtureCustody {
                broker_xkey: broker_xkey.clone(),
                executor_public: executor_xkey.public_key(),
                state: state.clone(),
            },
            FixtureKeyPolicy,
            FixtureTenants { tenant: tenant.clone() },
            FixtureFence,
        );
        let shutdown = CancellationToken::new();
        let serving = tokio::spawn({
            let shutdown = shutdown.clone();
            async move {
                serve(server, Arc::new(runtime), AdmissionLimit::default(), shutdown)
                    .await
                    .unwrap();
            }
        });
        let executor = ConnectOptions::new()
            .custom_inbox_prefix(format!("_INBOX.{tenant}.service.{SERVICE}"))
            .connect(nats.address())
            .await
            .unwrap();
        let route = BrokerRoute::new(&tenant, SERVICE).unwrap();
        let config = BrokerAcquisitionConfig::new(
            route,
            BrokerServiceXkey::from_public_key(&broker_xkey.public_key()).unwrap(),
            executor_xkey,
            Duration::from_secs(5),
        )
        .unwrap();
        let broker = SharedBroker {
            client: Arc::new(BrokerAcquisitionClient::new(executor, config)),
        };
        Self {
            _nats: nats,
            broker,
            tenant,
            state,
            shutdown,
            serving,
        }
    }

    fn custody_calls(&self) -> usize {
        self.state.custody_calls.load(Ordering::SeqCst)
    }

    async fn shutdown(self) {
        self.shutdown.cancel();
        self.serving.await.unwrap();
    }
}

#[derive(Debug, thiserror::Error)]
#[error("local acceptance fixture failure")]
struct FixtureError;

struct FixtureLinear;

impl LinearProviderTransport for FixtureLinear {
    type Error = Infallible;

    async fn post_graphql(&self, bearer: &[u8], query: &'static str) -> Result<ProviderHttpResponse, Self::Error> {
        assert_eq!(bearer, b"linear-read-token-1");
        assert_eq!(query, trogon_connector_relay::LINEAR_IDENTITY_QUERY);
        Ok(ProviderHttpResponse::new(
            200,
            br#"{"data":{"viewer":{"id":"viewer-1","organization":{"id":"org-1"}}}}"#.to_vec(),
        ))
    }
}

#[derive(Clone, Debug, PartialEq)]
struct SeenRead {
    generation: u64,
    acquisition_ref: AcquisitionRef,
    bearer: Vec<u8>,
}

struct LinearEffect {
    linear: LinearReadClient<FixtureLinear>,
    fail_after_read: bool,
    calls: AtomicUsize,
    seen: Mutex<Vec<SeenRead>>,
}

impl LinearEffect {
    fn new(fail_after_read: bool) -> Self {
        Self {
            linear: LinearReadClient::new(FixtureLinear),
            fail_after_read,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

struct LinearReadRequest;

impl HttpEffectPort<LinearReadRequest> for LinearEffect {
    type Error = FixtureError;

    async fn send(
        &self,
        request: PinnedHttpRequest<LinearReadRequest>,
        _authorization: SendAuthorization,
    ) -> Result<HttpEffectResponse, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let credential = request.credential().ok_or(FixtureError)?;
        let identity = self.linear.read_identity(credential).await.map_err(|_| FixtureError)?;
        self.seen.lock().unwrap().push(SeenRead {
            generation: credential.credential_generation(),
            acquisition_ref: credential.acquisition_ref().clone(),
            bearer: credential.material().as_bearer().unwrap_or_default().to_vec(),
        });
        if self.fail_after_read {
            return Err(FixtureError);
        }
        let body = serde_json::to_vec(&serde_json::json!({
            "data": {
                "viewer": {
                    "id": identity.viewer_id(),
                    "organization": { "id": identity.organization_id() },
                }
            }
        }))
        .unwrap();
        Ok(HttpEffectResponse::new(200, body))
    }
}

struct StaticRevalidator {
    generation: u64,
}

impl StaticRevalidator {
    const fn new(generation: u64) -> Self {
        Self { generation }
    }
}

impl HttpInvocationRevalidator for StaticRevalidator {
    type Error = FixtureError;

    async fn revalidate(&self, _request: RevalidationRequest) -> Result<RevalidatedAuthority, Self::Error> {
        Ok(RevalidatedAuthority::new(self.generation))
    }
}

struct LostSendIntentAck<J> {
    inner: J,
}

impl<J> LostSendIntentAck<J> {
    const fn new(inner: J) -> Self {
        Self { inner }
    }
}

#[derive(Debug, thiserror::Error)]
enum LostAckError<E>
where
    E: std::error::Error + 'static,
{
    #[error("inner journal failed")]
    Inner(#[source] E),
    #[error("injected lost acknowledgement")]
    Injected,
}

impl<J> RelayJournal for LostSendIntentAck<J>
where
    J: RelayJournal,
{
    type Error = LostAckError<J::Error>;

    async fn claim(&self, command: ClaimInvocation) -> Result<(), Self::Error> {
        self.inner.claim(command).await.map_err(LostAckError::Inner)
    }

    async fn fence_owner(&self, command: FenceOwner) -> Result<(), Self::Error> {
        self.inner.fence_owner(command).await.map_err(LostAckError::Inner)
    }

    async fn record_acceptance(&self, command: RecordAcceptance) -> Result<(), Self::Error> {
        self.inner.record_acceptance(command).await.map_err(LostAckError::Inner)
    }

    async fn record_send_intent(&self, command: RecordSendIntent) -> Result<StreamPosition, Self::Error> {
        self.inner
            .record_send_intent(command)
            .await
            .map_err(LostAckError::Inner)?;
        Err(LostAckError::Injected)
    }

    async fn record_terminal(&self, command: RecordTerminal) -> Result<(), Self::Error> {
        self.inner.record_terminal(command).await.map_err(LostAckError::Inner)
    }

    async fn load(&self, key: &RelayInvocationKey) -> Result<RelayInvocationState, Self::Error> {
        self.inner.load(key).await.map_err(LostAckError::Inner)
    }
}

fn executor<J, A, E>(
    journal: J,
    broker: SharedBroker,
    revalidator: A,
    effect: E,
    tenant: &str,
) -> JournaledHttpExecutor<J, SharedBroker, A, E> {
    JournaledHttpExecutor::new(
        journal,
        BrokerOnlyAcquisition::new(broker),
        revalidator,
        effect,
        admitted_binding(),
        tenant,
    )
    .unwrap()
}

fn journal_key(tenant: &str, invocation: &str) -> RelayInvocationKey {
    RelayInvocationKey::new(tenant, PROJECT, GRANT, invocation).unwrap()
}

#[tokio::test]
async fn authorized_linear_read_recovers_a_lost_reply_then_simulates_refresh_without_replaying_it() {
    let bed = TestBed::start().await;
    let exec = executor(
        DeciderJournal::new(InMemoryStore::new()),
        bed.broker.clone(),
        StaticRevalidator::new(1),
        LinearEffect::new(false),
        &bed.tenant,
    );
    let initial = admitted_invocation("linear-read-1", initial_purpose());

    let outcome = exec.execute(&initial, LinearReadRequest, OWNER_FENCE).await.unwrap();
    let JournaledHttpOutcome::Completed(response) = outcome else {
        panic!("expected the authorized Linear read to complete");
    };
    assert_eq!(response.status(), 200);
    assert_eq!(exec.effect().calls(), 1);
    let seen = exec.effect().seen.lock().unwrap()[0].clone();
    assert_eq!(seen.generation, 1);
    assert_eq!(seen.bearer, b"linear-read-token-1");
    assert_eq!(bed.custody_calls(), 1);

    let duplicate = bed.broker.acquire_outcome(&initial.to_request()).await;
    assert!(matches!(duplicate, AcquisitionOutcome::Status(_)));
    assert_eq!(bed.custody_calls(), 1);

    let replacement = admitted_invocation("linear-refresh-1", replacement_purpose(&seen.acquisition_ref));
    let refreshed = bed.broker.acquire_outcome(&replacement.to_request()).await;
    let AcquisitionOutcome::Credential(refreshed) = refreshed else {
        panic!("expected refreshed credential material");
    };
    assert_eq!(refreshed.credential_generation(), 2);
    assert_eq!(
        refreshed.material().as_bearer(),
        Some(b"linear-read-token-2".as_slice())
    );
    assert_eq!(exec.effect().calls(), 1);

    let replay = exec.execute(&initial, LinearReadRequest, OWNER_FENCE).await.unwrap();
    assert_eq!(
        replay,
        JournaledHttpOutcome::Replay(trogon_connector_relay::ReplayStatus::Completed)
    );
    assert_eq!(exec.effect().calls(), 1);
    bed.shutdown().await;
}

#[tokio::test]
async fn withdrawal_after_acquisition_records_not_sent_without_a_provider_effect() {
    let bed = TestBed::start().await;
    let exec = executor(
        DeciderJournal::new(InMemoryStore::new()),
        bed.broker.clone(),
        StaticRevalidator::new(2),
        LinearEffect::new(false),
        &bed.tenant,
    );
    let invocation = admitted_invocation("linear-withdrawn-1", initial_purpose());

    let outcome = exec.execute(&invocation, LinearReadRequest, OWNER_FENCE).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::Denied(HttpInvocationDenial::GenerationSuperseded { admitted: 1, live: 2 })
    );
    assert_eq!(exec.effect().calls(), 0);
    assert!(exec.effect().seen.lock().unwrap().is_empty());
    assert_eq!(bed.custody_calls(), 1);
    let state = exec
        .journal()
        .load(&journal_key(&bed.tenant, "linear-withdrawn-1"))
        .await
        .unwrap();
    assert_eq!(state.phase(), RelayPhase::NotSent);
    bed.shutdown().await;
}

#[tokio::test]
async fn lost_send_intent_reply_is_unknown_and_never_reaches_the_provider() {
    let bed = TestBed::start().await;
    let journal = LostSendIntentAck::new(DeciderJournal::new(InMemoryStore::new()));
    let exec = executor(
        journal,
        bed.broker.clone(),
        StaticRevalidator::new(1),
        LinearEffect::new(false),
        &bed.tenant,
    );
    let invocation = admitted_invocation("linear-lost-ack-1", initial_purpose());

    let outcome = exec.execute(&invocation, LinearReadRequest, OWNER_FENCE).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::OutcomeUnknown(UnknownOutcomeReason::SendIntentAcknowledgementLost)
    );
    assert_eq!(exec.effect().calls(), 0);
    assert!(exec.effect().seen.lock().unwrap().is_empty());
    assert_eq!(bed.custody_calls(), 1);
    let state = exec
        .journal()
        .load(&journal_key(&bed.tenant, "linear-lost-ack-1"))
        .await
        .unwrap();
    assert_eq!(state.phase(), RelayPhase::OutcomeUnknown);

    let replay = exec.execute(&invocation, LinearReadRequest, OWNER_FENCE).await.unwrap();
    assert_eq!(
        replay,
        JournaledHttpOutcome::Replay(trogon_connector_relay::ReplayStatus::OutcomeUnknown)
    );
    assert_eq!(exec.effect().calls(), 0);
    bed.shutdown().await;
}

#[tokio::test]
async fn uncertain_send_is_terminal_and_never_retried() {
    let bed = TestBed::start().await;
    let exec = executor(
        DeciderJournal::new(InMemoryStore::new()),
        bed.broker.clone(),
        StaticRevalidator::new(1),
        LinearEffect::new(true),
        &bed.tenant,
    );
    let invocation = admitted_invocation("linear-uncertain-1", initial_purpose());

    let outcome = exec.execute(&invocation, LinearReadRequest, OWNER_FENCE).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::OutcomeUnknown(UnknownOutcomeReason::ProviderEffectUncertain)
    );
    assert_eq!(exec.effect().calls(), 1);
    assert_eq!(exec.effect().seen.lock().unwrap().len(), 1);
    assert_eq!(bed.custody_calls(), 1);
    let state = exec
        .journal()
        .load(&journal_key(&bed.tenant, "linear-uncertain-1"))
        .await
        .unwrap();
    assert_eq!(state.phase(), RelayPhase::OutcomeUnknown);
    assert!(matches!(
        state.terminal_outcome(),
        Some(RelayInvocationOutcome::OutcomeUnknown { .. })
    ));

    let replay = exec.execute(&invocation, LinearReadRequest, OWNER_FENCE).await.unwrap();
    assert_eq!(
        replay,
        JournaledHttpOutcome::Replay(trogon_connector_relay::ReplayStatus::OutcomeUnknown)
    );
    assert_eq!(exec.effect().calls(), 1);
    assert_eq!(exec.effect().seen.lock().unwrap().len(), 1);
    bed.shutdown().await;
}
