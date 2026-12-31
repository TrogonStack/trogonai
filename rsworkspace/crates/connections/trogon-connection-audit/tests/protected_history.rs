#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::num::NonZeroUsize;

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_connection_audit::{
    AuditAuthorization, AuditEventKind, AuditFactKey, AuditFactKeyError, AuditReadError, AuditReadQuery,
    AuditWriteError, ConnectionAuditReader, ConnectionAuditStreamError, ConnectionAuditWriter, CorrelationAssurance,
    connection_audit_stream_config, key_from_fact, provision_connection_audit_stream, relay_audit_event_id,
    validate_connection_audit_stream,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    ConnectionAuditFact, ConnectionUseAccepted, ConnectionUseCompleted, ConnectionUseDenied, GrantedUse,
    ModelInferenceUse, ProviderRequestAbsence, WorkloadUse, connection_audit_fact, connection_use_completed,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionGrantId, ConnectionGrantRef,
    ConnectionId, ConnectionRef, ConnectionUseMode, ConnectionUseResult, ConnectorId, ConnectorReleaseId,
    ConnectorReleaseRef, Digest, InvocationId, McpBindingId, McpToolName, PrincipalId, ProjectResourceParent,
    ProviderAccountRef, ProxyBindingId, provider_account_ref,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;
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

fn workload_grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: MessageField::some(ConnectionGrantId {
            value: "grant-1".to_owned(),
        }),
        resource_parent: MessageField::some(project("custody")),
    }
}

fn workload_use() -> WorkloadUse {
    WorkloadUse {
        grant_ref: MessageField::some(workload_grant_ref()),
        principal: MessageField::some(WorkloadPrincipal {
            spiffe_id: "spiffe://example.test/files/replica-1".to_owned(),
            tenant: "tenant-a".to_owned(),
            project: "files".to_owned(),
            role: WorkloadRole::Files.into(),
            application_id: None,
        }),
        purpose: WorkloadPurpose::FileImport.into(),
        file_import_id: MessageField::some(FileImportId {
            value: "3f8f0e0a-8c52-5c2e-9e42-d0c2c0e6b1a0".to_owned(),
        }),
        provider_account: MessageField::some(ProviderAccountRef {
            account: Some(provider_account_ref::Account::SlackTeamId("T123".to_owned())),
        }),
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

fn workload_key(tenant: &str, invocation_id: &str) -> AuditFactKey {
    let mut workload = workload_use();
    if tenant != "tenant-a" {
        workload.principal.as_option_mut().unwrap().tenant = tenant.to_owned();
    }
    AuditFactKey::workload(
        node(tenant),
        connection_ref(),
        invocation(invocation_id),
        workload,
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

fn workload_permit_ref() -> PolicyRuleRef {
    PolicyRuleRef {
        kind: PolicyRuleKind::ConnectionPermission.into(),
        subject: MessageField::some(PolicySubject {
            subject: Some(policy_subject::Subject::Workload(WorkloadRole::Files.into())),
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
    let (authorization, permit_ref, principal, mode, generation, proxy_binding_id) = match key.authorization() {
        AuditAuthorization::Granted(_) => (
            connection_audit_fact::Authorization::Granted(Box::new(granted_use())),
            MessageField::some(permit_ref()),
            PrincipalId {
                value: "agent-1".to_owned(),
            },
            Some(ConnectionUseMode::HttpProxy.into()),
            Some(3),
            MessageField::some(ProxyBindingId {
                value: "binding-1".to_owned(),
            }),
        ),
        AuditAuthorization::Workload(workload) => {
            let workload = workload.clone();
            let principal = workload
                .principal
                .as_option()
                .expect("workload principal")
                .spiffe_id
                .clone();
            (
                connection_audit_fact::Authorization::Workload(Box::new(workload)),
                MessageField::some(workload_permit_ref()),
                PrincipalId { value: principal },
                Some(ConnectionUseMode::HttpProxy.into()),
                Some(3),
                MessageField::some(ProxyBindingId {
                    value: "binding-1".to_owned(),
                }),
            )
        }
        AuditAuthorization::ModelInference(model) => (
            connection_audit_fact::Authorization::ModelInference(Box::new(model.clone())),
            MessageField::some(workload_permit_ref()),
            PrincipalId {
                value: model.principal.spiffe_id.clone(),
            },
            Some(ConnectionUseMode::HttpProxy.into()),
            Some(3),
            MessageField::some(ProxyBindingId {
                value: "binding-1".to_owned(),
            }),
        ),
        AuditAuthorization::IdentityProbe(attempt) => (
            connection_audit_fact::Authorization::IdentityProbe(Box::new(attempt.clone())),
            MessageField::none(),
            PrincipalId {
                value: "probe-1".to_owned(),
            },
            None,
            None,
            MessageField::none(),
        ),
    };
    ConnectionAuditFact {
        connection_ref: MessageField::some(key.connection().clone()),
        tenant: MessageField::some(key.tenant().clone()),
        principal: MessageField::some(principal),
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
    connection: Option<trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionRef>,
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

#[test]
fn workload_fact_requires_http_proxy_mode() {
    let key = workload_key("tenant-a", "workload-invocation-1");
    let mut fact = accepted_fact(&key);
    assert_eq!(key_from_fact(&fact, key.correlation().clone()), Ok(key.clone()));
    for mode in [
        None,
        Some(ConnectionUseMode::TokenIssuance),
        Some(ConnectionUseMode::McpSession),
    ] {
        fact.mode = mode.map(Into::into);
        assert_eq!(
            key_from_fact(&fact, key.correlation().clone()),
            Err(AuditFactKeyError::FactAuthorizationMismatch),
            "mode {mode:?}"
        );
    }
}

#[test]
fn workload_fact_requires_a_nonempty_proxy_binding() {
    let key = workload_key("tenant-a", "workload-invocation-1");
    let mut fact = accepted_fact(&key);
    for binding in [
        MessageField::none(),
        MessageField::some(ProxyBindingId::default()),
        MessageField::some(ProxyBindingId { value: " ".to_owned() }),
        MessageField::some(ProxyBindingId { value: "a".repeat(129) }),
    ] {
        fact.proxy_binding_id = binding;
        assert_eq!(
            key_from_fact(&fact, key.correlation().clone()),
            Err(AuditFactKeyError::FactAuthorizationMismatch)
        );
    }
}

#[test]
fn workload_fact_requires_http_only_provenance() {
    let key = workload_key("tenant-a", "workload-invocation-1");
    let mut with_binding = accepted_fact(&key);
    with_binding.mcp_binding_id = MessageField::some(McpBindingId {
        value: "mcp-binding".to_owned(),
    });
    let mut with_tool = accepted_fact(&key);
    with_tool.mcp_tool = MessageField::some(McpToolName {
        value: "search".to_owned(),
    });
    for fact in [with_binding, with_tool] {
        assert_eq!(
            key_from_fact(&fact, key.correlation().clone()),
            Err(AuditFactKeyError::FactAuthorizationMismatch)
        );
    }
}

#[tokio::test]
async fn workload_facts_round_trip_with_attested_holder_and_file_attribution() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN)
        .await
        .expect("protected audit stream");
    let writer = ConnectionAuditWriter::new(js.clone(), stream.clone());
    let reader = ConnectionAuditReader::new(stream);
    let key = workload_key("tenant-a", "workload-invocation-1");
    let fact = accepted_fact(&key);
    let event_id = relay_audit_event_id(
        "tenant-a",
        "custody",
        "grant-1",
        "workload-invocation-1",
        AuditEventKind::Acceptance,
    )
    .unwrap();

    writer.append_accepted(&key, &event_id, &fact).await.unwrap();
    let audited = reader.accepted(&query(&key, None)).await.unwrap();
    assert_eq!(audited.fact, fact);
    let Some(connection_audit_fact::Authorization::Workload(workload)) = audited.fact.authorization.as_ref() else {
        panic!("expected workload authorization");
    };
    assert_eq!(workload.purpose.as_known(), Some(WorkloadPurpose::FileImport));
    assert_eq!(
        workload.file_import_id.as_option().map(|id| id.value.as_str()),
        Some("3f8f0e0a-8c52-5c2e-9e42-d0c2c0e6b1a0")
    );
    assert_eq!(
        workload
            .principal
            .as_option()
            .map(|principal| principal.spiffe_id.as_str()),
        Some("spiffe://example.test/files/replica-1")
    );
    assert_eq!(
        audited
            .fact
            .principal
            .as_option()
            .map(|principal| principal.value.as_str()),
        Some("spiffe://example.test/files/replica-1")
    );

    let mut wrong_import = workload_use();
    wrong_import.file_import_id = MessageField::some(FileImportId {
        value: "00000000-0000-5000-8000-000000000000".to_owned(),
    });
    let wrong_import = AuditReadQuery::new(
        key.tenant().clone(),
        key.invocation().clone(),
        AuditAuthorization::Workload(wrong_import),
        key.correlation().clone(),
        Some(key.connection().clone()),
    )
    .unwrap();
    assert!(matches!(
        reader.accepted(&wrong_import).await,
        Err(AuditReadError::NotFound)
    ));

    let mut wrong_account = workload_use();
    wrong_account.provider_account = MessageField::some(ProviderAccountRef {
        account: Some(provider_account_ref::Account::SlackTeamId("T999".to_owned())),
    });
    let wrong_account = AuditReadQuery::new(
        key.tenant().clone(),
        key.invocation().clone(),
        AuditAuthorization::Workload(wrong_account),
        key.correlation().clone(),
        Some(key.connection().clone()),
    )
    .unwrap();
    assert!(matches!(
        reader.accepted(&wrong_account).await,
        Err(AuditReadError::NotFound)
    ));

    let mut wrong_purpose = fact.clone();
    let Some(connection_audit_fact::Authorization::Workload(workload)) = wrong_purpose.authorization.as_mut() else {
        panic!("expected workload authorization");
    };
    workload.purpose = WorkloadPurpose::Unspecified.into();
    assert!(matches!(
        writer.append_accepted(&key, &event_id, &wrong_purpose).await,
        Err(AuditWriteError::Key(_))
    ));

    let mut wrong_holder = fact.clone();
    let Some(connection_audit_fact::Authorization::Workload(workload)) = wrong_holder.authorization.as_mut() else {
        panic!("expected workload authorization");
    };
    let principal = workload.principal.as_option_mut().unwrap();
    principal.role = WorkloadRole::Agent.into();
    principal.application_id = Some("agent-1".to_owned());
    assert!(matches!(
        writer.append_accepted(&key, &event_id, &wrong_holder).await,
        Err(AuditWriteError::Key(_))
    ));

    let mut missing_import = fact.clone();
    let Some(connection_audit_fact::Authorization::Workload(workload)) = missing_import.authorization.as_mut() else {
        panic!("expected workload authorization");
    };
    workload.file_import_id = MessageField::none();
    assert!(matches!(
        writer.append_accepted(&key, &event_id, &missing_import).await,
        Err(AuditWriteError::Key(_))
    ));

    let mut wrong_account = fact.clone();
    let Some(connection_audit_fact::Authorization::Workload(workload)) = wrong_account.authorization.as_mut() else {
        panic!("expected workload authorization");
    };
    workload.provider_account = MessageField::some(ProviderAccountRef {
        account: Some(provider_account_ref::Account::SlackTeamId("T999".to_owned())),
    });
    assert!(matches!(
        writer.append_accepted(&key, &event_id, &wrong_account).await,
        Err(AuditWriteError::Key(_))
    ));

    let mut wrong_import = fact.clone();
    let Some(connection_audit_fact::Authorization::Workload(workload)) = wrong_import.authorization.as_mut() else {
        panic!("expected workload authorization");
    };
    workload.file_import_id = MessageField::some(FileImportId {
        value: "00000000-0000-5000-8000-000000000000".to_owned(),
    });
    assert!(matches!(
        writer.append_accepted(&key, &event_id, &wrong_import).await,
        Err(AuditWriteError::Key(_))
    ));

    let mut agent_attribution = fact;
    agent_attribution.principal = MessageField::some(PrincipalId {
        value: "agent-1".to_owned(),
    });
    assert!(matches!(
        writer.append_accepted(&key, &event_id, &agent_attribution).await,
        Err(AuditWriteError::Key(_))
    ));
}

#[test]
fn model_gateway_use_requires_the_custody_project_and_person_delegation() {
    let mut usage = workload_use();
    let principal = usage.principal.as_option_mut().unwrap();
    principal.role = WorkloadRole::LlmGateway.into();
    principal.project = "custody".into();
    principal.spiffe_id = "spiffe://example.test/gateway/one".into();
    usage.purpose = WorkloadPurpose::ModelInference.into();
    assert!(
        AuditFactKey::workload(
            node("tenant-a"),
            connection_ref(),
            invocation("gateway"),
            usage.clone(),
            correlation("correlation-1")
        )
        .is_err()
    );
    let mut usage = ModelInferenceUse {
        grant_ref: usage.grant_ref,
        principal: usage.principal,
        purpose: usage.purpose,
    };
    let key_for = |usage| {
        AuditFactKey::model_inference(
            node("tenant-a"),
            connection_ref(),
            invocation("gateway"),
            usage,
            correlation("correlation-1"),
        )
    };
    let key = key_for(usage.clone()).unwrap();
    usage.principal.as_option_mut().unwrap().project = "another".into();
    assert!(key_for(usage).is_err());

    let mut fact = accepted_fact(&key);
    assert!(key.validate_fact(&fact).is_err());
    fact.permit_ref.as_option_mut().unwrap().subject = MessageField::some(PolicySubject {
        subject: Some(policy_subject::Subject::Workload(WorkloadRole::LlmGateway.into())),
    });
    assert!(key.validate_fact(&fact).is_err());
    fact.delegation = MessageField::some(trogonai_connection_audit_proto::audit::v1alpha1::DelegatedUse {
        owner: MessageField::some(PrincipalId { value: "owner".into() }),
        delegating_permit_ref: fact.permit_ref.clone(),
    });
    assert_eq!(key_from_fact(&fact, key.correlation().clone()).unwrap(), key);
    fact.permit_ref.as_option_mut().unwrap().stream_revision += 1;
    assert!(key.validate_fact(&fact).is_err());
}
