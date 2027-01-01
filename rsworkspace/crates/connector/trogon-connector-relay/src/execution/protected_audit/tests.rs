#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::num::NonZeroUsize;
use std::time::Duration;

use async_nats::jetstream::{kv, stream::RawMessageErrorKind};
use buffa::{Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use tokio_util::sync::CancellationToken;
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
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    ConnectionAuditFact, ConnectionUseAccepted, GrantedUse, ModelInferenceUse, ProviderRequestAbsence, WorkloadUse,
    connection_audit_fact, connection_use_completed,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, ConnectionId, ConnectionRef, ConnectionUseMode,
    ConnectionUseResult, ConnectorId, ConnectorReleaseId, ConnectorReleaseRef, Digest, InvocationId, McpBindingId,
    McpToolName, PrincipalId, ProjectResourceParent, ProviderAccountRef, ProxyBindingId, provider_account_ref,
};
use trogonai_connections_proto::grants::state::v1alpha1::ConnectionGrant;
use trogonai_connections_proto::grants::v1alpha1::{
    ConnectionGrantLifecycle, ConnectionGrantTerms, SessionAttemptHolder, connection_grant_terms,
};
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::{AgentConfigurationRef, AgentRevisionRef};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::{ConnectionAuditWriterAdapter, RelayJournalCorrelation};
use crate::execution::AcceptanceAcknowledgement;
use crate::execution::completion_outbox::{CompletionAuditOutbox, publish_completion};
use crate::journal::{
    ClaimInvocation, DeciderJournal, RESTORE_FENCE_BUCKET, RecordAcceptance, RecordSendIntent, RecordTerminal,
    RelayCompletionDetails, RelayInvocationKey, RelayJournal, RestoreFence, protected_relay_stream_config,
    provision_jetstream_journal,
};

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
            resource_parent: MessageField::some(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectorReleaseParent {
                    connector_id: MessageField::some(ConnectorId {
                        value: "linear".to_owned(),
                    }),
                },
            ),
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

fn workload_use() -> WorkloadUse {
    WorkloadUse {
        grant_ref: MessageField::some(grant_ref()),
        principal: MessageField::some(WorkloadPrincipal {
            spiffe_id: "spiffe://example.test/files/replica-1".to_owned(),
            tenant: TENANT.to_owned(),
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

fn session_attempt() -> SessionAttemptHolder {
    SessionAttemptHolder {
        session_id: MessageField::some(SessionId {
            value: "session-1".to_owned(),
        }),
        execution_attempt_id: "execution-attempt-1".to_owned(),
        agent_revision_ref: MessageField::some(AgentRevisionRef {
            agent_id: "agent-1".to_owned(),
            revision_number: 1,
            configuration: MessageField::some(AgentConfigurationRef::default()),
        }),
        plan_digest: MessageField::some(digest(3)),
    }
}

fn accepted_fact() -> ConnectionAuditFact {
    let holder = session_attempt();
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
            session_id: holder.session_id,
            execution_attempt_id: holder.execution_attempt_id,
            plan_digest: holder.plan_digest,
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
                holder: Some(connection_grant_terms::Holder::SessionAttempt(Box::new(
                    session_attempt(),
                ))),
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

#[tokio::test]
async fn completion_outbox_replays_the_durable_outcome_without_duplicating_the_audit_fact() {
    replay_completion_outbox(
        accepted_fact(),
        RelayCompletionDetails::Completed {
            result: "upstream".to_owned(),
            response_bytes: 21,
        },
        Some(201),
        21,
        ConnectionUseResult::Completed,
    )
    .await;
}

#[tokio::test]
async fn completion_outbox_replays_an_mcp_tool_result_without_http_metadata() {
    let fact = ConnectionAuditFact {
        mode: Some(ConnectionUseMode::McpSession.into()),
        proxy_binding_id: MessageField::none(),
        mcp_binding_id: MessageField::some(McpBindingId {
            value: "binding-1".to_owned(),
        }),
        mcp_tool: MessageField::some(McpToolName {
            value: "read_resource".to_owned(),
        }),
        ..accepted_fact()
    };
    replay_completion_outbox(
        fact,
        RelayCompletionDetails::Completed {
            result: "mcp_tool".to_owned(),
            response_bytes: 0,
        },
        None,
        0,
        ConnectionUseResult::Completed,
    )
    .await;
}

#[tokio::test]
async fn completion_outbox_records_input_rejection_as_not_dispatched() {
    replay_completion_outbox(
        accepted_fact(),
        RelayCompletionDetails::NotSent {
            reason: "INPUT_REJECTED".to_owned(),
        },
        None,
        0,
        ConnectionUseResult::InputRejected,
    )
    .await;
}

async fn replay_completion_outbox(
    acceptance: ConnectionAuditFact,
    outcome: RelayCompletionDetails,
    status: Option<u16>,
    response_bytes: u64,
    expected_result: ConnectionUseResult,
) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let audit = provision_connection_audit_stream(&js, NonZeroUsize::MIN).await.unwrap();
    let writer = ConnectionAuditWriter::new(js.clone(), audit.clone());

    let restore_server = JetStreamTestServer::start().await;
    let restore_js = restore_server.jetstream().await;
    let restore_bucket = restore_js
        .create_key_value(kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let restore_fence = RestoreFence::new(restore_bucket);
    restore_fence.advance().await.unwrap();
    let prefix = "connector-relay.journal";
    let journal = provision_jetstream_journal(
        &js,
        protected_relay_stream_config("CONNECTOR_RELAY_JOURNAL", prefix).unwrap(),
        kv::Config {
            bucket: "connector-relay-journal-snapshots".to_owned(),
            ..Default::default()
        },
        prefix,
        restore_fence.clone(),
    )
    .await
    .unwrap();
    let key = journal_key();
    let accepted = writer
        .append_accepted(&audit_key(), &key.acceptance_event_id(), &acceptance)
        .await
        .unwrap();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 7).unwrap())
        .await
        .unwrap();
    let receipt = AcceptanceAcknowledgement::from_durable_ack(
        accepted.event_id(),
        accepted.stream(),
        accepted.sequence(),
        invocation(),
        correlation(),
    )
    .unwrap();
    let input_rejected = expected_result == ConnectionUseResult::InputRejected;
    let record = RecordAcceptance::new(key.clone(), 7, receipt).unwrap();
    let record = if input_rejected {
        record.with_input_rejection()
    } else {
        record
    };
    journal.record_acceptance(record).await.unwrap();
    let correlation_proof = RelayJournalCorrelation::open(
        &js,
        "CONNECTOR_RELAY_JOURNAL",
        "connector-relay-journal-snapshots",
        prefix,
        &restore_js,
    )
    .await
    .unwrap();
    let history =
        ConnectionAuditHistory::with_correlation_proof(writer.reader(), Grants(grant_record()), correlation_proof);
    let has_send_intent = !matches!(outcome, RelayCompletionDetails::NotSent { .. });
    if !input_rejected {
        assert_eq!(
            history.accepted(broker_query()).await.unwrap().acknowledgement.sequence,
            accepted.sequence()
        );
        if has_send_intent {
            journal
                .record_send_intent(RecordSendIntent::new(key.clone(), 7).unwrap())
                .await
                .unwrap();
        }
        let terminal = RecordTerminal::new(key.clone(), 7, outcome).unwrap();
        let terminal = match status {
            Some(status) => terminal.with_provider_status(status).unwrap(),
            None => terminal,
        };
        journal.record_terminal(terminal).await.unwrap();
    }
    assert!(
        matches!(history.accepted(broker_query()).await, Err(AdmissionError::Denied(_))),
        "the terminal relay journal must withdraw Broker admission before completion publication",
    );

    let outbox = CompletionAuditOutbox::open(journal.clone(), writer.clone(), prefix.to_owned())
        .await
        .unwrap();
    let shutdown = CancellationToken::new();
    let worker = tokio::spawn(outbox.run(shutdown.clone()));
    let message = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match audit.get_raw_message(accepted.sequence() + 1).await {
                Ok(message) => break message,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("could not read completion audit: {error}"),
            }
        }
    })
    .await;
    shutdown.cancel();
    worker.await.unwrap().unwrap();

    let message = message.expect("the outbox should publish a completion for the durable result");
    let completed = ConnectionAuditFact::decode_from_slice(&message.payload).unwrap();
    assert_eq!(completed.mode, acceptance.mode);
    assert_eq!(completed.mcp_tool, acceptance.mcp_tool);
    let Some(connection_audit_fact::Fact::Completed(outcome)) = completed.fact.as_ref() else {
        panic!("the audit fact should be a completion");
    };
    assert_eq!(outcome.provider_status_code, status.map(u32::from));
    assert_eq!(outcome.provider_status_class.is_some(), status.is_some());
    assert_eq!(outcome.response_bytes, response_bytes);
    assert_eq!(outcome.result, expected_result);
    let absence = match (has_send_intent, status) {
        (false, _) => ProviderRequestAbsence::NotDispatched,
        (true, Some(_)) => ProviderRequestAbsence::NotProvidedByProvider,
        (true, None) => ProviderRequestAbsence::McpToolResponse,
    };
    assert_eq!(
        outcome.provider_request,
        Some(connection_use_completed::ProviderRequest::ProviderRequestAbsence(
            absence.into()
        ))
    );
    let query = AuditReadQuery::new(
        node(TENANT),
        invocation(),
        AuditAuthorization::Granted(grant_ref()),
        correlation(),
        Some(connection_ref()),
    )
    .unwrap();
    assert!(matches!(
        writer.reader().accepted(&query).await,
        Err(AuditReadError::NotAccepted(_))
    ));
    let state = journal.load(&key).await.unwrap();
    publish_completion(&writer, &state, completed.occurred_at.as_option().unwrap().clone())
        .await
        .unwrap();
    assert!(
        writer
            .append_completion_after(&accepted, "different-terminal-id", &completed)
            .await
            .is_err()
    );
    assert!(matches!(
        audit.get_raw_message(message.sequence + 1).await,
        Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound
    ));
    restore_fence.advance().await.unwrap();
    assert!(matches!(
        history.accepted(broker_query()).await,
        Err(AdmissionError::Unavailable)
    ));
}

async fn journal_with_acceptance(event_id: &str, stream: &str, sequence: u64) -> DeciderJournal<InMemoryStore> {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = journal_key();
    journal
        .claim(ClaimInvocation::new(key.clone(), "binding-1", 7).unwrap())
        .await
        .unwrap();
    let acknowledgement =
        AcceptanceAcknowledgement::from_durable_ack(event_id, stream, sequence, invocation(), correlation()).unwrap();
    journal
        .record_acceptance(RecordAcceptance::new(key, 7, acknowledgement).unwrap())
        .await
        .unwrap();
    journal
}

#[tokio::test]
async fn workload_acceptance_state_retains_the_exact_audit_authorization() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = journal_key();
    journal
        .claim(
            ClaimInvocation::new(key.clone(), "binding-1", 7)
                .unwrap()
                .with_workload(true),
        )
        .await
        .unwrap();
    let acknowledgement =
        AcceptanceAcknowledgement::from_durable_ack("event-1", "CONNECTION_AUDIT", 1, invocation(), correlation())
            .unwrap();
    let workload = workload_use();
    journal
        .record_acceptance(
            RecordAcceptance::new(key.clone(), 7, acknowledgement)
                .unwrap()
                .with_workload_use(workload.clone())
                .unwrap(),
        )
        .await
        .unwrap();

    let state = journal.load(&key).await.unwrap();
    assert!(state.is_workload());
    assert_eq!(state.workload_use(), Some(&workload));
}

#[tokio::test]
async fn gateway_journal_replays_model_evidence_and_rejects_mixed_files_evidence() {
    let journal = DeciderJournal::new(InMemoryStore::new());
    let key = journal_key();
    journal
        .claim(
            ClaimInvocation::new(key.clone(), "binding-1", 7)
                .unwrap()
                .with_workload(true),
        )
        .await
        .unwrap();
    let model = ModelInferenceUse {
        grant_ref: MessageField::some(grant_ref()),
        principal: MessageField::some(WorkloadPrincipal {
            spiffe_id: "spiffe://example.test/gateway/one".to_owned(),
            tenant: TENANT.to_owned(),
            project: GRANT_PROJECT.to_owned(),
            role: WorkloadRole::LlmGateway.into(),
            application_id: None,
        }),
        purpose: WorkloadPurpose::ModelInference.into(),
    };
    let acknowledgement =
        AcceptanceAcknowledgement::from_durable_ack("event-1", "CONNECTION_AUDIT", 1, invocation(), correlation())
            .unwrap();
    let command = RecordAcceptance::new(key.clone(), 7, acknowledgement)
        .unwrap()
        .with_model_use(model.clone())
        .unwrap();
    assert!(command.clone().with_workload_use(workload_use()).is_err());
    journal.record_acceptance(command).await.unwrap();
    let state = journal.load(&key).await.unwrap();
    assert!(state.is_workload());
    assert!(state.workload_use().is_none());
    assert_eq!(state.acceptance().unwrap().model_use.as_ref(), Some(&model));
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
        ConnectionAuditReader::new(stream.clone()),
        Grants(grant_record()),
        RelayJournalCorrelation::new(journal),
    );

    let audited = history.accepted(broker_query()).await.unwrap();
    assert_eq!(audited.fact, fact);
    assert_eq!(audited.acknowledgement.event_id, event_id);
    assert_eq!(audited.acknowledgement.stream, CONNECTION_AUDIT_STREAM_NAME);
    assert_eq!(audited.acknowledgement.sequence, acknowledgement.sequence());
    assert_eq!(audited.acknowledgement.correlation_id, correlation());

    let wrong_receipt =
        journal_with_acceptance(&event_id, acknowledgement.stream(), acknowledgement.sequence() + 1).await;
    let mismatched = ConnectionAuditHistory::with_correlation_proof(
        ConnectionAuditReader::new(stream),
        Grants(grant_record()),
        RelayJournalCorrelation::new(wrong_receipt),
    );
    assert!(matches!(
        mismatched.accepted(broker_query()).await,
        Err(AdmissionError::Denied("audit acknowledgement"))
    ));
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
