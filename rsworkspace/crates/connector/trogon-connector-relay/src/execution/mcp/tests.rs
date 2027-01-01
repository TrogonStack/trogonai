#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use nkeys::XKey;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence as AccessExpiryEvidence;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName, Digest, InvocationId,
    McpToolName, ProjectResourceParent,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquiredAccessMetadata, AcquisitionFailure, AcquisitionId, AcquisitionPurpose,
    AcquisitionRef, AcquisitionStatus, ConnectorCredentialUse, CredentialReply, SealedCredentialReply,
    acquisition_purpose, connector_credential_use, credential_reply,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_secrets_exchange_proto::v1alpha1::McpGrantRef;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::*;
use crate::acquisition::{AcquisitionOutcome, BrokerServiceXkey, ExecutorXkey, RequestDigest};
use crate::execution::{AcceptanceAcknowledgement, AdmittedInvocation};

#[test]
fn tool_debug_output_omits_request_and_response_bodies() {
    let request = McpToolRequest::from_json(
        McpToolName {
            value: "lookup".to_owned(),
        },
        serde_json::json!({ "query": "example request body" }),
    )
    .unwrap();
    let response = McpToolResponse::from_json(serde_json::json!({
        "content": [{ "type": "text", "text": "example response body" }],
        "isError": true,
    }))
    .unwrap();

    assert!(!format!("{request:?}").contains("example request body"));
    assert!(!format!("{:?}", McpToolOutcome::Completed(response)).contains("example response body"));
}

const PROJECT: &str = "project-1";
const GRANT: &str = "grant-1";
const ROLE: &str = "access";
const INVOCATION: &str = "invocation-1";
const CORRELATION: &str = "correlation-1";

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
            value: "binding-1".to_owned(),
        }
        .into(),
        grant_ref: grant_ref(grant_id).into(),
        credential_role: CredentialRoleName { value: role.to_owned() }.into(),
    }
}

fn granted_use(grant_id: &str) -> GrantedUse {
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
        grant_ref: grant_ref(grant_id).into(),
    }
}

fn mcp_use(grant: McpGrantRef) -> ConnectorCredentialUse {
    ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::McpSession(Box::new(grant))),
    }
}

fn acknowledgement(invocation_id: &str) -> AcceptanceAcknowledgement {
    AcceptanceAcknowledgement::from_durable_ack(
        "event-1",
        "connection-audit",
        1,
        InvocationId {
            value: invocation_id.to_owned(),
        },
        AuditCorrelationId {
            value: CORRELATION.to_owned(),
        },
    )
    .unwrap()
}

fn invocation(grant_id: &str, role: &str) -> AdmittedInvocation {
    AdmittedInvocation::from_acknowledged(
        granted_use(grant_id),
        mcp_use(mcp_grant(grant_id, role)),
        InvocationId {
            value: INVOCATION.to_owned(),
        },
        AuditCorrelationId {
            value: CORRELATION.to_owned(),
        },
        AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        },
        acknowledgement(INVOCATION),
    )
    .unwrap()
}

fn tool(name: &str) -> McpToolName {
    McpToolName { value: name.to_owned() }
}

fn request(name: &str) -> McpToolRequest {
    McpToolRequest::from_json(tool(name), serde_json::json!({ "query": "status" })).unwrap()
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
            value: "tenant-1".to_owned(),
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

enum FakeOutcome {
    Credential,
    Pending,
    Refused,
    Transport,
}

struct FakeAcquisition {
    outcome: FakeOutcome,
    credential: Mutex<Option<VerifiedCredential>>,
    calls: AtomicUsize,
}

impl FakeAcquisition {
    fn new(outcome: FakeOutcome) -> Self {
        let credential = matches!(outcome, FakeOutcome::Credential).then(credential);
        Self {
            outcome,
            credential: Mutex::new(credential),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("fake transport failure")]
struct FakeError;

impl AcquisitionPort for FakeAcquisition {
    type Error = FakeError;

    async fn acquire(&self, _request: AcquireCredentialRequest) -> Result<AcquisitionOutcome, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.outcome {
            FakeOutcome::Credential => Ok(AcquisitionOutcome::Credential(
                self.credential.lock().unwrap().take().unwrap(),
            )),
            FakeOutcome::Pending => Ok(AcquisitionOutcome::Status(AcquisitionStatus::default())),
            FakeOutcome::Refused => Ok(AcquisitionOutcome::Failure(AcquisitionFailure::default())),
            FakeOutcome::Transport => Err(FakeError),
        }
    }
}

struct FakeEgress {
    calls: AtomicUsize,
    fail: bool,
    tool: Mutex<Option<String>>,
}

impl FakeEgress {
    fn new(fail: bool) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail,
            tool: Mutex::new(None),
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
        *self.tool.lock().unwrap() = Some(request.request().tool().value.clone());
        assert_eq!(request.invocation_id().value, INVOCATION);
        assert_eq!(request.acceptance().event_id(), "event-1");
        assert_eq!(
            request.credential().material().as_bearer(),
            Some(b"test-token".as_slice())
        );
        if self.fail { Err(FakeError) } else { Ok(response()) }
    }
}

fn executor(outcome: FakeOutcome, tools: Vec<McpToolName>) -> McpToolExecutor<FakeAcquisition> {
    McpToolExecutor::with_admitted_tools(
        BrokerOnlyAcquisition::new(FakeAcquisition::new(outcome)),
        mcp_grant(GRANT, ROLE),
        tools,
    )
    .unwrap()
}

#[test]
fn admitted_grant_requires_the_grant_and_recipient_role() {
    let mut missing_grant = mcp_grant(GRANT, ROLE);
    missing_grant.grant_ref = Default::default();
    assert_eq!(
        AdmittedMcpGrant::new(missing_grant).unwrap_err(),
        AdmissionError::MissingGrant
    );

    let mut empty_grant = mcp_grant("", ROLE);
    empty_grant.grant_ref = grant_ref("").into();
    assert_eq!(
        AdmittedMcpGrant::new(empty_grant).unwrap_err(),
        AdmissionError::MissingGrant
    );

    let mut missing_role = mcp_grant(GRANT, ROLE);
    missing_role.credential_role = Default::default();
    assert_eq!(
        AdmittedMcpGrant::new(missing_role).unwrap_err(),
        AdmissionError::MissingCredentialRole
    );

    let mut empty_role = mcp_grant(GRANT, "");
    empty_role.credential_role = CredentialRoleName::default().into();
    assert_eq!(
        AdmittedMcpGrant::new(empty_role).unwrap_err(),
        AdmissionError::MissingCredentialRole
    );
}

#[test]
fn execution_requires_a_nonempty_unique_tool_allowlist() {
    let acquisition = || BrokerOnlyAcquisition::new(FakeAcquisition::new(FakeOutcome::Credential));
    assert_eq!(
        McpToolExecutor::with_admitted_tools(acquisition(), mcp_grant(GRANT, ROLE), Vec::new())
            .err()
            .unwrap(),
        McpSetupError::NoAdmittedTools
    );
    assert_eq!(
        McpToolExecutor::with_admitted_tools(
            acquisition(),
            mcp_grant(GRANT, ROLE),
            vec![tool("search"), tool("search")],
        )
        .err()
        .unwrap(),
        McpSetupError::DuplicateTool
    );
    assert_eq!(
        McpToolExecutor::with_admitted_tools(acquisition(), mcp_grant(GRANT, ROLE), vec![tool("")])
            .err()
            .unwrap(),
        McpSetupError::InvalidTool(McpRequestError::EmptyToolName)
    );
}

#[test]
fn mcp_request_and_response_keep_the_protocol_shape() {
    assert_eq!(
        McpToolRequest::from_json(tool("search"), serde_json::json!([])).unwrap_err(),
        McpRequestError::ArgumentsNotObject
    );
    assert_eq!(
        McpToolResponse::from_json(serde_json::json!([])).unwrap_err(),
        McpResponseError::ResultNotObject
    );
    assert_eq!(
        McpToolResponse::from_json(serde_json::json!({ "content": [], "isError": "yes" })).unwrap_err(),
        McpResponseError::InvalidIsError
    );
    assert_eq!(
        McpToolResponse::from_json(serde_json::json!({ "isError": true })).unwrap_err(),
        McpResponseError::MissingContent
    );
    assert!(
        McpToolResponse::from_json(serde_json::json!({
            "content": [],
            "isError": true
        }))
        .unwrap()
        .is_error()
    );
}

#[test]
fn durable_acceptance_must_name_the_same_invocation() {
    let error = AdmittedInvocation::from_acknowledged(
        granted_use(GRANT),
        mcp_use(mcp_grant(GRANT, ROLE)),
        InvocationId {
            value: INVOCATION.to_owned(),
        },
        AuditCorrelationId {
            value: CORRELATION.to_owned(),
        },
        AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        },
        acknowledgement("another-invocation"),
    )
    .unwrap_err();
    assert_eq!(error, AdmissionError::AcceptanceMismatch);
}

#[tokio::test]
async fn grant_mismatch_is_denied_before_broker_or_egress() {
    let acquisition = FakeAcquisition::new(FakeOutcome::Credential);
    let egress = FakeEgress::new(false);
    let executor = McpToolExecutor::with_admitted_tools(
        BrokerOnlyAcquisition::new(acquisition),
        mcp_grant("other-grant", ROLE),
        vec![tool("search")],
    )
    .unwrap();
    let outcome = executor
        .execute(&invocation(GRANT, ROLE), request("search"), &egress)
        .await;
    assert_eq!(
        outcome,
        McpToolOutcome::Denied(McpToolDenialError::Admission(AdmissionError::BindingMismatch))
    );
    assert_eq!(executor.acquisition().port().calls(), 0);
    assert_eq!(egress.calls(), 0);
}

#[tokio::test]
async fn recipient_role_mismatch_is_denied_before_broker_or_egress() {
    let acquisition = FakeAcquisition::new(FakeOutcome::Credential);
    let egress = FakeEgress::new(false);
    let executor = McpToolExecutor::with_admitted_tools(
        BrokerOnlyAcquisition::new(acquisition),
        mcp_grant(GRANT, "other-role"),
        vec![tool("search")],
    )
    .unwrap();
    let outcome = executor
        .execute(&invocation(GRANT, ROLE), request("search"), &egress)
        .await;
    assert_eq!(
        outcome,
        McpToolOutcome::Denied(McpToolDenialError::Admission(AdmissionError::BindingMismatch))
    );
    assert_eq!(executor.acquisition().port().calls(), 0);
    assert_eq!(egress.calls(), 0);
}

#[tokio::test]
async fn a_tool_outside_the_admitted_allowlist_is_denied_before_acquisition() {
    let acquisition = FakeAcquisition::new(FakeOutcome::Credential);
    let egress = FakeEgress::new(false);
    let executor = McpToolExecutor::with_admitted_tools(
        BrokerOnlyAcquisition::new(acquisition),
        mcp_grant(GRANT, ROLE),
        vec![tool("search")],
    )
    .unwrap();
    let outcome = executor
        .execute(&invocation(GRANT, ROLE), request("delete"), &egress)
        .await;
    assert_eq!(outcome, McpToolOutcome::Denied(McpToolDenialError::ToolNotAdmitted));
    assert_eq!(executor.acquisition().port().calls(), 0);
    assert_eq!(egress.calls(), 0);
}

#[tokio::test]
async fn broker_pending_status_fails_closed_without_a_legacy_resolve_fallback() {
    let egress = FakeEgress::new(false);
    let executor = executor(FakeOutcome::Pending, vec![tool("search")]);
    let outcome = executor
        .execute(&invocation(GRANT, ROLE), request("search"), &egress)
        .await;
    assert_eq!(outcome, McpToolOutcome::NotSent(McpNotSentReason::Pending));
    assert_eq!(executor.acquisition().port().calls(), 1);
    assert_eq!(egress.calls(), 0);
}

#[tokio::test]
async fn broker_refusal_after_withdrawal_fails_closed_without_a_legacy_resolve_fallback() {
    let egress = FakeEgress::new(false);
    let executor = executor(FakeOutcome::Refused, vec![tool("search")]);
    let outcome = executor
        .execute(&invocation(GRANT, ROLE), request("search"), &egress)
        .await;
    assert_eq!(outcome, McpToolOutcome::NotSent(McpNotSentReason::Refused));
    assert_eq!(executor.acquisition().port().calls(), 1);
    assert_eq!(egress.calls(), 0);
}

#[tokio::test]
async fn broker_transport_failure_fails_closed_without_a_legacy_resolve_fallback() {
    let egress = FakeEgress::new(false);
    let executor = executor(FakeOutcome::Transport, vec![tool("search")]);
    let outcome = executor
        .execute(&invocation(GRANT, ROLE), request("search"), &egress)
        .await;
    assert_eq!(outcome, McpToolOutcome::NotSent(McpNotSentReason::Unavailable));
    assert_eq!(executor.acquisition().port().calls(), 1);
    assert_eq!(egress.calls(), 0);
}

#[tokio::test]
async fn admitted_call_acquires_once_and_uses_live_egress() {
    let egress = FakeEgress::new(false);
    let executor = executor(FakeOutcome::Credential, vec![tool("search")]);
    let outcome = executor
        .execute(&invocation(GRANT, ROLE), request("search"), &egress)
        .await;
    assert_eq!(outcome, McpToolOutcome::Completed(response()));
    assert_eq!(executor.acquisition().port().calls(), 1);
    assert_eq!(egress.calls(), 1);
    assert_eq!(egress.tool.lock().unwrap().as_deref(), Some("search"));
}

#[tokio::test]
async fn egress_failure_is_unknown_and_never_retried() {
    let egress = FakeEgress::new(true);
    let executor = executor(FakeOutcome::Credential, vec![tool("search")]);
    let outcome = executor
        .execute(&invocation(GRANT, ROLE), request("search"), &egress)
        .await;
    assert_eq!(outcome, McpToolOutcome::OutcomeUnknown);
    assert_eq!(egress.calls(), 1);
}

#[tokio::test]
async fn acquisition_only_executor_cannot_execute_tools() {
    let acquisition = FakeAcquisition::new(FakeOutcome::Credential);
    let egress = FakeEgress::new(false);
    let executor = McpToolExecutor::new(BrokerOnlyAcquisition::new(acquisition), mcp_grant(GRANT, ROLE)).unwrap();
    let outcome = executor
        .execute(&invocation(GRANT, ROLE), request("search"), &egress)
        .await;
    assert_eq!(outcome, McpToolOutcome::Denied(McpToolDenialError::ToolNotAdmitted));
    assert_eq!(egress.calls(), 0);
}
