use std::time::Duration;

use async_nats::jetstream::{self, kv};
use nkeys::{KeyPair, XKey};
use serde_json::json;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_key_custody::SEALING_KEY_INVALIDATIONS_BUCKET;
use trogon_nats::{
    Location, NatsAuth, NatsConfig, NatsTls, NatsToken, connect_once, test_support::TlsJetStreamCluster,
};
use trogon_secrets_client::{
    RuntimeService, ServiceXkey, SessionLeaseClientConfig, SessionLeasePermission, TenantAccount,
};

use super::{MonitoredSessionWriter, MonitoredSessionWriterError};

mod live_lease_tests;

const WAIT: Duration = Duration::from_secs(15);

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn writer_config(tenant: TenantAccount, permission: SessionLeasePermission) -> SessionLeaseClientConfig {
    SessionLeaseClientConfig::new(
        tenant,
        RuntimeService::new(&RuntimeServiceId::new("supervisor").unwrap()).unwrap(),
        permission,
        ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap(),
    )
}

fn authenticated_unreachable() -> NatsConfig {
    NatsConfig::new(
        vec!["tls://127.0.0.1:1".to_owned()],
        NatsAuth::Credentials(Location::parse("/example/session-monitor.creds").unwrap()),
    )
    .with_tls(NatsTls::Enabled {
        ca: None,
        client_cert: None,
    })
}

async fn provision_invalidations(js: &jetstream::Context) {
    js.create_key_value(kv::Config {
        bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
        history: 1,
        max_age: Duration::from_secs(3600),
        storage: jetstream::stream::StorageType::File,
        num_replicas: 3,
        ..Default::default()
    })
    .await
    .expect("provision SEALING_KEY_INVALIDATIONS");
}

async fn fixture() -> (TlsJetStreamCluster, NatsConfig, NatsConfig, SessionLeaseClientConfig) {
    let tenant = tenant();
    let config = writer_config(tenant, SessionLeasePermission::Writer);
    let monitor = NatsToken::new("monitor").unwrap();
    let writer = NatsToken::new("writer").unwrap();
    let cluster = TlsJetStreamCluster::start(&[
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
                "publish": [config.subject_for_seal(), config.subject_for_open()],
                "subscribe": [format!("{}.>", config.inbox_prefix().unwrap())]
            }),
        ),
    ])
    .await;
    let admin = cluster
        .config(&NatsToken::new("fixture-admin").unwrap())
        .expect("admin certificate");
    let admin_client = connect_once(&admin, admin.auth.clone(), WAIT)
        .await
        .expect("admin connect");
    provision_invalidations(&jetstream::new(admin_client)).await;
    let monitor = cluster.config(&monitor).unwrap();
    let writer = cluster.config(&writer).unwrap();
    (cluster, monitor, writer, config)
}

#[tokio::test]
async fn unauthenticated_monitor_is_refused_before_any_broker_work() {
    let anonymous = NatsConfig::from_url("nats://127.0.0.1:1");
    let writer = authenticated_unreachable();
    let shutdown = CancellationToken::new();
    assert!(matches!(
        MonitoredSessionWriter::run(
            &anonymous,
            &writer,
            writer_config(tenant(), SessionLeasePermission::Writer),
            shutdown,
            |_| async { Ok(()) },
        )
        .await,
        Err(MonitoredSessionWriterError::MonitorUnauthenticated)
    ));
}

#[tokio::test]
async fn cancelled_startup_returns_without_connecting_the_writer() {
    let monitor = authenticated_unreachable();
    let writer = authenticated_unreachable();
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    MonitoredSessionWriter::run(
        &monitor,
        &writer,
        writer_config(tenant(), SessionLeasePermission::Writer),
        shutdown,
        |_| async {
            panic!("cancelled startup must not invoke the writer callback");
        },
    )
    .await
    .expect("cancelled startup must not fail closed");
}

#[tokio::test]
async fn connects_under_a_caught_up_watch_and_shuts_down_orderly() {
    let (_cluster, monitor, writer, config) = fixture().await;
    let shutdown = CancellationToken::new();
    let (ready_tx, ready_rx) = oneshot::channel();
    let running = tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            MonitoredSessionWriter::run(&monitor, &writer, config, shutdown, move |_writer| async move {
                let _ = ready_tx.send(());
                std::future::pending::<Result<(), MonitoredSessionWriterError>>().await
            })
            .await
        }
    });
    tokio::time::timeout(WAIT, ready_rx)
        .await
        .expect("writer ready")
        .expect("ready signal");
    shutdown.cancel();
    let stopped = tokio::time::timeout(WAIT, running)
        .await
        .expect("orderly shutdown")
        .expect("join");
    assert!(matches!(stopped, Ok(())), "orderly shutdown: {stopped:?}");
}

#[tokio::test]
async fn fails_closed_when_the_live_watch_is_lost() {
    let (cluster, monitor, writer, config) = fixture().await;
    let admin = cluster
        .config(&NatsToken::new("fixture-admin").unwrap())
        .expect("admin certificate");
    let admin_client = connect_once(&admin, admin.auth.clone(), WAIT)
        .await
        .expect("admin connect");
    let js = jetstream::new(admin_client);
    let shutdown = CancellationToken::new();
    let (ready_tx, ready_rx) = oneshot::channel();
    let running = tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            MonitoredSessionWriter::run(&monitor, &writer, config, shutdown, move |_writer| async move {
                let _ = ready_tx.send(());
                std::future::pending::<Result<(), MonitoredSessionWriterError>>().await
            })
            .await
        }
    });
    tokio::time::timeout(WAIT, ready_rx)
        .await
        .expect("writer ready")
        .expect("ready signal");
    js.delete_stream(format!("KV_{SEALING_KEY_INVALIDATIONS_BUCKET}"))
        .await
        .expect("remove watched fixture stream");
    let stopped = tokio::time::timeout(WAIT, running)
        .await
        .expect("fail closed")
        .expect("join");
    assert!(
        matches!(
            stopped,
            Err(MonitoredSessionWriterError::AuthorityLost
                | MonitoredSessionWriterError::InvalidationWatch(_)
                | MonitoredSessionWriterError::InvalidationDenied(_))
        ),
        "watch loss must fail closed: {stopped:?}"
    );
    shutdown.cancel();
}

#[tokio::test]
async fn caught_up_monitor_cannot_upgrade_a_reader_to_a_writer() {
    let (_cluster, monitor, writer, config) = fixture().await;
    let reader = writer_config(config.tenant().clone(), SessionLeasePermission::OpenOnly);
    let result = MonitoredSessionWriter::run(&monitor, &writer, reader, CancellationToken::new(), |_| async {
        panic!("a reader must not receive a writer");
    })
    .await;
    assert!(matches!(
        result,
        Err(MonitoredSessionWriterError::Writer(
            super::ManagedSessionWriterError::PermissionDenied
        ))
    ));
}

#[tokio::test]
async fn missing_monitor_bucket_prevents_startup_and_is_not_recreated() {
    let (cluster, monitor, writer, config) = fixture().await;
    let admin = cluster.config(&NatsToken::new("fixture-admin").unwrap()).unwrap();
    let client = connect_once(&admin, admin.auth.clone(), WAIT).await.unwrap();
    let js = jetstream::new(client);
    js.delete_stream(format!("KV_{SEALING_KEY_INVALIDATIONS_BUCKET}"))
        .await
        .unwrap();
    let result = MonitoredSessionWriter::run(&monitor, &writer, config, CancellationToken::new(), |_| async {
        panic!("a missing invalidation stream must stop startup");
    })
    .await;
    assert!(matches!(result, Err(MonitoredSessionWriterError::InvalidationWatch(_))));
    assert!(js.get_key_value(SEALING_KEY_INVALIDATIONS_BUCKET).await.is_err());
}

#[tokio::test]
async fn cancelled_one_shot_never_confirms_delivery() {
    let monitor = authenticated_unreachable();
    let writer = authenticated_unreachable();
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    let outcome = MonitoredSessionWriter::run_until_shutdown(
        &monitor,
        &writer,
        writer_config(tenant(), SessionLeasePermission::Writer),
        shutdown,
        |_| async { Ok("unexpected completion") },
    )
    .await
    .expect("cancelled startup");
    assert!(outcome.is_none());
}
