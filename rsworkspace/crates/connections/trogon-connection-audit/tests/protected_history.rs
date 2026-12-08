#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::num::NonZeroUsize;

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_connection_audit::{
    AuditAuthorization, AuditEventKind, AuditFactKey, AuditReadError, AuditReadQuery, AuditWriteError,
    ConnectionAuditReader, ConnectionAuditStreamError, ConnectionAuditWriter, CorrelationAssurance,
    connection_audit_stream_config, provision_connection_audit_stream, relay_audit_event_id,
    validate_connection_audit_stream,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_proto::connections::audit::v1alpha1::{
    ConnectionAuditFact, ConnectionUseAccepted, ConnectionUseCompleted, ConnectionUseDenied, GrantedUse,
    ProviderRequestAbsence, connection_audit_fact, connection_use_completed,
};
use trogonai_proto::connections::types::v1alpha1::ConnectionUseResult;
use trogonai_proto::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionGrantId, ConnectionGrantRef,
    ConnectionId, ConnectionRef, ConnectionUseMode, ConnectorId, ConnectorReleaseId, ConnectorReleaseRef, Digest,
    InvocationId, PrincipalId, ProjectResourceParent, ProxyBindingId,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::policy::subjects::v1alpha1::{PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject};
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::session::sessions::v1alpha1::SessionId;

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
            resource_parent: MessageField::some(trogonai_proto::connections::types::v1alpha1::ConnectorReleaseParent {
                connector_id: MessageField::some(ConnectorId {
                    value: "linear".to_owned(),
                }),
            }),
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

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: "attempt-1".to_owned(),
        }),
        resource_parent: MessageField::some(project("custody")),
    }
}

fn invocation(value: &str) -> InvocationId {
    InvocationId {
        value: value.to_owned(),
    }
}

fn correlation(value: &str) -> AuditCorrelationId {
    AuditCorrelationId {
        value: value.to_owned(),
    }
}

fn granted_key(tenant: &str, invocation_id: &str) -> AuditFactKey {
    AuditFactKey::granted(
        node(tenant),
        connection_ref(),
        invocation(invocation_id),
        grant_ref(),
        correlation("correlation-1"),
    )
    .unwrap()
}

fn identity_key(tenant: &str, invocation_id: &str) -> AuditFactKey {
    AuditFactKey::identity_probe(
        node(tenant),
        connection_ref(),
        invocation(invocation_id),
        attempt_ref(),
        correlation("correlation-1"),
    )
    .unwrap()
}

fn permit_ref() -> PolicyRuleRef {
    PolicyRuleRef {
        kind: PolicyRuleKind::ConnectionPermission.into(),
        subject: MessageField::some(PolicySubject {
            subject: Some(policy_subject::Subject::Node(Box::new(node("tenant-a")))),
        }),
        stream_revision: 7,
    }
}

fn granted_use() -> GrantedUse {
    GrantedUse {
        session_id: MessageField::some(SessionId {
            value: "session-1".to_owned(),
        }),
        execution_attempt_id: "execution-attempt-1".to_owned(),
        plan_digest: MessageField::some(digest(3)),
        grant_ref: MessageField::some(grant_ref()),
    }
}

fn accepted_fact(key: &AuditFactKey) -> ConnectionAuditFact {
    let (authorization, permit_ref, mode, generation, proxy_binding_id) = match key.authorization() {
        AuditAuthorization::Granted(_) => (
            connection_audit_fact::Authorization::Granted(Box::new(granted_use())),
            MessageField::some(permit_ref()),
            Some(ConnectionUseMode::HttpProxy.into()),
            Some(3),
            MessageField::some(ProxyBindingId {
                value: "binding-1".to_owned(),
            }),
        ),
        AuditAuthorization::IdentityProbe(attempt) => (
            connection_audit_fact::Authorization::IdentityProbe(Box::new(attempt.clone())),
            MessageField::none(),
            None,
            None,
            MessageField::none(),
        ),
    };
    ConnectionAuditFact {
        connection_ref: MessageField::some(key.connection().clone()),
        tenant: MessageField::some(key.tenant().clone()),
        principal: MessageField::some(PrincipalId {
            value: "agent-1".to_owned(),
        }),
        invocation_id: MessageField::some(key.invocation().clone()),
        occurred_at: MessageField::some(Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
            ..Default::default()
        }),
        authorization: Some(authorization),
        permit_ref,
        fact: Some(connection_audit_fact::Fact::Accepted(Box::new(ConnectionUseAccepted {
            request_bytes: 42,
            budget_decisions: vec![],
        }))),
        proxy_binding_id,
        mode,
        authorization_generation: generation,
        ..Default::default()
    }
}

fn denied_fact(key: &AuditFactKey) -> ConnectionAuditFact {
    let mut fact = accepted_fact(key);
    fact.fact = Some(connection_audit_fact::Fact::Denied(Box::new(ConnectionUseDenied {
        result: ConnectionUseResult::CONNECTION_USE_RESULT_GRANT_MISMATCH.into(),
        budget_decisions: vec![],
    })));
    fact
}

fn completed_fact(key: &AuditFactKey) -> ConnectionAuditFact {
    let mut fact = accepted_fact(key);
    fact.fact = Some(connection_audit_fact::Fact::Completed(Box::new(
        ConnectionUseCompleted {
            result: ConnectionUseResult::CONNECTION_USE_RESULT_COMPLETED.into(),
            provider_request: Some(connection_use_completed::ProviderRequest::ProviderRequestAbsence(
                ProviderRequestAbsence::NotDispatched.into(),
            )),
            response_bytes: 0,
            total_duration: MessageField::some(Default::default()),
            ..Default::default()
        },
    )));
    fact
}

fn query(
    key: &AuditFactKey,
    connection: Option<trogonai_proto::connections::types::v1alpha1::ConnectionRef>,
) -> AuditReadQuery {
    AuditReadQuery::new(
        key.tenant().clone(),
        key.invocation().clone(),
        key.authorization().clone(),
        key.correlation().clone(),
        connection,
    )
    .unwrap()
}

#[test]
fn relay_deterministic_ids_match_the_reviewed_contract_vectors() {
    assert_eq!(
        relay_audit_event_id(
            "tenant-1",
            "project-1",
            "grant-1",
            "invocation-1",
            AuditEventKind::Acceptance
        )
        .unwrap(),
        "connection-proxy-audit-v1/cfdaa7cb3038eb7831fb0b6dcab1e6916e6c18337c70bede9db5acb3c2159025"
    );
    assert_eq!(
        relay_audit_event_id(
            "tenant-1",
            "project-1",
            "grant-1",
            "invocation-1",
            AuditEventKind::Completion
        )
        .unwrap(),
        "connection-proxy-audit-v1/2125a4ef16115d1669fa0bc0550d0894df567cbc7c0f49ad4dcc1268f138cb6d"
    );
}

#[test]
fn a_weakened_stream_configuration_is_refused() {
    let mut config = connection_audit_stream_config(NonZeroUsize::MIN);
    config.deny_delete = false;
    assert!(matches!(
        validate_connection_audit_stream(&config),
        Err(ConnectionAuditStreamError::Unprotected(_))
    ));

    let mut config = connection_audit_stream_config(NonZeroUsize::MIN);
    config.max_age = std::time::Duration::from_secs(60);
    assert!(matches!(
        validate_connection_audit_stream(&config),
        Err(ConnectionAuditStreamError::Unprotected(_))
    ));
}

#[tokio::test]
async fn an_accepted_exact_fact_is_authoritative_and_journal_only_is_not() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN)
        .await
        .expect("protected audit stream");
    let writer = ConnectionAuditWriter::new(js.clone(), stream.clone());
    let reader = ConnectionAuditReader::new(stream);
    let key = granted_key("tenant-a", "invocation-1");
    let fact = accepted_fact(&key);
    let event_id = relay_audit_event_id(
        "tenant-account-a",
        "session-project",
        "grant-1",
        "invocation-1",
        AuditEventKind::Acceptance,
    )
    .unwrap();

    let ack = writer.append_accepted(&key, &event_id, &fact).await.unwrap();
    assert_eq!(ack.event_id(), event_id);
    assert_eq!(ack.stream(), "CONNECTION_AUDIT");
    assert_eq!(ack.sequence(), 1);
    assert_eq!(ack.key().correlation(), key.correlation());

    let audited = reader.accepted(&query(&key, None)).await.unwrap();
    assert_eq!(audited.fact, fact);
    assert_eq!(audited.acknowledgement.sequence(), 1);
    assert_eq!(audited.correlation_assurance, CorrelationAssurance::CallerSupplied);

    let absent = AuditReadQuery::new(
        node("tenant-a"),
        invocation("invocation-without-a-fact"),
        key.authorization().clone(),
        correlation("correlation-1"),
        None,
    )
    .unwrap();
    assert!(matches!(reader.accepted(&absent).await, Err(AuditReadError::NotFound)));
}

#[tokio::test]
async fn cross_tenant_and_cross_authorization_lookups_are_refused() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN)
        .await
        .expect("protected audit stream");
    let writer = ConnectionAuditWriter::new(js.clone(), stream.clone());
    let reader = ConnectionAuditReader::new(stream);
    let key = granted_key("tenant-a", "invocation-1");
    let fact = accepted_fact(&key);
    let event_id = relay_audit_event_id(
        "tenant-account-a",
        "session-project",
        "grant-1",
        "invocation-1",
        AuditEventKind::Acceptance,
    )
    .unwrap();
    writer.append_accepted(&key, &event_id, &fact).await.unwrap();

    let other_tenant = AuditReadQuery::new(
        node("tenant-b"),
        key.invocation().clone(),
        key.authorization().clone(),
        key.correlation().clone(),
        Some(key.connection().clone()),
    )
    .unwrap();
    assert!(matches!(
        reader.accepted(&other_tenant).await,
        Err(AuditReadError::NotFound)
    ));

    let other_grant = AuditFactKey::granted(
        node("tenant-a"),
        key.connection().clone(),
        key.invocation().clone(),
        ConnectionGrantRef {
            grant_id: MessageField::some(ConnectionGrantId {
                value: "grant-2".to_owned(),
            }),
            resource_parent: MessageField::some(project("session-project")),
        },
        key.correlation().clone(),
    )
    .unwrap();
    assert!(matches!(
        reader
            .accepted(&query(&other_grant, Some(key.connection().clone())))
            .await,
        Err(AuditReadError::NotFound)
    ));

    let mut forged = fact.clone();
    forged.tenant = MessageField::some(node("tenant-b"));
    assert!(matches!(
        writer.append_accepted(&key, &event_id, &forged).await,
        Err(AuditWriteError::Key(_))
    ));
}

#[tokio::test]
async fn lost_ack_reconciles_by_deterministic_id_and_rejects_a_different_payload() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN)
        .await
        .expect("protected audit stream");
    let writer = ConnectionAuditWriter::new(js.clone(), stream.clone());
    let reader = ConnectionAuditReader::new(stream);
    let key = granted_key("tenant-a", "invocation-1");
    let fact = accepted_fact(&key);
    let event_id = relay_audit_event_id(
        "tenant-account-a",
        "session-project",
        "grant-1",
        "invocation-1",
        AuditEventKind::Acceptance,
    )
    .unwrap();

    let first = writer.append_accepted(&key, &event_id, &fact).await.unwrap();
    let recovered = writer.reconcile(&key, &event_id, &fact).await.unwrap();
    assert_eq!(recovered.sequence(), first.sequence());
    assert!(recovered.duplicate());

    let replay = writer.append_accepted(&key, &event_id, &fact).await.unwrap();
    assert_eq!(replay.sequence(), first.sequence());
    assert!(replay.duplicate());

    let mut conflicting = fact.clone();
    conflicting.principal = MessageField::some(PrincipalId {
        value: "agent-2".to_owned(),
    });
    assert!(matches!(
        writer.append_accepted(&key, &event_id, &conflicting).await,
        Err(AuditWriteError::Conflict)
    ));

    let audited = reader.accepted(&query(&key, None)).await.unwrap();
    assert_eq!(audited.fact, fact);
}

#[tokio::test]
async fn a_terminal_fact_withdraws_acceptance() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN)
        .await
        .expect("protected audit stream");
    let writer = ConnectionAuditWriter::new(js.clone(), stream.clone());
    let reader = ConnectionAuditReader::new(stream);
    let key = granted_key("tenant-a", "invocation-1");
    let accepted = accepted_fact(&key);
    let acceptance_id = relay_audit_event_id(
        "tenant-account-a",
        "session-project",
        "grant-1",
        "invocation-1",
        AuditEventKind::Acceptance,
    )
    .unwrap();
    writer.append_accepted(&key, &acceptance_id, &accepted).await.unwrap();

    let terminal = completed_fact(&key);
    let completion_id = relay_audit_event_id(
        "tenant-account-a",
        "session-project",
        "grant-1",
        "invocation-1",
        AuditEventKind::Completion,
    )
    .unwrap();
    writer.append_terminal(&key, &completion_id, &terminal).await.unwrap();

    assert!(matches!(
        reader.accepted(&query(&key, None)).await,
        Err(AuditReadError::NotAccepted(_))
    ));
}

#[tokio::test]
async fn a_standalone_denial_is_terminal_and_not_acceptance() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN)
        .await
        .expect("protected audit stream");
    let writer = ConnectionAuditWriter::new(js.clone(), stream.clone());
    let reader = ConnectionAuditReader::new(stream);
    let key = granted_key("tenant-a", "invocation-denied");
    let denied = denied_fact(&key);
    let event_id = relay_audit_event_id(
        "tenant-account-a",
        "session-project",
        "grant-1",
        "invocation-denied",
        AuditEventKind::Acceptance,
    )
    .unwrap();

    writer.append_terminal(&key, &event_id, &denied).await.unwrap();
    assert!(matches!(
        reader.accepted(&query(&key, None)).await,
        Err(AuditReadError::NotAccepted(_))
    ));
}

#[tokio::test]
async fn identity_probe_facts_use_attempt_parent_without_a_grant() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN)
        .await
        .expect("protected audit stream");
    let writer = ConnectionAuditWriter::new(js.clone(), stream.clone());
    let reader = ConnectionAuditReader::new(stream);
    let key = identity_key("tenant-a", "probe-invocation-1");
    let fact = accepted_fact(&key);
    let event_id = "connection-identity-probe-audit-v1/0123456789abcdef";

    writer.append_accepted(&key, event_id, &fact).await.unwrap();
    let audited = reader
        .accepted(&query(&key, Some(key.connection().clone())))
        .await
        .unwrap();
    assert_eq!(audited.fact.authorization, fact.authorization);

    let granted = AuditReadQuery::new(
        key.tenant().clone(),
        key.invocation().clone(),
        AuditAuthorization::Granted(grant_ref()),
        key.correlation().clone(),
        Some(key.connection().clone()),
    )
    .unwrap();
    assert!(matches!(reader.accepted(&granted).await, Err(AuditReadError::NotFound)));

    let mut with_grant_fields = fact.clone();
    with_grant_fields.mode = Some(ConnectionUseMode::HttpProxy.into());
    assert!(matches!(
        writer.append_accepted(&key, event_id, &with_grant_fields).await,
        Err(AuditWriteError::Key(_))
    ));
}
