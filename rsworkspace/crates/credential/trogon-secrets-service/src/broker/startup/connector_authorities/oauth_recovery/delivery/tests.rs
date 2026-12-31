use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use trogon_decider_runtime::CommandExecution;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, CredentialOperationId, ProjectResourceParent,
};
use trogonai_credential_broker_proto::v1alpha1::{AcquisitionId, AcquisitionRef};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use crate::broker::BrokerStores;
use crate::broker::custody::{ClaimCustodyOperation, LinkCustodyRefresh};
use crate::broker::store::BrokerStoreConfig;

#[tokio::test]
async fn retries_only_the_link_on_its_custody_subject_and_resumes_the_same_durable() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .unwrap();
    let operation = CustodyOperationRef {
        acquisition_ref: AcquisitionRef {
            tenant_id: NodeId { value: "tenant".into() }.into(),
            resource_parent: ProjectResourceParent {
                project_id: ProjectId {
                    value: "project".into(),
                }
                .into(),
            }
            .into(),
            acquisition_id: AcquisitionId { sha256: vec![5; 32] }.into(),
        }
        .into(),
        credential_operation_id: CredentialOperationId {
            value: "custody".into(),
        }
        .into(),
    };
    let exact_stream = custody_stream_id(&operation).unwrap();
    let refresh = CredentialRefreshRef {
        refresh_operation_id: CredentialOperationId {
            value: "refresh".into(),
        }
        .into(),
        ..Default::default()
    };
    for stream_id in ["other".to_owned(), exact_stream.clone()] {
        CommandExecution::new(
            &stores.custody,
            &ClaimCustodyOperation {
                stream_id: stream_id.clone(),
                operation: operation.clone(),
                correlation_id: AuditCorrelationId { value: "audit".into() },
            },
        )
        .execute()
        .await
        .unwrap();
        CommandExecution::new(
            &stores.custody,
            &LinkCustodyRefresh {
                stream_id,
                operation: operation.clone(),
                refresh: refresh.clone(),
            },
        )
        .execute()
        .await
        .unwrap();
    }

    let deliveries = AtomicUsize::new(0);
    let shutdown = CancellationToken::new();
    let stream = stores.custody.events_stream();
    tokio::time::timeout(
        Duration::from_secs(15),
        run(
            stream,
            open_deliveries(stream).await.unwrap(),
            shutdown.clone(),
            |work| {
                assert_eq!(work.operation, operation);
                assert_eq!(*work.refresh, refresh);
                let verdict = if deliveries.fetch_add(1, Ordering::SeqCst) == 0 {
                    NativeOAuthRecoveryProgress::Pending
                } else {
                    shutdown.cancel();
                    NativeOAuthRecoveryProgress::Ignored
                };
                std::future::ready(Ok(verdict))
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(deliveries.load(Ordering::SeqCst), 2);

    let mut consumer: PullConsumer = stream.get_consumer(DURABLE).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while {
            let info = consumer.info().await.unwrap();
            info.num_ack_pending != 0 || info.num_pending != 0
        } {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();

    let next_refresh = CredentialRefreshRef {
        refresh_operation_id: CredentialOperationId { value: "next".into() }.into(),
        ..refresh
    };
    CommandExecution::new(
        &stores.custody,
        &LinkCustodyRefresh {
            stream_id: exact_stream,
            operation: operation.clone(),
            refresh: next_refresh.clone(),
        },
    )
    .execute()
    .await
    .unwrap();
    let restarted = CancellationToken::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        run(
            stream,
            open_deliveries(stream).await.unwrap(),
            restarted.clone(),
            |work| {
                assert_eq!(work.operation, operation);
                assert_eq!(*work.refresh, next_refresh);
                deliveries.fetch_add(1, Ordering::SeqCst);
                restarted.cancel();
                std::future::ready(Ok(NativeOAuthRecoveryProgress::Ignored))
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(deliveries.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn recovery_startup_refuses_an_incompatible_durable_before_processing() {
    let server = JetStreamTestServer::start().await;
    let stores = BrokerStores::open(server.jetstream().await, BrokerStoreConfig::default())
        .await
        .unwrap();
    let stream = stores.custody.events_stream();
    let mut config = consumer_config();
    config.deliver_policy = DeliverPolicy::New;
    let _: PullConsumer = stream.create_consumer_strict(config).await.unwrap();

    assert!(matches!(
        open_deliveries(stream).await,
        Err(NativeOAuthRecoveryDeliveryError::Consumer(_))
    ));
}
