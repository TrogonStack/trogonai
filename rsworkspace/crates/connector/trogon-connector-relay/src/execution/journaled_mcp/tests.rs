#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use nkeys::XKey;
use trogon_decider_runtime::InMemoryStore;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence as AccessExpiryEvidence;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName, Digest, InvocationId,
    McpToolName, ProjectResourceParent,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionId, AcquisitionPurpose, AcquisitionRef,
    ConnectorCredentialUse, CredentialReply, SealedCredentialReply, acquisition_purpose, connector_credential_use,
    credential_reply,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_secrets_exchange_proto::v1alpha1::McpGrantRef;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::*;
use crate::acquisition::{AcquisitionOutcome, BrokerServiceXkey, ExecutorXkey, RequestDigest, VerifiedCredential};
use crate::execution::AcquisitionPort;
use crate::journal::{DeciderJournal, FenceOwner, RelayJournal};

const TENANT: &str = "tenant-1";
const PROJECT: &str = "project-1";
const GRANT: &str = "grant-1";
const BINDING: &str = "binding-1";
const INVOCATION: &str = "invocation-1";
const CORRELATION: &str = "correlation-1";
const ROLE: &str = "access";
const EXPIRY: i64 = 4_000_000_000;
const GRANT_EXPIRY: i64 = 4_000_000_100;

fn grant_ref(grant_id: &str) -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: ConnectionGrantId {
            value: grant_id.to_owned(),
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

fn mcp_grant(grant_id: &str, role: &str) -> McpGrantRef {
    McpGrantRef {
        binding_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::McpBindingId {
            value: BINDING.to_owned(),
        }
        .into(),
        grant_ref: grant_ref(grant_id).into(),
        credential_role: CredentialRoleName { value: role.to_owned() }.into(),
    }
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
        grant_ref: grant_ref(GRANT).into(),
    }
}

fn mcp_use() -> ConnectorCredentialUse {
    ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::McpSession(Box::new(mcp_grant(
            GRANT, ROLE,
        )))),
    }
}

fn invocation_id() -> InvocationId {
    InvocationId {
        value: INVOCATION.to_owned(),
    }
}

fn correlation_id() -> AuditCorrelationId {
    AuditCorrelationId {
        value: CORRELATION.to_owned(),
    }
}

fn purpose() -> AcquisitionPurpose {
    AcquisitionPurpose {
        purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
    }
}

fn tool(name: &str) -> McpToolName {
    McpToolName { value: name.to_owned() }
}

fn request() -> McpToolRequest {
    McpToolRequest::from_json(tool("search"), serde_json::json!({ "query": "status" })).unwrap()
}

fn response() -> McpToolResponse {
    McpToolResponse::from_json(serde_json::json!({
        "content": [{ "type": "text", "text": "ok" }]
    }))
    .unwrap()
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
    let digest = RequestDigest::of(b"mcp request");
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
                seconds: GRANT_EXPIRY,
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

fn signed_request() -> McpSignedRequestIdentity {
    McpSignedRequestIdentity::new(
        "confirmation-key-1",
        invocation_id(),
        McpEgressBindingId::new(BINDING).unwrap(),
        tool("search"),
        Digest {
            algorithm: "sha256".to_owned(),
            value: vec![9; 32],
        },
        EXPIRY,
    )
    .unwrap()
}

fn authority() -> McpExecutionAuthority {
    McpExecutionAuthority::new(authority_parts()).unwrap()
}

fn authority_parts() -> McpExecutionAuthorityParts {
    McpExecutionAuthorityParts {
        tenant: TENANT.to_owned(),
        granted_use: granted_use(),
        credential_use: mcp_use(),
        correlation_id: correlation_id(),
        purpose: purpose(),
        admitted_tools: vec![tool("search")],
        signed_request: signed_request(),
        request: request(),
        grant_expires_at: GRANT_EXPIRY,
        owner_fence: 7,
        restore_epoch: 3,
    }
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

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn failing() -> Self {
        Self {
            credential: Mutex::new(None),
            calls: AtomicUsize::new(0),
            fail: true,
        }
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

enum AuditBehavior {
    Acknowledge,
    Fail,
    WrongInvocation,
}

struct FakeAudit {
    behavior: AuditBehavior,
    calls: AtomicUsize,
}

impl FakeAudit {
    fn new() -> Self {
        Self {
            behavior: AuditBehavior::Acknowledge,
            calls: AtomicUsize::new(0),
        }
    }

    fn failing() -> Self {
        Self {
            behavior: AuditBehavior::Fail,
            calls: AtomicUsize::new(0),
        }
    }

    fn wrong_invocation() -> Self {
        Self {
            behavior: AuditBehavior::WrongInvocation,
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl McpAuditAcceptancePort for FakeAudit {
    type Error = FakeError;

    async fn record_acceptance(
        &self,
        authority: &McpExecutionAuthority,
    ) -> Result<AcceptanceAcknowledgement, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if matches!(self.behavior, AuditBehavior::Fail) {
            return Err(FakeError);
        }
        let key = authority.journal_key().unwrap();
        let invocation = if matches!(self.behavior, AuditBehavior::WrongInvocation) {
            InvocationId {
                value: "another-invocation".to_owned(),
            }
        } else {
            authority.invocation_id().clone()
        };
        Ok(AcceptanceAcknowledgement::from_durable_ack(
            key.acceptance_event_id(),
            "connection-audit",
            1,
            invocation,
            authority.correlation_id().clone(),
        )
        .unwrap())
    }
}

struct FakeRevalidator {
    fail: bool,
    mismatch: bool,
}

impl FakeRevalidator {
    fn new() -> Self {
        Self {
            fail: false,
            mismatch: false,
        }
    }

    fn failing() -> Self {
        Self {
            fail: true,
            mismatch: false,
        }
    }
}

impl McpInvocationRevalidator for FakeRevalidator {
    type Error = FakeError;

    async fn revalidate(&self, authority: &McpExecutionAuthority) -> Result<McpRevalidatedAuthority, Self::Error> {
        if self.fail {
            return Err(FakeError);
        }
        let binding_id = if self.mismatch {
            McpEgressBindingId::new("another-binding").unwrap()
        } else {
            authority.binding_id().clone()
        };
        Ok(McpRevalidatedAuthority::new(
            authority.grant().clone(),
            binding_id,
            authority.invocation_id().clone(),
            authority.grant_expires_at(),
        )
        .unwrap())
    }
}

struct SeenEffect {
    invocation: String,
    binding: String,
    owner_fence: u64,
    restore_epoch: u64,
    send_intent_position: u64,
    credential: Vec<u8>,
}

struct FakeEffect {
    calls: AtomicUsize,
    fail: bool,
    seen: Mutex<Vec<SeenEffect>>,
}

impl FakeEffect {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail: false,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn failing() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail: true,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl McpEffectPort for FakeEffect {
    type Error = FakeError;

    async fn send(
        &self,
        request: McpEgressRequest,
        authorization: McpSendAuthorization,
    ) -> Result<McpToolResponse, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.invocation_id(), authorization.invocation_id());
        self.seen.lock().unwrap().push(SeenEffect {
            invocation: authorization.invocation_id().value.clone(),
            binding: authorization.binding_id().as_str().to_owned(),
            owner_fence: authorization.owner_fence(),
            restore_epoch: authorization.restore_epoch(),
            send_intent_position: authorization.stream_position().as_u64(),
            credential: request.credential().material().as_bearer().unwrap_or_default().to_vec(),
        });
        if self.fail { Err(FakeError) } else { Ok(response()) }
    }
}

struct FakeEgress {
    calls: AtomicUsize,
}

impl FakeEgress {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl McpEgressPort for FakeEgress {
    type Error = FakeError;

    async fn send(&self, request: McpEgressRequest) -> Result<McpToolResponse, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(!request.acceptance().event_id().is_empty());
        Ok(response())
    }
}

struct FaultyJournal<J> {
    inner: J,
    fail_send_intent_after_commit: AtomicBool,
    fence_after_send_intent: AtomicBool,
}

impl<J> FaultyJournal<J> {
    fn new(inner: J) -> Self {
        Self {
            inner,
            fail_send_intent_after_commit: AtomicBool::new(false),
            fence_after_send_intent: AtomicBool::new(false),
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum FaultyJournalError<E>
where
    E: std::error::Error + Send + Sync + 'static,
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

    async fn fence_owner(&self, command: FenceOwner) -> Result<(), Self::Error> {
        self.inner.fence_owner(command).await.map_err(FaultyJournalError::Inner)
    }

    async fn record_acceptance(&self, command: RecordAcceptance) -> Result<(), Self::Error> {
        self.inner
            .record_acceptance(command)
            .await
            .map_err(FaultyJournalError::Inner)
    }

    async fn record_send_intent(&self, command: RecordSendIntent) -> Result<StreamPosition, Self::Error> {
        let key = command.key().clone();
        let restore_epoch = command.restore_epoch;
        let position = self
            .inner
            .record_send_intent(command)
            .await
            .map_err(FaultyJournalError::Inner)?;
        if self.fence_after_send_intent.load(Ordering::SeqCst) {
            self.inner
                .fence_owner(FenceOwner::new(key, 99).unwrap().with_restore_epoch(restore_epoch))
                .await
                .map_err(FaultyJournalError::Inner)?;
        }
        if self.fail_send_intent_after_commit.load(Ordering::SeqCst) {
            Err(FaultyJournalError::Injected)
        } else {
            Ok(position)
        }
    }

    async fn record_terminal(&self, command: RecordTerminal) -> Result<(), Self::Error> {
        self.inner
            .record_terminal(command)
            .await
            .map_err(FaultyJournalError::Inner)
    }

    async fn load(&self, key: &RelayInvocationKey) -> Result<RelayInvocationState, Self::Error> {
        self.inner.load(key).await.map_err(FaultyJournalError::Inner)
    }
}

fn executor<J, A, R, E>(
    journal: J,
    acquisition: FakeAcquisition,
    audit: A,
    revalidator: R,
    effect: E,
) -> JournaledMcpExecutor<J, FakeAcquisition, A, R, E> {
    JournaledMcpExecutor::new(
        journal,
        BrokerOnlyAcquisition::new(acquisition),
        audit,
        revalidator,
        effect,
    )
}

#[test]
fn signed_request_proof_is_required() {
    let error = McpSignedRequestIdentity::new(
        "confirmation-key-1",
        invocation_id(),
        McpEgressBindingId::new(BINDING).unwrap(),
        tool("search"),
        Digest {
            algorithm: "sha256".to_owned(),
            value: Vec::new(),
        },
        EXPIRY,
    )
    .unwrap_err();
    assert_eq!(error, McpAuthorityError::MissingContentDigest);
}

#[tokio::test]
async fn completes_one_effect_and_replays_safe_status() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeAudit::new(),
        FakeRevalidator::new(),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&authority()).await.unwrap();
    assert_eq!(outcome, JournaledMcpOutcome::Completed(response()));
    assert_eq!(exec.audit().calls(), 1);
    assert_eq!(exec.acquisition().port().calls(), 1);
    assert_eq!(exec.effect().calls(), 1);

    {
        let seen = exec.effect().seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].invocation, INVOCATION);
        assert_eq!(seen[0].binding, BINDING);
        assert_eq!(seen[0].owner_fence, 7);
        assert_eq!(seen[0].restore_epoch, 3);
        assert_eq!(seen[0].send_intent_position, 3);
        assert_eq!(seen[0].credential, b"test-token");
    }

    let key = authority().journal_key().unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::Completed);

    let replay = exec.execute(&authority()).await.unwrap();
    assert_eq!(replay, JournaledMcpOutcome::Replay(McpReplayStatus::Completed));
    assert_eq!(exec.audit().calls(), 1);
    assert_eq!(exec.acquisition().port().calls(), 1);
    assert_eq!(exec.effect().calls(), 1);
}

#[tokio::test]
async fn audit_failure_records_not_sent_without_acquisition_or_effect() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeAudit::failing(),
        FakeRevalidator::new(),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&authority()).await.unwrap();
    assert_eq!(
        outcome,
        JournaledMcpOutcome::NotSent(McpJournalNotSentReason::AuditNotAcknowledged)
    );
    assert_eq!(exec.acquisition().port().calls(), 0);
    assert_eq!(exec.effect().calls(), 0);

    let key = authority().journal_key().unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::NotSent);
}

#[tokio::test]
async fn audit_ack_for_another_invocation_is_refused_without_acquisition_or_effect() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeAudit::wrong_invocation(),
        FakeRevalidator::new(),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&authority()).await.unwrap();
    assert_eq!(
        outcome,
        JournaledMcpOutcome::Denied(McpInvocationDenial::AuditAcceptanceMismatch)
    );
    assert_eq!(exec.acquisition().port().calls(), 0);
    assert_eq!(exec.effect().calls(), 0);

    let key = authority().journal_key().unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::NotSent);
}

#[tokio::test]
async fn lost_send_intent_ack_never_authorizes_the_effect_and_replays_unknown() {
    let journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.fail_send_intent_after_commit.store(true, Ordering::SeqCst);
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeAudit::new(),
        FakeRevalidator::new(),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&authority()).await.unwrap();
    assert_eq!(
        outcome,
        JournaledMcpOutcome::OutcomeUnknown(McpUnknownOutcomeReason::SendIntentAcknowledgementLost)
    );
    assert_eq!(exec.effect().calls(), 0);

    let key = authority().journal_key().unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::OutcomeUnknown);

    let replay = exec.execute(&authority()).await.unwrap();
    assert_eq!(replay, JournaledMcpOutcome::Replay(McpReplayStatus::OutcomeUnknown));
    assert_eq!(exec.acquisition().port().calls(), 1);
    assert_eq!(exec.effect().calls(), 0);
}

#[tokio::test]
async fn replaced_owner_after_send_intent_never_authorizes_the_effect() {
    let journal = FaultyJournal::new(DeciderJournal::new(InMemoryStore::new()));
    journal.fence_after_send_intent.store(true, Ordering::SeqCst);
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeAudit::new(),
        FakeRevalidator::new(),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&authority()).await.unwrap();
    assert_eq!(outcome, JournaledMcpOutcome::Replay(McpReplayStatus::SendIntent));
    assert_eq!(exec.effect().calls(), 0);

    let key = authority().journal_key().unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::SendIntent);
    assert_eq!(state.owner_fence(), 99);
}

#[tokio::test]
async fn uncertain_provider_effect_is_terminal_and_never_retried() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeAudit::new(),
        FakeRevalidator::new(),
        FakeEffect::failing(),
    );

    let outcome = exec.execute(&authority()).await.unwrap();
    assert_eq!(
        outcome,
        JournaledMcpOutcome::OutcomeUnknown(McpUnknownOutcomeReason::ProviderEffectUncertain)
    );
    assert_eq!(exec.effect().calls(), 1);

    let key = authority().journal_key().unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::OutcomeUnknown);

    let replay = exec.execute(&authority()).await.unwrap();
    assert_eq!(replay, JournaledMcpOutcome::Replay(McpReplayStatus::OutcomeUnknown));
    assert_eq!(exec.acquisition().port().calls(), 1);
    assert_eq!(exec.effect().calls(), 1);
}

#[tokio::test]
async fn live_revalidation_failure_records_not_sent_without_effect() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeAudit::new(),
        FakeRevalidator::failing(),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&authority()).await.unwrap();
    assert_eq!(
        outcome,
        JournaledMcpOutcome::Denied(McpInvocationDenial::AuthorityUnavailable)
    );
    assert_eq!(exec.effect().calls(), 0);

    let key = authority().journal_key().unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::NotSent);
}

#[tokio::test]
async fn acquisition_failure_records_not_sent_without_effect() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let exec = executor(
        journal,
        FakeAcquisition::failing(),
        FakeAudit::new(),
        FakeRevalidator::new(),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&authority()).await.unwrap();
    assert_eq!(
        outcome,
        JournaledMcpOutcome::NotSent(McpJournalNotSentReason::CredentialUnavailable)
    );
    assert_eq!(exec.effect().calls(), 0);

    let key = authority().journal_key().unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::NotSent);
}

#[tokio::test]
async fn existing_mcp_egress_port_adapts_to_the_authorized_effect() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeAudit::new(),
        FakeRevalidator::new(),
        McpEgressEffect::new(FakeEgress::new()),
    );

    let outcome = exec.execute(&authority()).await.unwrap();
    assert_eq!(outcome, JournaledMcpOutcome::Completed(response()));
    assert_eq!(exec.effect().inner().calls(), 1);
}

#[tokio::test]
async fn expired_signed_request_is_refused_before_the_claim() {
    let signed_request = McpSignedRequestIdentity::new(
        "confirmation-key-1",
        invocation_id(),
        McpEgressBindingId::new(BINDING).unwrap(),
        tool("search"),
        Digest {
            algorithm: "sha256".to_owned(),
            value: vec![9; 32],
        },
        1,
    )
    .unwrap();
    let authority = McpExecutionAuthority::new(McpExecutionAuthorityParts {
        tenant: TENANT.to_owned(),
        granted_use: granted_use(),
        credential_use: mcp_use(),
        correlation_id: correlation_id(),
        purpose: purpose(),
        admitted_tools: vec![tool("search")],
        signed_request,
        request: request(),
        grant_expires_at: 1,
        owner_fence: 7,
        restore_epoch: 3,
    })
    .unwrap();
    let journal = DeciderJournal::new(InMemoryStore::new());
    let exec = executor(
        journal,
        FakeAcquisition::new(),
        FakeAudit::new(),
        FakeRevalidator::new(),
        FakeEffect::new(),
    );

    let outcome = exec.execute(&authority).await.unwrap();
    assert_eq!(outcome, JournaledMcpOutcome::Denied(McpInvocationDenial::Expired));
    assert_eq!(exec.effect().calls(), 0);

    let key = authority.journal_key().unwrap();
    let state = exec.journal().load(&key).await.unwrap();
    assert_eq!(state.phase(), RelayPhase::Missing);
}

#[test]
fn a_different_tool_under_the_same_signed_identity_is_refused() {
    let mut parts = authority_parts();
    parts.request = McpToolRequest::from_json(tool("other"), serde_json::json!({})).unwrap();
    let error = McpExecutionAuthority::new(parts).unwrap_err();
    assert_eq!(error, McpAuthorityError::RequestMismatch);
}

#[test]
fn a_proof_for_another_mcp_binding_cannot_admit_egress() {
    let mut parts = authority_parts();
    parts.signed_request.binding_id = McpEgressBindingId::new("other-binding").unwrap();

    let error = McpExecutionAuthority::new(parts).unwrap_err();
    assert_eq!(error, McpAuthorityError::Admission(AdmissionError::BindingMismatch));
}
