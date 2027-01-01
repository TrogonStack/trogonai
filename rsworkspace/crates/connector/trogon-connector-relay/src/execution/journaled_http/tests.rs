#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod storage_redirect_tests;
mod stream_deadlines_tests;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use nkeys::XKey;
use trogon_decider_runtime::{InMemoryStore, StreamPosition};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence as AccessExpiryEvidence;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, ApiDestinationId, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName,
    Digest, HttpTransportProfile, InvocationId, ProjectResourceParent, ProxyBinding, ProxyBindingId, ProxyBindingRef,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionId, AcquisitionPurpose, AcquisitionRef,
    ConnectorCredentialUse, CredentialReply, SealedCredentialReply, acquisition_purpose, connector_credential_use,
    credential_reply,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::*;
use crate::acquisition::{AcquisitionOutcome, BrokerServiceXkey, ExecutorXkey, RequestDigest, VerifiedCredential};
use crate::execution::{AcceptanceAcknowledgement, AcquisitionPort};
use crate::journal::{DeciderJournal, FenceOwner, RelayJournal};

const TENANT: &str = "tenant-1";
const PROJECT: &str = "project-1";
const GRANT: &str = "grant-1";
const BINDING: &str = "binding-1";
const INVOCATION: &str = "invocation-1";
const CORRELATION: &str = "correlation-1";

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

#[test]
fn grant_projects_have_distinct_journal_streams() {
    let mut other_grant = grant_ref();
    other_grant.resource_parent = ProjectResourceParent {
        project_id: ProjectId {
            value: "other-project".to_owned(),
        }
        .into(),
    }
    .into();
    let other = AdmittedHttpBinding::new(proxy_binding(), other_grant, 1).unwrap();
    let invocation = InvocationId {
        value: INVOCATION.to_owned(),
    };
    let first = admitted_binding().journal_key(TENANT, &invocation).unwrap();
    let second = other.journal_key(TENANT, &invocation).unwrap();
    assert_ne!(first.stream_id(), second.stream_id());
}

fn granted_use() -> GrantedUse {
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
        grant_ref: grant_ref().into(),
    }
}

fn http_use(binding_id: &str) -> ConnectorCredentialUse {
    ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
            ProxyBindingRef {
                grant_ref: grant_ref().into(),
                binding_id: ProxyBindingId {
                    value: binding_id.to_owned(),
                }
                .into(),
            },
        ))),
    }
}

fn admitted_invocation_with_binding(binding_id: &str) -> AdmittedInvocation {
    AdmittedInvocation::from_acknowledged(
        granted_use(),
        http_use(binding_id),
        InvocationId {
            value: INVOCATION.to_owned(),
        },
        AuditCorrelationId {
            value: CORRELATION.to_owned(),
        },
        AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        },
        AcceptanceAcknowledgement::from_durable_ack(
            "connection-proxy-audit-v1/acceptance",
            "connection-audit",
            1,
            InvocationId {
                value: INVOCATION.to_owned(),
            },
            AuditCorrelationId {
                value: CORRELATION.to_owned(),
            },
        )
        .unwrap(),
    )
    .unwrap()
}

fn admitted_invocation() -> AdmittedInvocation {
    admitted_invocation_with_binding(BINDING)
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
                value: PROJECT.to_owned(),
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
#[error("fake failure")]
struct FakeError;

struct FakeAcquisition {
    credential: Mutex<Option<VerifiedCredential>>,
    calls: AtomicUsize,
    fail: bool,
}

impl FakeAcquisition {
    fn new() -> Self {
        Self {
            credential: Mutex::new(Some(credential())),
            calls: AtomicUsize::new(0),
            fail: false,
        }
    }

    fn failing() -> Self {
        Self {
            credential: Mutex::new(None),
            calls: AtomicUsize::new(0),
            fail: true,
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl AcquisitionPort for FakeAcquisition {
    type Error = FakeError;

    async fn acquire(&self, _request: AcquireCredentialRequest) -> Result<AcquisitionOutcome, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            return Err(FakeError);
        }
        self.credential
            .lock()
            .unwrap()
            .take()
            .map(AcquisitionOutcome::Credential)
            .ok_or(FakeError)
    }
}

struct FakeRevalidator {
    generation: u64,
    fail: bool,
    calls: AtomicUsize,
    seen: Mutex<Vec<RevalidationRequest>>,
}

impl FakeRevalidator {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            fail: false,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn failing() -> Self {
        Self {
            generation: 0,
            fail: true,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
        }
    }
}

impl HttpInvocationRevalidator for FakeRevalidator {
    type Error = FakeError;

    async fn revalidate(&self, request: RevalidationRequest) -> Result<RevalidatedAuthority, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(request);
        if self.fail {
            Err(FakeError)
        } else {
            Ok(RevalidatedAuthority::new(self.generation))
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TestRequest {
    path: String,
    body: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SeenEffect {
    invocation: String,
    binding: String,
    generation: u64,
    owner_fence: u64,
    send_intent_position: u64,
    path: String,
    credential: Option<Vec<u8>>,
}

struct FakeEffect {
    calls: AtomicUsize,
    fail: bool,
    response: Mutex<Option<HttpEffectResponse>>,
    seen: Mutex<Vec<SeenEffect>>,
}

impl FakeEffect {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail: false,
            response: Mutex::new(None),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn failing() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail: true,
            response: Mutex::new(None),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl HttpEffectPort<TestRequest> for FakeEffect {
    type Error = FakeError;

    fn request_facts(&self, request: &TestRequest) -> Option<HttpRequestFacts> {
        Some(HttpRequestFacts::new(
            if request.body.is_empty() { "GET" } else { "POST" },
            format!("https://relay.example.invalid/v1/connection-proxy{}", request.path),
        ))
    }

    async fn send(
        &self,
        request: PinnedHttpRequest<TestRequest>,
        authorization: SendAuthorization,
    ) -> Result<HttpEffectResponse, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(authorization.invocation_id(), request.invocation_id());
        assert_eq!(authorization.owner_fence(), request.owner_fence());
        self.seen.lock().unwrap().push(SeenEffect {
            invocation: request.invocation_id().value.clone(),
            binding: request.binding_id().value.clone(),
            generation: request.authorization_generation(),
            owner_fence: request.owner_fence(),
            send_intent_position: authorization.stream_position().as_u64(),
            path: request.request().path.clone(),
            credential: request
                .credential()
                .map(|credential| credential.material().as_bearer().unwrap().to_vec()),
        });
        if self.fail {
            return Err(FakeError);
        }
        Ok(self
            .response
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| HttpEffectResponse::new(200, b"provider".to_vec())))
    }
}

struct FaultyJournal<J> {
    inner: J,
    terminal_delay: Option<std::time::Duration>,
    fail_acceptance_after_commit: AtomicBool,
    fail_send_intent_after_commit: AtomicBool,
    fail_terminal_after_commit: AtomicBool,
    fence_after_send_intent: AtomicBool,
}

impl<J> FaultyJournal<J> {
    fn new(inner: J) -> Self {
        Self {
            inner,
            terminal_delay: None,
            fail_acceptance_after_commit: AtomicBool::new(false),
            fail_send_intent_after_commit: AtomicBool::new(false),
            fail_terminal_after_commit: AtomicBool::new(false),
            fence_after_send_intent: AtomicBool::new(false),
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum FaultyJournalError<E>
where
    E: std::error::Error + 'static,
{
    #[error("inner journal failed")]
    Inner(#[source] E),
    #[error("injected lost acknowledgement")]
    Injected,
}

impl<J> RelayJournal for FaultyJournal<J>
where
    J: RelayJournal,
{
    type Error = FaultyJournalError<J::Error>;

    async fn claim(&self, command: ClaimInvocation) -> Result<(), Self::Error> {
        self.inner.claim(command).await.map_err(FaultyJournalError::Inner)
    }

    async fn record_acceptance(&self, command: RecordAcceptance) -> Result<(), Self::Error> {
        self.inner
            .record_acceptance(command)
            .await
            .map_err(FaultyJournalError::Inner)?;
        if self.fail_acceptance_after_commit.load(Ordering::SeqCst) {
            Err(FaultyJournalError::Injected)
        } else {
            Ok(())
        }
    }

    async fn record_send_intent(&self, command: RecordSendIntent) -> Result<StreamPosition, Self::Error> {
        let key = command.key().clone();
        let position = self
            .inner
            .record_send_intent(command)
            .await
            .map_err(FaultyJournalError::Inner)?;
        if self.fence_after_send_intent.load(Ordering::SeqCst) {
            self.inner
                .fence_owner(FenceOwner::new(key, 99).unwrap())
                .await
                .map_err(FaultyJournalError::Inner)?;
        }
        if self.fail_send_intent_after_commit.load(Ordering::SeqCst) {
            Err(FaultyJournalError::Injected)
        } else {
            Ok(position)
        }
    }

    async fn fence_owner(&self, command: FenceOwner) -> Result<(), Self::Error> {
        self.inner.fence_owner(command).await.map_err(FaultyJournalError::Inner)
    }

    async fn record_terminal(&self, command: RecordTerminal) -> Result<(), Self::Error> {
        if let Some(delay) = self.terminal_delay {
            tokio::time::sleep(delay).await;
        }
        self.inner
            .record_terminal(command)
            .await
            .map_err(FaultyJournalError::Inner)?;
        if self.fail_terminal_after_commit.load(Ordering::SeqCst) {
            Err(FaultyJournalError::Injected)
        } else {
            Ok(())
        }
    }

    async fn load(&self, key: &RelayInvocationKey) -> Result<RelayInvocationState, Self::Error> {
        self.inner.load(key).await.map_err(FaultyJournalError::Inner)
    }
}

fn executor<J, A, E>(
    journal: J,
    acquisition: FakeAcquisition,
    revalidator: A,
    effect: E,
) -> JournaledHttpExecutor<J, FakeAcquisition, A, E> {
    JournaledHttpExecutor::new(
        journal,
        BrokerOnlyAcquisition::new(acquisition),
        revalidator,
        effect,
        admitted_binding(),
        TENANT,
    )
    .unwrap()
}

fn request() -> TestRequest {
    TestRequest {
        path: "/issues".to_owned(),
        body: b"{}".to_vec(),
    }
}

#[tokio::test]
async fn completes_one_effect_and_replays_safe_status() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::Completed(HttpEffectResponse::new(200, b"provider".to_vec()))
    );

    {
        let seen = exec.effect().seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].invocation, INVOCATION);
        assert_eq!(seen[0].binding, BINDING);
        assert_eq!(seen[0].generation, 1);
        assert_eq!(seen[0].owner_fence, 7);
        assert_eq!(seen[0].send_intent_position, 3);
        assert_eq!(seen[0].path, "/issues");
        assert_eq!(seen[0].credential.as_deref(), Some(b"test-token".as_slice()));
    }

    let replay = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(replay, JournaledHttpOutcome::Replay(ReplayStatus::Completed));
    assert_eq!(exec.effect().calls(), 1);
    assert_eq!(exec.acquisition().port().calls(), 1);
}

#[tokio::test]
async fn concurrent_duplicate_invocations_have_one_winner() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let first = executor(
        journal.clone(),
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );
    let second = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );
    let invocation = admitted_invocation();

    let (first_outcome, second_outcome) = tokio::join!(
        first.execute(&invocation, request(), 1),
        second.execute(&invocation, request(), 2),
    );
    let first_outcome = first_outcome.unwrap();
    let second_outcome = second_outcome.unwrap();

    let completed = [&first_outcome, &second_outcome]
        .into_iter()
        .filter(|outcome| matches!(outcome, JournaledHttpOutcome::Completed(_)))
        .count();
    assert_eq!(completed, 1);
    assert!(matches!(
        first_outcome,
        JournaledHttpOutcome::Completed(_) | JournaledHttpOutcome::Replay(_)
    ));
    assert!(matches!(
        second_outcome,
        JournaledHttpOutcome::Completed(_) | JournaledHttpOutcome::Replay(_)
    ));
    assert_eq!(first.effect().calls() + second.effect().calls(), 1);
    assert_eq!(
        first.acquisition().port().calls() + second.acquisition().port().calls(),
        1
    );
}

#[tokio::test]
async fn lost_send_intent_ack_never_authorizes_the_effect() {
    let journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.fail_send_intent_after_commit.store(true, Ordering::SeqCst);
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::OutcomeUnknown(UnknownOutcomeReason::SendIntentAcknowledgementLost)
    );
    assert_eq!(exec.effect().calls(), 0);

    let key = exec
        .binding()
        .unwrap()
        .journal_key(
            TENANT,
            &InvocationId {
                value: INVOCATION.to_owned(),
            },
        )
        .unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::OutcomeUnknown);
}

#[tokio::test]
async fn lost_send_intent_ack_replays_without_a_second_effect() {
    let journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.fail_send_intent_after_commit.store(true, Ordering::SeqCst);
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::OutcomeUnknown(UnknownOutcomeReason::SendIntentAcknowledgementLost)
    );
    assert_eq!(exec.effect().calls(), 0);

    let replay = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(replay, JournaledHttpOutcome::Replay(ReplayStatus::OutcomeUnknown));
    assert_eq!(exec.effect().calls(), 0);
    assert_eq!(exec.acquisition().port().calls(), 1);
}

#[tokio::test]
async fn lost_acceptance_ack_records_not_sent_without_acquisition() {
    let journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.fail_acceptance_after_commit.store(true, Ordering::SeqCst);
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::NotSent(NotSentReason::AcceptanceNotAcknowledged)
    );
    assert_eq!(exec.effect().calls(), 0);
    assert_eq!(exec.acquisition().port().calls(), 0);

    let key = exec
        .binding()
        .unwrap()
        .journal_key(
            TENANT,
            &InvocationId {
                value: INVOCATION.to_owned(),
            },
        )
        .unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::NotSent);
}

#[tokio::test]
async fn lost_acceptance_ack_replays_without_acquisition_or_effect() {
    let journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.fail_acceptance_after_commit.store(true, Ordering::SeqCst);
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::NotSent(NotSentReason::AcceptanceNotAcknowledged)
    );

    let replay = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(replay, JournaledHttpOutcome::Replay(ReplayStatus::NotSent));
    assert_eq!(exec.effect().calls(), 0);
    assert_eq!(exec.acquisition().port().calls(), 0);
}

#[tokio::test]
async fn lost_terminal_ack_returns_the_response_only_when_terminal_is_durable() {
    let journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.fail_terminal_after_commit.store(true, Ordering::SeqCst);
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::Completed(HttpEffectResponse::new(200, b"provider".to_vec()))
    );
    assert_eq!(exec.effect().calls(), 1);

    let key = exec
        .binding()
        .unwrap()
        .journal_key(
            TENANT,
            &InvocationId {
                value: INVOCATION.to_owned(),
            },
        )
        .unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::Completed);
}

#[tokio::test]
async fn lost_terminal_ack_replays_without_a_second_effect() {
    let journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.fail_terminal_after_commit.store(true, Ordering::SeqCst);
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert!(matches!(outcome, JournaledHttpOutcome::Completed(_)));
    assert_eq!(exec.effect().calls(), 1);

    let replay = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(replay, JournaledHttpOutcome::Replay(ReplayStatus::Completed));
    assert_eq!(exec.effect().calls(), 1);
}

#[tokio::test]
async fn generation_mismatch_denies_before_the_effect() {
    let exec = executor(
        DeciderJournal::new(InMemoryStore::new()),
        FakeAcquisition::new(),
        FakeRevalidator::new(2),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::Denied(HttpInvocationDenial::GenerationSuperseded { admitted: 1, live: 2 })
    );
    assert_eq!(exec.effect().calls(), 0);
    assert_eq!(exec.acquisition().port().calls(), 1);
    assert_eq!(exec.revalidator().seen.lock().unwrap()[0].authorization_generation(), 1);

    let key = exec
        .binding()
        .unwrap()
        .journal_key(
            TENANT,
            &InvocationId {
                value: INVOCATION.to_owned(),
            },
        )
        .unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::NotSent);
}

#[tokio::test]
async fn revalidation_failure_denies_before_the_effect() {
    let exec = executor(
        DeciderJournal::new(InMemoryStore::new()),
        FakeAcquisition::new(),
        FakeRevalidator::failing(),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::Denied(HttpInvocationDenial::AuthorityUnavailable)
    );
    assert_eq!(exec.effect().calls(), 0);
}

#[tokio::test]
async fn acquisition_failure_records_not_sent_without_the_effect() {
    let exec = executor(
        DeciderJournal::new(InMemoryStore::new()),
        FakeAcquisition::failing(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::NotSent(NotSentReason::CredentialUnavailable)
    );
    assert_eq!(exec.effect().calls(), 0);
    assert_eq!(exec.revalidator().calls.load(Ordering::SeqCst), 0);

    let key = exec
        .binding()
        .unwrap()
        .journal_key(
            TENANT,
            &InvocationId {
                value: INVOCATION.to_owned(),
            },
        )
        .unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::NotSent);
}

#[tokio::test]
async fn admission_denial_does_not_touch_the_journal() {
    let exec = executor(
        DeciderJournal::new(InMemoryStore::new()),
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec
        .execute(&admitted_invocation_with_binding("other-binding"), request(), 7)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::Denied(HttpInvocationDenial::Admission(AdmissionError::BindingMismatch))
    );
    assert_eq!(exec.effect().calls(), 0);
    assert_eq!(exec.acquisition().port().calls(), 0);

    let key = exec
        .binding()
        .unwrap()
        .journal_key(
            TENANT,
            &InvocationId {
                value: INVOCATION.to_owned(),
            },
        )
        .unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::Missing);
}

#[tokio::test]
async fn effect_failure_is_unknown_and_never_retried() {
    let exec = executor(
        DeciderJournal::new(InMemoryStore::new()),
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::failing(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::OutcomeUnknown(UnknownOutcomeReason::ProviderEffectUncertain)
    );
    assert_eq!(exec.effect().calls(), 1);

    let key = exec
        .binding()
        .unwrap()
        .journal_key(
            TENANT,
            &InvocationId {
                value: INVOCATION.to_owned(),
            },
        )
        .unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::OutcomeUnknown);
}

#[tokio::test]
async fn uncertain_provider_effect_replays_without_a_second_effect() {
    let exec = executor(
        DeciderJournal::new(InMemoryStore::new()),
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::failing(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(
        outcome,
        JournaledHttpOutcome::OutcomeUnknown(UnknownOutcomeReason::ProviderEffectUncertain)
    );
    assert_eq!(exec.effect().calls(), 1);

    let replay = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(replay, JournaledHttpOutcome::Replay(ReplayStatus::OutcomeUnknown));
    assert_eq!(exec.effect().calls(), 1);
}

#[tokio::test]
async fn replaced_owner_after_send_intent_never_authorizes_the_effect() {
    let journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.fence_after_send_intent.store(true, Ordering::SeqCst);
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 7).await.unwrap();
    assert_eq!(outcome, JournaledHttpOutcome::Replay(ReplayStatus::SendIntent));
    assert_eq!(exec.effect().calls(), 0);

    let key = exec
        .binding()
        .unwrap()
        .journal_key(
            TENANT,
            &InvocationId {
                value: INVOCATION.to_owned(),
            },
        )
        .unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::SendIntent);
    assert_eq!(state.owner_fence(), 99);
}

#[tokio::test]
async fn jetstream_journal_preserves_the_single_effect_boundary() {
    let server = trogon_nats::test_support::JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream =
        crate::journal::protected_relay_stream_config("CONNECTOR_RELAY_JOURNAL", "connector-relay.journal").unwrap();
    let snapshots = async_nats::jetstream::kv::Config {
        bucket: "connector-relay-journal-snapshots".to_owned(),
        ..Default::default()
    };
    let restore_authority = trogon_nats::test_support::JetStreamTestServer::start().await;
    let restore_js = restore_authority.jetstream().await;
    let restore_bucket = restore_js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: crate::journal::RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let restore_fence = crate::journal::RestoreFence::new(restore_bucket);
    restore_fence.advance().await.unwrap();
    let restore_fence = crate::journal::RestoreFence::open(&restore_js).await.unwrap();
    let journal =
        crate::journal::provision_jetstream_journal(&js, stream, snapshots, "connector-relay.journal", restore_fence)
            .await
            .unwrap();
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeRevalidator::new(1),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&admitted_invocation(), request(), 3).await.unwrap();
    assert!(matches!(outcome, JournaledHttpOutcome::Completed(_)));

    let replay = exec.execute(&admitted_invocation(), request(), 3).await.unwrap();
    assert_eq!(replay, JournaledHttpOutcome::Replay(ReplayStatus::Completed));
    assert_eq!(exec.effect().calls(), 1);
    assert_eq!(exec.acquisition().port().calls(), 1);
}
