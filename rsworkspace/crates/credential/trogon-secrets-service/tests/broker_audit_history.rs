#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use trogonai_connections_proto::grants::v1alpha1::WorkloadHolder;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

use buffa::MessageField;
use trogon_connection_audit::{
    AuditAck, AuditFactKey, AuditReadError, AuditReadQuery, AuditedFact, CorrelationAssurance,
};
use trogon_secrets_service::broker::admission::{
    AdmissionError, ConnectionAuditHistory, ConnectionGrantRecord, ConnectionGrantStateSource, CorrelationProof,
    IdentityProbeAuditHistory, IdentityProbeAuditQuery, InvocationAuditSource, InvocationQuery, ProtectedAuditReader,
};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    ConnectionAuditFact, ConnectionUseAccepted, GrantedUse, connection_audit_fact,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionGrantId, ConnectionGrantRef,
    ConnectionId, ConnectionRef, ConnectionUseMode, ConnectorId, ConnectorReleaseId, ConnectorReleaseRef, Digest,
    InvocationId, PrincipalId, ProjectResourceParent, ProxyBindingId,
};
use trogonai_connections_proto::grants::state::v1alpha1::ConnectionGrant;
use trogonai_connections_proto::grants::v1alpha1::{
    ConnectionGrantLifecycle, ConnectionGrantTerms, connection_grant_terms,
};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

fn node(value: &str) -> NodeId {
    NodeId {
        value: value.to_owned(),
    }
}

fn project(value: &str) -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: value.to_owned(),
        }),
    }
}

fn digest(byte: u8) -> Digest {
    Digest {
        algorithm: "sha256".to_owned(),
        value: vec![byte; 32],
    }
}

fn connection_ref() -> ConnectionRef {
    ConnectionRef {
        connection_id: MessageField::some(ConnectionId {
            value: "connection-1".to_owned(),
        }),
        configuration_digest: MessageField::some(digest(1)),
        connector_release_ref: MessageField::some(ConnectorReleaseRef {
            release_id: MessageField::some(ConnectorReleaseId {
                value: "release-1".to_owned(),
            }),
            definition_digest: MessageField::some(digest(2)),
            resource_parent: MessageField::some(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectorReleaseParent {
                    connector_id: MessageField::some(ConnectorId {
                        value: "linear".to_owned(),
                    }),
                },
            ),
        }),
        resource_parent: MessageField::some(project("custody")),
    }
}

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: MessageField::some(ConnectionGrantId {
            value: "grant-1".to_owned(),
        }),
        resource_parent: MessageField::some(project("session-project")),
    }
}

fn invocation_query() -> InvocationQuery {
    InvocationQuery {
        tenant_id: node("tenant-a"),
        grant_ref: grant_ref(),
        invocation_id: InvocationId {
            value: "invocation-1".to_owned(),
        },
        correlation_id: AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
    }
}

fn grant_record() -> ConnectionGrantRecord {
    let reference = grant_ref();
    ConnectionGrantRecord {
        grant_ref: reference.clone(),
        grant: ConnectionGrant {
            grant_id: reference.grant_id.clone(),
            terms: MessageField::some(ConnectionGrantTerms {
                holder: Some(connection_grant_terms::Holder::SessionAttempt(Box::default())),
                connection_ref: MessageField::some(connection_ref()),
                resource_parent: reference.resource_parent.clone(),
                ..Default::default()
            }),
            lifecycle: ConnectionGrantLifecycle::Activated.into(),
            resource_parent: reference.resource_parent.clone(),
            ..Default::default()
        },
        stream_revision: 1,
    }
}

fn key() -> trogon_connection_audit::AuditFactKey {
    trogon_connection_audit::AuditFactKey::granted(
        node("tenant-a"),
        connection_ref(),
        InvocationId {
            value: "invocation-1".to_owned(),
        },
        grant_ref(),
        AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
    )
    .unwrap()
}

fn identity_key() -> AuditFactKey {
    AuditFactKey::identity_probe(
        node("tenant-a"),
        connection_ref(),
        InvocationId {
            value: "probe-invocation-1".to_owned(),
        },
        AuthorizationAttemptRef {
            attempt_id: MessageField::some(AuthorizationAttemptId {
                value: "attempt-1".to_owned(),
            }),
            resource_parent: MessageField::some(project("custody")),
        },
        AuditCorrelationId {
            value: "correlation-1".to_owned(),
        },
    )
    .unwrap()
}

fn identity_fact() -> ConnectionAuditFact {
    let key = identity_key();
    ConnectionAuditFact {
        connection_ref: MessageField::some(connection_ref()),
        tenant: MessageField::some(node("tenant-a")),
        principal: MessageField::some(PrincipalId {
            value: "person-1".to_owned(),
        }),
        invocation_id: MessageField::some(key.invocation().clone()),
        occurred_at: MessageField::some(buffa_types::google::protobuf::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
            ..Default::default()
        }),
        authorization: Some(connection_audit_fact::Authorization::IdentityProbe(Box::new(
            key.attempt_ref().unwrap().clone(),
        ))),
        fact: Some(connection_audit_fact::Fact::Accepted(Box::new(ConnectionUseAccepted {
            request_bytes: 0,
            budget_decisions: vec![],
        }))),
        ..Default::default()
    }
}

fn accepted_fact() -> ConnectionAuditFact {
    ConnectionAuditFact {
        connection_ref: MessageField::some(connection_ref()),
        tenant: MessageField::some(node("tenant-a")),
        principal: MessageField::some(PrincipalId {
            value: "agent-1".to_owned(),
        }),
        invocation_id: MessageField::some(InvocationId {
            value: "invocation-1".to_owned(),
        }),
        occurred_at: MessageField::some(buffa_types::google::protobuf::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
            ..Default::default()
        }),
        authorization: Some(connection_audit_fact::Authorization::Granted(Box::new(GrantedUse {
            session_id: MessageField::some(SessionId {
                value: "session-1".to_owned(),
            }),
            execution_attempt_id: "execution-attempt-1".to_owned(),
            plan_digest: MessageField::some(digest(3)),
            grant_ref: MessageField::some(grant_ref()),
        }))),
        permit_ref: MessageField::some(PolicyRuleRef {
            kind: PolicyRuleKind::ConnectionPermission.into(),
            subject: MessageField::some(PolicySubject {
                subject: Some(policy_subject::Subject::Node(Box::new(node("tenant-a")))),
            }),
            stream_revision: 1,
        }),
        fact: Some(connection_audit_fact::Fact::Accepted(Box::new(ConnectionUseAccepted {
            request_bytes: 42,
            budget_decisions: vec![],
        }))),
        proxy_binding_id: MessageField::some(ProxyBindingId {
            value: "binding-1".to_owned(),
        }),
        mode: Some(ConnectionUseMode::HttpProxy.into()),
        authorization_generation: Some(3),
        ..Default::default()
    }
}

#[derive(Clone)]
struct Grants(ConnectionGrantRecord);

impl ConnectionGrantStateSource for Grants {
    async fn grant_state(&self, _reference: &ConnectionGrantRef) -> Result<ConnectionGrantRecord, AdmissionError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct Audit(Arc<dyn Fn() -> Result<AuditedFact, AuditReadError> + Send + Sync>);

impl ProtectedAuditReader for Audit {
    async fn accepted(&self, _query: AuditReadQuery) -> Result<AuditedFact, AuditReadError> {
        (self.0)()
    }
}

fn audited() -> AuditedFact {
    let key = key();
    AuditedFact {
        acknowledgement: AuditAck::from_parts(
            "event-1".to_owned(),
            "CONNECTION_AUDIT".to_owned(),
            9,
            false,
            key.clone(),
        ),
        fact: accepted_fact(),
        correlation_assurance: CorrelationAssurance::CallerSupplied,
    }
}

#[tokio::test]
async fn an_exact_audit_fact_becomes_invocation_evidence() {
    let history = ConnectionAuditHistory::local(Audit(Arc::new(|| Ok(audited()))), Grants(grant_record()));
    let evidence = history.accepted(invocation_query()).await.unwrap();
    assert_eq!(evidence.fact, accepted_fact());
    assert_eq!(evidence.acknowledgement.sequence, 9);
    assert_eq!(
        evidence.acknowledgement.correlation_id,
        invocation_query().correlation_id
    );
}

#[tokio::test]
async fn gateway_audit_lookup_rejects_a_session_acknowledgement_for_the_same_grant() {
    let mut query = invocation_query();
    query.grant_ref.resource_parent = connection_ref().resource_parent;
    let mut record = grant_record();
    record.grant_ref = query.grant_ref.clone();
    record.grant.resource_parent = query.grant_ref.resource_parent.clone();
    let terms = record.grant.terms.get_or_insert_default();
    terms.resource_parent = record.grant_ref.resource_parent.clone();
    terms.holder = Some(connection_grant_terms::Holder::Workload(Box::new(WorkloadHolder {
        principal: MessageField::some(WorkloadPrincipal {
            spiffe_id: "spiffe://trogon.example/tenant-a/llm-gateway".into(),
            role: WorkloadRole::LlmGateway.into(),
            tenant: "tenant-a".into(),
            project: "custody".into(),
            application_id: None,
        }),
        purpose: WorkloadPurpose::ModelInference.into(),
        provider_account: MessageField::none(),
    })));
    let wrong_key = AuditFactKey::granted(
        query.tenant_id.clone(),
        connection_ref(),
        query.invocation_id.clone(),
        query.grant_ref.clone(),
        query.correlation_id.clone(),
    )
    .unwrap();
    let history = ConnectionAuditHistory::local(
        Audit(Arc::new(move || {
            Ok(AuditedFact {
                acknowledgement: AuditAck::from_parts(
                    "event-1".into(),
                    "CONNECTION_AUDIT".into(),
                    9,
                    false,
                    wrong_key.clone(),
                ),
                ..audited()
            })
        })),
        Grants(record),
    );
    assert!(matches!(
        history.accepted(query).await,
        Err(AdmissionError::Denied("audit acknowledgement"))
    ));
}

#[tokio::test]
async fn a_journal_row_without_an_audit_fact_is_not_authority() {
    let history = ConnectionAuditHistory::local(
        Audit(Arc::new(|| Err(AuditReadError::NotFound))),
        Grants(grant_record()),
    );
    assert!(matches!(
        history.accepted(invocation_query()).await,
        Err(AdmissionError::Unavailable)
    ));
}

#[tokio::test]
async fn a_correlation_proof_must_match_the_exact_invocation() {
    struct OtherCorrelation;
    impl CorrelationProof for OtherCorrelation {
        async fn prove(&self, _query: &InvocationQuery) -> Result<AuditCorrelationId, AdmissionError> {
            Ok(AuditCorrelationId {
                value: "other-correlation".to_owned(),
            })
        }
    }

    let history = ConnectionAuditHistory::with_correlation_proof(
        Audit(Arc::new(|| Ok(audited()))),
        Grants(grant_record()),
        OtherCorrelation,
    );
    assert!(matches!(
        history.accepted(invocation_query()).await,
        Err(AdmissionError::Denied("audit correlation"))
    ));
}

#[tokio::test]
async fn an_identity_probe_fact_is_accepted_without_a_grant() {
    let audited = AuditedFact {
        acknowledgement: AuditAck::from_parts(
            "probe-event-1".to_owned(),
            "CONNECTION_AUDIT".to_owned(),
            4,
            false,
            identity_key(),
        ),
        fact: identity_fact(),
        correlation_assurance: CorrelationAssurance::CallerSupplied,
    };
    let history = IdentityProbeAuditHistory::local(Audit(Arc::new(move || Ok(audited.clone()))));
    let evidence = history
        .accepted(IdentityProbeAuditQuery {
            tenant_id: node("tenant-a"),
            attempt_ref: identity_key().attempt_ref().unwrap().clone(),
            invocation_id: identity_key().invocation().clone(),
            correlation_id: identity_key().correlation().clone(),
            connection: Some(connection_ref()),
        })
        .await
        .unwrap();
    assert_eq!(evidence.attempt_ref, *identity_key().attempt_ref().unwrap());
    assert_eq!(evidence.principal.value, "person-1");
    assert_eq!(evidence.acknowledgement.sequence, 4);
}
