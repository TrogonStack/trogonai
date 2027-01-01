#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use trogon_connector_relay::{
    AcceptanceAcknowledgement, AcquisitionOutcome, AcquisitionPort, AcquisitionRefusal, AdmissionError,
    AdmittedInvocation, BrokerOnlyAcquisition, BrokerOnlyAcquisitionError, HttpRelayExecutionError, HttpRelayExecutor,
    McpExecutionError, McpToolExecutor,
};
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ApiDestinationId, AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName, Digest,
    HttpTransportProfile, InvocationId, ProjectResourceParent, ProxyBinding, ProxyBindingId, ProxyBindingRef,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionFailure, AcquisitionPurpose, AcquisitionStatus, ConnectorCredentialUse, acquisition_purpose,
    connector_credential_use,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_secrets_exchange_proto::v1alpha1::McpGrantRef;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

const GRANT: &str = "grant-1";
const BINDING: &str = "binding-1";

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: ConnectionGrantId {
            value: GRANT.to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: "execution".to_owned(),
            }
            .into(),
        }
        .into(),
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
        grant_ref: grant_ref().into(),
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

fn http_use() -> ConnectorCredentialUse {
    ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
            ProxyBindingRef {
                grant_ref: grant_ref().into(),
                binding_id: ProxyBindingId {
                    value: BINDING.to_owned(),
                }
                .into(),
            },
        ))),
    }
}

fn mcp_grant() -> McpGrantRef {
    McpGrantRef {
        binding_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::McpBindingId {
            value: BINDING.to_owned(),
        }
        .into(),
        grant_ref: grant_ref().into(),
        credential_role: CredentialRoleName {
            value: "access".to_owned(),
        }
        .into(),
    }
}

fn mcp_use() -> ConnectorCredentialUse {
    ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::McpSession(Box::new(mcp_grant()))),
    }
}

fn acknowledgement() -> AcceptanceAcknowledgement {
    AcceptanceAcknowledgement::from_durable_ack(
        "connection-proxy-audit-v1/acceptance",
        "connection-audit",
        1,
        InvocationId {
            value: "invocation-1".to_owned(),
        },
        AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
    )
    .unwrap()
}

fn invocation(use_binding: ConnectorCredentialUse) -> AdmittedInvocation {
    admit_use(granted_use(), use_binding)
}

fn admit_use(granted_use: GrantedUse, use_binding: ConnectorCredentialUse) -> AdmittedInvocation {
    AdmittedInvocation::from_acknowledged(
        granted_use,
        use_binding,
        InvocationId {
            value: "invocation-1".to_owned(),
        },
        AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
        AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        },
        acknowledgement(),
    )
    .unwrap()
}

enum FakeOutcome {
    Pending,
    Refused,
    Transport,
}

struct FakePort {
    outcome: FakeOutcome,
    requests: Mutex<Vec<trogonai_credential_broker_proto::v1alpha1::AcquireCredentialRequest>>,
}

impl FakePort {
    fn new(outcome: FakeOutcome) -> Self {
        Self {
            outcome,
            requests: Mutex::new(Vec::new()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("fake transport failure")]
struct FakeError;

impl AcquisitionPort for FakePort {
    type Error = FakeError;

    async fn acquire(
        &self,
        request: trogonai_credential_broker_proto::v1alpha1::AcquireCredentialRequest,
    ) -> Result<AcquisitionOutcome, Self::Error> {
        self.requests.lock().unwrap().push(request);
        match self.outcome {
            FakeOutcome::Pending => Ok(AcquisitionOutcome::Status(AcquisitionStatus::default())),
            FakeOutcome::Refused => Ok(AcquisitionOutcome::Failure(AcquisitionFailure::default())),
            FakeOutcome::Transport => Err(FakeError),
        }
    }
}

#[tokio::test]
async fn broker_pending_status_fails_closed_without_a_legacy_fallback() {
    let port = FakePort::new(FakeOutcome::Pending);
    let acquisition = BrokerOnlyAcquisition::new(port);
    let error = acquisition.acquire(&invocation(http_use())).await.unwrap_err();
    assert!(matches!(
        error,
        BrokerOnlyAcquisitionError::NoCredential(AcquisitionRefusal::Pending(_))
    ));
    assert_eq!(acquisition.port().requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn broker_refusal_fails_closed_without_a_legacy_fallback() {
    let port = FakePort::new(FakeOutcome::Refused);
    let acquisition = BrokerOnlyAcquisition::new(port);
    let error = acquisition.acquire(&invocation(http_use())).await.unwrap_err();
    assert!(matches!(
        error,
        BrokerOnlyAcquisitionError::NoCredential(AcquisitionRefusal::Refused(_))
    ));
}

#[tokio::test]
async fn broker_transport_failure_fails_closed() {
    let port = FakePort::new(FakeOutcome::Transport);
    let acquisition = BrokerOnlyAcquisition::new(port);
    let error = acquisition.acquire(&invocation(http_use())).await.unwrap_err();
    assert!(matches!(error, BrokerOnlyAcquisitionError::Transport(_)));
}

#[tokio::test]
async fn http_relay_rejects_another_binding_before_calling_the_broker() {
    let port = FakePort::new(FakeOutcome::Pending);
    let acquisition = BrokerOnlyAcquisition::new(port);
    let mut other = proxy_binding();
    other.binding_id = ProxyBindingId {
        value: "other-binding".to_owned(),
    }
    .into();
    let executor = HttpRelayExecutor::new(acquisition, other, grant_ref()).unwrap();
    let error = executor.acquire_for(&invocation(http_use())).await.unwrap_err();
    assert!(matches!(
        error,
        HttpRelayExecutionError::Admission(AdmissionError::BindingMismatch)
    ));
    assert!(executor.binding().binding_id.is_set());
}

#[tokio::test]
async fn http_relay_refuses_the_same_binding_id_from_another_grant() {
    let foreign_grant = ConnectionGrantRef {
        grant_id: ConnectionGrantId {
            value: "foreign-grant".to_owned(),
        }
        .into(),
        ..grant_ref()
    };
    let mut granted = granted_use();
    granted.grant_ref = foreign_grant.clone().into();
    let invocation = admit_use(
        granted,
        ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: foreign_grant.into(),
                    binding_id: proxy_binding().binding_id,
                },
            ))),
        },
    );
    let executor = HttpRelayExecutor::new(
        BrokerOnlyAcquisition::new(FakePort::new(FakeOutcome::Pending)),
        proxy_binding(),
        grant_ref(),
    )
    .unwrap();
    let error = executor.acquire_for(&invocation).await.unwrap_err();
    assert!(matches!(
        error,
        HttpRelayExecutionError::Admission(AdmissionError::GrantMismatch)
    ));
}

#[tokio::test]
async fn mcp_executor_rejects_another_grant_before_calling_the_broker() {
    let port = FakePort::new(FakeOutcome::Pending);
    let acquisition = BrokerOnlyAcquisition::new(port);
    let mut other = mcp_grant();
    other.credential_role = CredentialRoleName {
        value: "other-role".to_owned(),
    }
    .into();
    let executor = McpToolExecutor::new(acquisition, other).unwrap();
    let error = executor.acquire_for(&invocation(mcp_use())).await.unwrap_err();
    assert!(matches!(
        error,
        McpExecutionError::Admission(AdmissionError::BindingMismatch)
    ));
}

#[test]
fn an_invocation_must_carry_acknowledged_acceptance() {
    let invocation = || InvocationId {
        value: "invocation-1".to_owned(),
    };
    let correlation = || AuditCorrelationId {
        value: "correlation-1".to_owned(),
    };
    let error = AcceptanceAcknowledgement::from_durable_ack("", "audit", 1, invocation(), correlation()).unwrap_err();
    assert_eq!(error, AdmissionError::MissingAcceptance);
    let error = AcceptanceAcknowledgement::from_durable_ack("event", "", 1, invocation(), correlation()).unwrap_err();
    assert_eq!(error, AdmissionError::MissingAcceptance);
    let error =
        AcceptanceAcknowledgement::from_durable_ack("event", "audit", 0, invocation(), correlation()).unwrap_err();
    assert_eq!(error, AdmissionError::MissingAcceptance);
}

#[test]
fn an_invocation_must_bind_the_admitted_grant() {
    let mut other_grant = grant_ref();
    other_grant.grant_id = ConnectionGrantId {
        value: "other-grant".to_owned(),
    }
    .into();
    let mut used = http_use();
    if let Some(connector_credential_use::Binding::HttpProxy(binding)) = used.binding.as_mut() {
        binding.grant_ref = other_grant.into();
    }
    let error = AdmittedInvocation::from_acknowledged(
        granted_use(),
        used,
        InvocationId {
            value: "invocation-1".to_owned(),
        },
        AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
        AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        },
        acknowledgement(),
    )
    .unwrap_err();
    assert_eq!(error, AdmissionError::GrantMismatch);
}

#[test]
fn an_invocation_must_match_its_acceptance_acknowledgement() {
    let acknowledgement = AcceptanceAcknowledgement::from_durable_ack(
        "event",
        "audit",
        1,
        InvocationId {
            value: "another-invocation".to_owned(),
        },
        AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
    )
    .unwrap();
    let error = AdmittedInvocation::from_acknowledged(
        granted_use(),
        http_use(),
        InvocationId {
            value: "invocation-1".to_owned(),
        },
        AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
        AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        },
        acknowledgement,
    )
    .unwrap_err();
    assert_eq!(error, AdmissionError::AcceptanceMismatch);
}
