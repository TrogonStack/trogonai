//! Check the actual scoped monitor against operator-provisioned streams.
use super::*;
use crate::provider_connection::monitored_journal::{
    HandoffJournalConnections, JournalConnections, MonitoredJournalError,
};
use crate::provider_connection::validation::session::{
    PRIMARY_COMPLETIONS_STREAM, SENDER_RECOVERY_STREAM, primary_completion_subjects, sender_recovery_subjects,
};
use async_nats::jetstream;
use serde_json::json;
use std::time::Duration;
use trogon_nats::test_support::TlsJetStreamCluster;
use trogon_nats::{NatsToken, connect_once};

#[tokio::test]
async fn authenticated_monitors_open_existing_journals_and_cancel_without_confirming() {
    let primary = lease_config(JournalLeaseStore::PrimaryCompletions);
    let tenant = primary.tenant().clone();
    let sender = JournalLeaseClientConfig::new(
        tenant.clone(),
        primary.runtime_service().clone(),
        JournalLeaseStore::SenderRecoveries,
        JournalLeasePermission::Writer,
        primary.service_xkey().clone(),
    );
    let setup = NatsToken::new("setup").unwrap();
    let monitor = NatsToken::new("monitor").unwrap();
    let storage = NatsToken::new("storage").unwrap();
    let writer = NatsToken::new("worker").unwrap();
    let recipient_id = NatsToken::new("recipient").unwrap();
    let recipient = JournalLeaseClientConfig::new(
        tenant.clone(),
        RuntimeService::new(&RuntimeServiceId::new("recipient").unwrap()).unwrap(),
        JournalLeaseStore::PrimaryCompletions,
        JournalLeasePermission::Writer,
        primary.service_xkey().clone(),
    );
    let cluster = TlsJetStreamCluster::start(&[
        (
            setup.clone(),
            json!({
                "publish": [
                    "$JS.API.INFO",
                    "$JS.API.STREAM.CREATE.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
                    format!("$JS.API.STREAM.CREATE.{PRIMARY_COMPLETIONS_STREAM}"),
                    format!("$JS.API.STREAM.CREATE.{SENDER_RECOVERY_STREAM}")
                ],
                "subscribe": ["_INBOX.>"]
            }),
        ),
        (
            storage.clone(),
            json!({
                "publish": [
                    format!("$JS.API.STREAM.INFO.{PRIMARY_COMPLETIONS_STREAM}"),
                    format!("$JS.API.STREAM.INFO.{SENDER_RECOVERY_STREAM}")
                ],
                "subscribe": ["_INBOX.>"]
            }),
        ),
        (
            monitor.clone(),
            json!({
                "publish": [
                    "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.API.STREAM.MSG.GET.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.API.CONSUMER.CREATE.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.FC.KV_SEALING_KEY_INVALIDATIONS.>"
                ],
                "subscribe": ["_INBOX.monitor.>"]
            }),
        ),
        (
            writer.clone(),
            json!({
                "publish": [
                    primary.subject_for_seal(), primary.subject_for_open(),
                    sender.subject_for_seal(), sender.subject_for_open()
                ],
                "subscribe": [
                    format!("{}.>", primary.inbox_prefix().unwrap().as_str()),
                    format!("{}.>", sender.inbox_prefix().unwrap().as_str())
                ]
            }),
        ),
        (
            recipient_id.clone(),
            json!({
                "publish": [recipient.subject_for_seal(), recipient.subject_for_open()],
                "subscribe": [format!("{}.>", recipient.inbox_prefix().unwrap().as_str())]
            }),
        ),
    ])
    .await;
    let context = async |id: &NatsToken| {
        let config = cluster.config(id).unwrap();
        jetstream::new(
            connect_once(&config, config.auth.clone(), Duration::from_secs(5))
                .await
                .unwrap(),
        )
    };
    let admin = context(&setup).await;
    admin
        .create_key_value(jetstream::kv::Config {
            bucket: "SEALING_KEY_INVALIDATIONS".into(),
            history: 1,
            max_age: Duration::from_secs(3600),
            num_replicas: 3,
            ..Default::default()
        })
        .await
        .unwrap();
    let data = context(&storage).await;
    let monitor_config = cluster.config(&monitor).unwrap();
    let workload = cluster.config(&writer).unwrap();
    let connections = |lease| JournalConnections {
        storage: &data,
        monitor: &monitor_config,
        workload: &workload,
        lease,
    };
    let shutdown = CancellationToken::new();
    let missing = connections(primary.clone())
        .with_primary(tenant.clone(), shutdown.clone(), |_| async {
            panic!("missing stream was accepted")
        })
        .await;
    assert!(matches!(missing, Err(MonitoredJournalError::Storage(_))));
    for (name, subject) in [
        (PRIMARY_COMPLETIONS_STREAM, primary_completion_subjects(&tenant)),
        (SENDER_RECOVERY_STREAM, sender_recovery_subjects(&tenant)),
    ] {
        admin
            .create_stream(jetstream::stream::Config {
                name: name.into(),
                subjects: vec![subject],
                deny_delete: true,
                deny_purge: true,
                allow_atomic_publish: true,
                num_replicas: 3,
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let recipient_workload = cluster.config(&recipient_id).unwrap();
    let pair = |lease| HandoffJournalConnections {
        sender: connections(primary.clone()),
        recipient: JournalConnections {
            workload: &recipient_workload,
            ..connections(lease)
        },
        recovery: connections(sender.clone()),
    };
    let shared = pair(primary.clone())
        .run(tenant.clone(), shutdown.clone(), |_| async {
            panic!("shared principal")
        })
        .await;
    assert!(matches!(shared, Err(MonitoredJournalError::Scope)));
    let result = pair(recipient.clone())
        .run(tenant.clone(), shutdown.clone(), |journals| async move {
            !std::sync::Arc::ptr_eq(&journals.sender, &journals.recipient)
        })
        .await
        .unwrap();
    assert_eq!(result, Some(true));
    let cancelled = pair(recipient).run(tenant, shutdown.clone(), |_| async {
        shutdown.cancel();
        std::future::pending::<()>().await
    });
    let result = tokio::time::timeout(Duration::from_secs(10), cancelled)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result, None);
}
