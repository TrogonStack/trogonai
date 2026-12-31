use buffa::MessageField;
use trogon_decider::Evolve;
use trogon_decider_runtime::{CommandExecution, EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamRead};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantRef, CredentialOperationId, ProjectResourceParent, ProxyBindingRef,
};
use trogonai_credential_broker_proto::custody::v1alpha1::CustodyOperationRef;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionEvidence, AcquisitionId, AcquisitionPurpose, AcquisitionRef, ConnectorCredentialUse,
    acquisition_purpose, connector_credential_use,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use crate::broker::acquisition::{AcceptAcquisition, AcquisitionState};
use crate::broker::codec::AcquisitionEvent;
use crate::broker::codec::CustodyOperationEventEnvelope;
use crate::broker::custody::{ClaimCustodyOperation, CustodyOperationState};

fn acquisition_ref() -> AcquisitionRef {
    AcquisitionRef {
        tenant_id: MessageField::some(NodeId {
            value: "node-tenant".to_owned(),
        }),
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: "execution".to_owned(),
            }),
        }),
        acquisition_id: MessageField::some(AcquisitionId { sha256: vec![4; 32] }),
    }
}

fn acceptance() -> AcquisitionEvidence {
    AcquisitionEvidence {
        r#use: MessageField::some(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                ProxyBindingRef {
                    grant_ref: MessageField::some(ConnectionGrantRef {
                        resource_parent: MessageField::some(ProjectResourceParent {
                            project_id: MessageField::some(ProjectId {
                                value: "execution".to_owned(),
                            }),
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ))),
        }),
        invocation_id: MessageField::some(Default::default()),
        correlation_id: MessageField::some(Default::default()),
        request_digest: MessageField::some(Default::default()),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
        granted_use: MessageField::some(trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse {
            grant_ref: MessageField::some(ConnectionGrantRef {
                resource_parent: MessageField::some(ProjectResourceParent {
                    project_id: MessageField::some(ProjectId {
                        value: "execution".to_owned(),
                    }),
                }),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn operation() -> CustodyOperationRef {
    CustodyOperationRef {
        acquisition_ref: MessageField::some(acquisition_ref()),
        credential_operation_id: MessageField::some(CredentialOperationId {
            value: "custody-1".to_owned(),
        }),
    }
}

#[test]
fn stream_ids_are_stable_and_nats_safe() {
    let reference = acquisition_ref();
    let stream = acquisition_stream_id(&reference).expect("stream id");
    assert_eq!(stream, acquisition_stream_id(&reference).expect("stream id"));
    assert!(stream.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '.'));
    assert_eq!(custody_stream_id(&operation()).expect("custody stream"), stream);
}

#[tokio::test]
async fn appends_and_replays_acquisition_events_through_jetstream() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .expect("open stores");
    let command = AcceptAcquisition {
        stream_id: "acquisition-stream".to_owned(),
        acquisition_ref: acquisition_ref(),
        acceptance: acceptance(),
    };
    CommandExecution::new(&stores.acquisition, &command)
        .execute()
        .await
        .expect("append accepted");

    let response = stores
        .acquisition
        .read_stream(ReadStreamRequest {
            stream_id: "acquisition-stream",
            from: ReadFrom::Beginning,
        })
        .await
        .expect("read stream");
    assert_eq!(response.events.len(), 1);
    let mut state = AcquisitionState::default();
    for event in response.events {
        let EventDecodeOutcome::Decoded(event) = event.decode::<AcquisitionEvent>().expect("decode") else {
            panic!("unexpected event type");
        };
        state = state.evolve(&event).expect("evolve");
    }
    assert!(state.present().is_some());
}

#[tokio::test]
async fn opening_rejects_a_stream_that_allows_event_deletion() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    js.create_stream(jetstream::stream::Config {
        name: ACQUISITION_STREAM.to_owned(),
        subjects: vec![format!("{ACQUISITION_SUBJECT_PREFIX}.>")],
        allow_atomic_publish: true,
        deny_purge: true,
        ..Default::default()
    })
    .await
    .expect("create unprotected stream");
    assert!(matches!(
        BrokerStores::open(js, BrokerStoreConfig::default()).await,
        Err(BrokerStoreError::History(
            trogon_decider_nats::ProtectedHistoryError::Removal
        ))
    ));
}

#[tokio::test]
async fn appends_and_replays_custody_events_through_jetstream() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .expect("open stores");
    let command = ClaimCustodyOperation {
        stream_id: "custody-stream".to_owned(),
        operation: operation(),
        correlation_id: AuditCorrelationId {
            value: "audit-1".to_owned(),
        },
    };
    CommandExecution::new(&stores.custody, &command)
        .execute()
        .await
        .expect("append claim");

    let response = stores
        .custody
        .read_stream(ReadStreamRequest {
            stream_id: "custody-stream",
            from: ReadFrom::Beginning,
        })
        .await
        .expect("read stream");
    assert_eq!(response.events.len(), 1);
    let mut state = CustodyOperationState::default();
    for event in response.events {
        let EventDecodeOutcome::Decoded(event) = event.decode::<CustodyOperationEventEnvelope>().expect("decode")
        else {
            panic!("unexpected event type");
        };
        state = state.evolve(&event).expect("evolve");
    }
    assert!(state.present().is_some());
}

#[tokio::test]
async fn restore_fence_advances_monotonically() {
    let authority = JetStreamTestServer::start().await;
    let authority_js = authority.jetstream().await;
    let bucket = authority_js
        .create_key_value(kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .expect("create authority bucket");
    assert!(matches!(
        RestoreFence::open(&authority_js).await,
        Err(RestoreFenceError::Uninitialized)
    ));
    let operator = RestoreFence::new(bucket);
    assert_eq!(operator.advance().await.expect("advance"), 1);
    let fence = RestoreFence::open(&authority_js).await.expect("open fence");
    assert_eq!(operator.advance().await.expect("advance"), 2);
    assert_eq!(fence.current().await.expect("current"), 2);

    let history = JetStreamTestServer::start().await;
    let history_js = history.jetstream().await;
    BrokerStores::open(history_js.clone(), BrokerStoreConfig::default())
        .await
        .expect("open history stores");
    assert!(matches!(
        RestoreFence::open(&history_js).await,
        Err(RestoreFenceError::Bucket(_))
    ));
    assert_eq!(fence.current().await.expect("current"), 2);
}

#[tokio::test]
async fn opening_a_fence_rejects_expiring_storage() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = js
        .create_key_value(kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            max_age: std::time::Duration::from_secs(60),
            ..Default::default()
        })
        .await
        .expect("create expiring bucket");
    RestoreFence::new(bucket).advance().await.expect("initialize");
    assert!(matches!(
        RestoreFence::open(&js).await,
        Err(RestoreFenceError::UnsafeBucket)
    ));
}
