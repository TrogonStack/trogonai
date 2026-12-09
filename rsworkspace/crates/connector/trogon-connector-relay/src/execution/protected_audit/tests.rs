#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::num::NonZeroUsize;

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_connection_audit::{
    AuditAuthorization, AuditFactKey, AuditReadError, AuditReadQuery, CONNECTION_AUDIT_STREAM_NAME,
    ConnectionAuditReader, ConnectionAuditWriter, provision_connection_audit_stream,
};
use trogon_decider_runtime::InMemoryStore;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secrets_service::broker::admission::{
    AdmissionError, ConnectionAuditHistory, ConnectionGrantRecord, ConnectionGrantStateSource, InvocationAuditSource,
    InvocationQuery,
};
use trogonai_proto::connections::audit::v1alpha1::{
    ConnectionAuditFact, ConnectionUseAccepted, GrantedUse, connection_audit_fact,
};
use trogonai_proto::connections::grants::state::v1alpha1::ConnectionGrant;
use trogonai_proto::connections::grants::v1alpha1::{ConnectionGrantLifecycle, ConnectionGrantTerms};
use trogonai_proto::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, ConnectionId, ConnectionRef, ConnectionUseMode,
    ConnectorId, ConnectorReleaseId, ConnectorReleaseRef, Digest, InvocationId, PrincipalId, ProjectResourceParent,
    ProxyBindingId,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::session::sessions::v1alpha1::SessionId;

use super::{ConnectionAuditWriterAdapter, RelayJournalCorrelation};
use crate::execution::AcceptanceAcknowledgement;
use crate::journal::{ClaimInvocation, DeciderJournal, RecordAcceptance, RelayInvocationKey, RelayJournal};

const TENANT: &str = "tenant-a";
const GRANT_PROJECT: &str = "session-project";
const CONNECTION_PROJECT: &str = "custody-project";
const GRANT_ID: &str = "grant-1";
const INVOCATION: &str = "invocation-1";
const CORRELATION: &str = "correlation-1";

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
        resource_parent: MessageField::some(project(CONNECTION_PROJECT)),
    }
}

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: MessageField::some(ConnectionGrantId {
            value: GRANT_ID.to_owned(),
        }),
        resource_parent: MessageField::some(project(GRANT_PROJECT)),
    }
}

fn invocation() -> InvocationId {
    InvocationId {
        value: INVOCATION.to_owned(),
    }
}

fn correlation() -> AuditCorrelationId {
    AuditCorrelationId {
        value: CORRELATION.to_owned(),
    }
}

fn audit_key() -> AuditFactKey {
    AuditFactKey::granted(node(TENANT), connection_ref(), invocation(), grant_ref(), correlation()).unwrap()
}

fn accepted_fact() -> ConnectionAuditFact {
    ConnectionAuditFact {
        connection_ref: MessageField::some(connection_ref()),
        tenant: MessageField::some(node(TENANT)),
        principal: MessageField::some(PrincipalId {
            value: "agent-1".to_owned(),
        }),
        invocation_id: MessageField::some(invocation()),
        occurred_at: MessageField::some(Timestamp {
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
        fact: Some(connection_audit_fact::Fact::Accepted(Box::new(ConnectionUseAccepted {
            request_bytes: 42,
            budget_decisions: Vec::new(),
        }))),
        proxy_binding_id: MessageField::some(ProxyBindingId {
            value: "binding-1".to_owned(),
        }),
        mode: Some(ConnectionUseMode::HttpProxy.into()),
        authorization_generation: Some(1),
        ..Default::default()
    }
}

fn grant_record() -> ConnectionGrantRecord {
    let reference = grant_ref();
    ConnectionGrantRecord {
        grant_ref: reference.clone(),
        grant: ConnectionGrant {
            grant_id: reference.grant_id.clone(),
            terms: MessageField::some(ConnectionGrantTerms {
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

fn broker_query() -> InvocationQuery {
    InvocationQuery {
        tenant_id: node(TENANT),
        grant_ref: grant_ref(),
        invocation_id: invocation(),
        correlation_id: correlation(),
    }
}

fn journal_key() -> RelayInvocationKey {
    RelayInvocationKey::new(TENANT, GRANT_PROJECT, GRANT_ID, INVOCATION).unwrap()
}

async fn journal_with_acceptance(event_id: &str, stream: &str, sequence: u64) -> DeciderJournal<InMemoryStore> {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = journal_key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 7))
        .await
        .unwrap();
    let acknowledgement =
        AcceptanceAcknowledgement::from_durable_ack(event_id, stream, sequence, invocation(), correlation()).unwrap();
    journal
        .record_acceptance(RecordAcceptance::new(key, 7, acknowledgement))
        .await
        .unwrap();
    journal
}

#[derive(Clone)]
struct Grants(ConnectionGrantRecord);

impl ConnectionGrantStateSource for Grants {
    async fn grant_state(&self, _reference: &ConnectionGrantRef) -> Result<ConnectionGrantRecord, AdmissionError> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn an_accepted_fact_is_readable_through_the_real_broker_audit_query() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN).await.unwrap();
    let adapter = ConnectionAuditWriterAdapter::new(ConnectionAuditWriter::new(js.clone(), stream.clone()));
    let key = audit_key();
    let fact = accepted_fact();
    let event_id = journal_key().acceptance_event_id();

    let acknowledgement = adapter.append_accepted(&key, &event_id, &fact).await.unwrap();
    assert_eq!(acknowledgement.stream(), CONNECTION_AUDIT_STREAM_NAME);
    assert_eq!(acknowledgement.sequence(), 1);

    let journal = journal_with_acceptance(&event_id, acknowledgement.stream(), acknowledgement.sequence()).await;
    let history = ConnectionAuditHistory::with_correlation_proof(
        ConnectionAuditReader::new(stream),
        Grants(grant_record()),
        RelayJournalCorrelation::new(journal),
    );

    let audited = history.accepted(broker_query()).await.unwrap();
    assert_eq!(audited.fact, fact);
    assert_eq!(audited.acknowledgement.event_id, event_id);
    assert_eq!(audited.acknowledgement.stream, CONNECTION_AUDIT_STREAM_NAME);
    assert_eq!(audited.acknowledgement.sequence, acknowledgement.sequence());
    assert_eq!(audited.acknowledgement.correlation_id, correlation());
}

#[tokio::test]
async fn a_mis_scoped_key_is_refused_and_nothing_is_stored() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN).await.unwrap();
    let adapter = ConnectionAuditWriterAdapter::new(ConnectionAuditWriter::new(js.clone(), stream.clone()));
    let fact = accepted_fact();
    let event_id = journal_key().acceptance_event_id();
    let other_connection = ConnectionRef {
        connection_id: MessageField::some(ConnectionId {
            value: "connection-2".to_owned(),
        }),
        ..connection_ref()
    };
    let wrong_key = AuditFactKey::granted(
        node(TENANT),
        other_connection.clone(),
        invocation(),
        grant_ref(),
        correlation(),
    )
    .unwrap();

    let error = adapter.append_accepted(&wrong_key, &event_id, &fact).await.unwrap_err();
    assert!(matches!(error, super::ConnectionAuditAdapterError::Write(_)));

    let reader = ConnectionAuditReader::new(stream);
    let query = AuditReadQuery::new(
        node(TENANT),
        invocation(),
        AuditAuthorization::Granted(grant_ref()),
        correlation(),
        Some(connection_ref()),
    )
    .unwrap();
    assert!(matches!(reader.accepted(&query).await, Err(AuditReadError::NotFound)));
}

#[tokio::test]
async fn a_correlation_that_is_not_in_the_acknowledged_journal_row_is_refused() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN).await.unwrap();
    let adapter = ConnectionAuditWriterAdapter::new(ConnectionAuditWriter::new(js.clone(), stream.clone()));
    let key = audit_key();
    let fact = accepted_fact();
    let event_id = journal_key().acceptance_event_id();
    let acknowledgement = adapter.append_accepted(&key, &event_id, &fact).await.unwrap();
    let journal = journal_with_acceptance(&event_id, acknowledgement.stream(), acknowledgement.sequence()).await;
    let history = ConnectionAuditHistory::with_correlation_proof(
        ConnectionAuditReader::new(stream),
        Grants(grant_record()),
        RelayJournalCorrelation::new(journal),
    );
    let query = InvocationQuery {
        correlation_id: AuditCorrelationId {
            value: "another-correlation".to_owned(),
        },
        ..broker_query()
    };

    assert!(matches!(
        history.accepted(query).await,
        Err(AdmissionError::Denied("audit correlation"))
    ));
}

#[tokio::test]
async fn a_journal_acceptance_alone_is_not_an_audit_fact() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let stream = provision_connection_audit_stream(&js, NonZeroUsize::MIN).await.unwrap();
    let journal = journal_with_acceptance(&journal_key().acceptance_event_id(), CONNECTION_AUDIT_STREAM_NAME, 1).await;
    let history = ConnectionAuditHistory::with_correlation_proof(
        ConnectionAuditReader::new(stream),
        Grants(grant_record()),
        RelayJournalCorrelation::new(journal),
    );

    assert!(matches!(
        history.accepted(broker_query()).await,
        Err(AdmissionError::Unavailable)
    ));
}
