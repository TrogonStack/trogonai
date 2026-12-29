//! Three-node TLS JetStream cluster with a live Session lease server.

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::jetstream::stream::{Config, DiscardPolicy, StorageType};
use nkeys::XKey;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use trogon_key_custody::SEALING_KEY_INVALIDATIONS_BUCKET;
use trogon_key_custody::session_generation::{SEALING_DATA_KEYS_BUCKET, SessionGenerationRegistry};
use trogon_key_custody::session_invalidation::{SessionHolderWatermark, SessionInvalidationWatch};
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_model_access::provider_connection::validation::session::{
    APPROVAL_STREAM, ApprovalPermissions, ApprovalRole, approval_stream_config,
};
use trogon_nats::{
    DottedNatsToken, NatsConfig, NatsToken, connect_once, connect_once_with_inbox_prefix,
    test_support::TlsJetStreamCluster,
};
use trogon_secrets_client::{
    ServiceXkey, SessionLeaseClientConfig, SessionLeasePermission, SessionLeaseTimeout,
    TenantAccount as ClientTenantAccount,
};
use trogon_secrets_service::broker_token_envelope::KeyCustodyTokenSetKeySeries;
use trogon_secrets_service::session_generation_custody::SessionGenerationCustody;
use trogon_secrets_service::session_lease_access::{SESSION_EVENTS_STORE, SessionLeaseGrants, SessionLeaseOperation};
use trogon_secrets_service::session_lease_server::SessionLeaseServer;
use trogon_secrets_service::{AdmissionLimit, SessionInvalidationPublisher, TenantAccount};

use super::custody::{FakeCurrent, FakeHistory, FakeTiers, FixtureAdmission, SharedKms, install_platform};
use super::{
    LEASE_WAIT, SNAPSHOTS, WAIT, client_tenant, grant_scope, runtime_service, series, tenant, tenant_id, writer_config,
};

fn durable_data_keys_stream() -> Config {
    Config {
        name: format!("KV_{SEALING_DATA_KEYS_BUCKET}"),
        subjects: vec![format!("$KV.{SEALING_DATA_KEYS_BUCKET}.>")],
        storage: StorageType::File,
        discard: DiscardPolicy::New,
        max_messages_per_subject: 1,
        deny_delete: true,
        deny_purge: true,
        num_replicas: 3,
        ..Default::default()
    }
}

async fn caught_up(rx: &mut trogon_key_custody::session_invalidation::SessionInvalidationReceiver, revision: u64) {
    tokio::time::timeout(WAIT, async {
        while !rx.require_ready().is_ok_and(|state| state.applied() >= revision) {
            rx.changed().await.unwrap();
        }
    })
    .await
    .expect("watch caught up");
}

fn role_permissions(tenant: &ClientTenantAccount, role: ApprovalRole) -> Value {
    let grants = ApprovalPermissions::for_role(tenant, role).expect("fixture approval grants");
    json!({
        "publish": grants.publish_allow(),
        "subscribe": grants.subscribe_allow(),
    })
}

fn creator_config(account: &TenantAccount, service_xkey: ServiceXkey) -> SessionLeaseClientConfig {
    SessionLeaseClientConfig::new(
        client_tenant(account),
        runtime_service("creator"),
        SessionLeasePermission::Writer,
        service_xkey,
    )
    .with_timeout(SessionLeaseTimeout::new(LEASE_WAIT).expect("lease timeout"))
}

pub(super) struct LiveCluster {
    pub(super) _cluster: TlsJetStreamCluster,
    pub(super) monitor: NatsConfig,
    pub(super) writer: NatsConfig,
    pub(super) creator: NatsConfig,
    pub(super) storage: NatsConfig,
    pub(super) scheduler: NatsConfig,
    pub(super) reader: NatsConfig,
    pub(super) config: SessionLeaseClientConfig,
    pub(super) creator_config: SessionLeaseClientConfig,
    pub(super) tenant: ClientTenantAccount,
    pub(super) holder: SessionHolderWatermark,
    shutdown: CancellationToken,
    tasks: tokio::task::JoinSet<()>,
}

impl LiveCluster {
    pub(super) async fn stop(mut self) {
        self.shutdown.cancel();
        tokio::time::timeout(WAIT, async {
            while let Some(result) = self.tasks.join_next().await {
                result.expect("lease fixture task");
            }
        })
        .await
        .expect("lease fixture shutdown");
    }
}

pub(super) async fn live_cluster() -> LiveCluster {
    let account = tenant();
    let client = client_tenant(&account);
    let writer_seal = grant_scope(&account, "writer", SessionLeaseOperation::Seal).subject();
    let writer_open = grant_scope(&account, "writer", SessionLeaseOperation::Open).subject();
    let creator_seal = grant_scope(&account, "creator", SessionLeaseOperation::Seal).subject();
    let creator_open = grant_scope(&account, "creator", SessionLeaseOperation::Open).subject();
    let writer_inbox = format!("_INBOX.{}.service.writer.session-lease", account.as_str());
    let creator_inbox = format!("_INBOX.{}.service.creator.session-lease", account.as_str());
    let series_kv = format!("$KV.SEALING_DATA_KEYS.{}.{}", account.as_str(), SESSION_EVENTS_STORE);
    let invalidation_key = format!("$KV.SEALING_KEY_INVALIDATIONS.{account}.SESSION_EVENTS");
    let lease_queue = format!("{}.sealing.v1.lease.service.*.SESSION_EVENTS.*", account.as_str());
    let bootstrap = NatsToken::new("bootstrap").unwrap();
    let monitor = NatsToken::new("monitor").unwrap();
    let issuer = NatsToken::new("issuer").unwrap();
    let writer = NatsToken::new("writer").unwrap();
    let creator = NatsToken::new("creator").unwrap();
    let storage = NatsToken::new("storage").unwrap();
    let scheduler = NatsToken::new("scheduler").unwrap();
    let reader = NatsToken::new("reader").unwrap();

    let cluster = TlsJetStreamCluster::start(&[
        (
            bootstrap.clone(),
            json!({
                "publish": [
                    "$JS.API.INFO",
                    "$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS",
                    "$JS.API.STREAM.CREATE.KV_SEALING_KEY_INVALIDATIONS",
                    format!("$JS.API.STREAM.CREATE.KV_{SNAPSHOTS}"),
                    "$JS.API.STREAM.CREATE.SESSION_EVENTS",
                    format!("$JS.API.STREAM.CREATE.{APPROVAL_STREAM}"),
                    "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
                    "$JS.API.STREAM.INFO.SESSION_EVENTS",
                    format!("$JS.API.STREAM.INFO.{APPROVAL_STREAM}")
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
            issuer.clone(),
            json!({
                "publish": [
                    "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS",
                    "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
                    "$JS.API.STREAM.INFO.KV_SEALING_KEY_INVALIDATIONS",
                    invalidation_key,
                    series_kv,
                    format!("{writer_inbox}.>"),
                    format!("{creator_inbox}.>")
                ],
                "subscribe": [
                    lease_queue,
                    "_INBOX.issuer.>",
                    "_INBOX.issuer-provision.>"
                ]
            }),
        ),
        (
            writer.clone(),
            json!({
                "publish": [writer_seal, writer_open],
                "subscribe": [format!("{writer_inbox}.>")]
            }),
        ),
        (
            creator.clone(),
            json!({
                "publish": [creator_seal, creator_open],
                "subscribe": [format!("{creator_inbox}.>")]
            }),
        ),
        (
            storage.clone(),
            json!({
                "publish": [
                    "$JS.API.INFO",
                    "$JS.API.STREAM.INFO.SESSION_EVENTS",
                    "$JS.API.STREAM.MSG.GET.SESSION_EVENTS",
                    "$JS.API.CONSUMER.CREATE.SESSION_EVENTS",
                    "$JS.API.CONSUMER.CREATE.SESSION_EVENTS.>",
                    "$JS.API.CONSUMER.MSG.NEXT.SESSION_EVENTS.>",
                    "$JS.API.CONSUMER.DELETE.SESSION_EVENTS.>",
                    "$JS.FC.SESSION_EVENTS.>",
                    format!("$JS.API.STREAM.INFO.KV_{SNAPSHOTS}"),
                    format!("$JS.API.STREAM.MSG.GET.KV_{SNAPSHOTS}"),
                    "workspace.session.sessions.>",
                    format!("$KV.{SNAPSHOTS}.>")
                ],
                "subscribe": ["_INBOX.storage.>"]
            }),
        ),
        (scheduler.clone(), role_permissions(&client, ApprovalRole::Scheduler)),
        (reader.clone(), role_permissions(&client, ApprovalRole::ReadOnly)),
    ])
    .await;

    let bootstrap_config = cluster.config(&bootstrap).expect("bootstrap certificate");
    let bootstrap_client = connect_once(&bootstrap_config, bootstrap_config.auth.clone(), WAIT)
        .await
        .expect("bootstrap connect");
    let bootstrap_js = async_nats::jetstream::new(bootstrap_client);
    bootstrap_js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
            history: 1,
            max_age: Duration::from_secs(3600),
            storage: StorageType::File,
            num_replicas: 3,
            ..Default::default()
        })
        .await
        .expect("provision SEALING_KEY_INVALIDATIONS");
    bootstrap_js
        .create_stream(durable_data_keys_stream())
        .await
        .expect("create sealing registry");
    bootstrap_js
        .create_stream(Config {
            name: SESSION_EVENTS_STORE.into(),
            subjects: vec!["workspace.session.sessions.>".into()],
            allow_atomic_publish: true,
            storage: StorageType::File,
            max_messages: 1024,
            max_bytes: 4_194_304,
            max_message_size: 262_144,
            discard: DiscardPolicy::New,
            deny_delete: true,
            deny_purge: true,
            num_replicas: 3,
            ..Default::default()
        })
        .await
        .expect("create SESSION_EVENTS");
    bootstrap_js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: SNAPSHOTS.into(),
            num_replicas: 3,
            ..Default::default()
        })
        .await
        .expect("provision SNAPSHOTS");
    let mut approvals = approval_stream_config(&client);
    approvals.num_replicas = 3;
    bootstrap_js
        .create_stream(approvals)
        .await
        .expect("provision PROVIDER_ATTEMPT_APPROVALS");

    let entries = Arc::new(Mutex::new(Vec::new()));
    let current = FakeCurrent {
        entries: Arc::clone(&entries),
    };
    let history = FakeHistory {
        entries: Arc::clone(&entries),
    };
    let tiers = FakeTiers::default();
    let admission = FixtureAdmission::default();
    let kms = SharedKms(Arc::new(InMemoryKeyManagement::default()));
    install_platform(&tenant_id(), &history, &tiers, &admission, &kms);

    let issuer_config = cluster.config(&issuer).expect("issuer certificate");
    let provision_client = connect_once_with_inbox_prefix(
        &issuer_config,
        issuer_config.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.issuer-provision").unwrap(),
    )
    .await
    .expect("provision connect");
    let provision_js = async_nats::jetstream::new(provision_client);
    let publisher = SessionInvalidationPublisher::bind(provision_js.clone())
        .await
        .expect("bind protected invalidation publisher");
    let keys = KeyCustodyTokenSetKeySeries::new(current, history, tiers, admission);
    let custody = SessionGenerationCustody::new(keys, kms, tenant_id(), series(), publisher).expect("custody");
    let registry = SessionGenerationRegistry::bind(provision_js)
        .await
        .expect("bind registry");
    custody.initialize(&registry).await.expect("initialize series");

    let issuer_client = connect_once_with_inbox_prefix(
        &issuer_config,
        issuer_config.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.issuer").unwrap(),
    )
    .await
    .expect("issuer connect");

    let monitor_config = cluster.config(&monitor).unwrap();
    let issuer_monitor = connect_once_with_inbox_prefix(
        &monitor_config,
        monitor_config.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.monitor").unwrap(),
    )
    .await
    .expect("issuer monitor");
    let holder_monitor = connect_once_with_inbox_prefix(
        &monitor_config,
        monitor_config.auth.clone(),
        WAIT,
        &DottedNatsToken::new("_INBOX.monitor").unwrap(),
    )
    .await
    .expect("holder monitor");

    let issuer_watch = SessionInvalidationWatch::bind(async_nats::jetstream::new(issuer_monitor), series())
        .await
        .expect("issuer watch");
    let mut issuing = issuer_watch.subscribe();
    let shutdown = CancellationToken::new();
    let mut tasks = tokio::task::JoinSet::new();
    let stop = shutdown.child_token();
    tasks.spawn(async move {
        issuer_watch.run(stop).await.expect("issuer watch");
    });

    let holder_watch = SessionInvalidationWatch::bind(async_nats::jetstream::new(holder_monitor), series())
        .await
        .expect("holder watch");
    let mut holding = holder_watch.subscribe();
    let stop = shutdown.child_token();
    tasks.spawn(async move {
        holder_watch.run(stop).await.expect("creator watch");
    });

    caught_up(&mut issuing, 0).await;
    caught_up(&mut holding, 0).await;
    let holder = holding.holder().expect("creator holder watermark");

    let grants = Arc::new(
        SessionLeaseGrants::from_watch(account.clone(), NonZeroUsize::new(4).unwrap(), issuing.clone()).unwrap(),
    );
    grants
        .install(grant_scope(&account, "writer", SessionLeaseOperation::Seal))
        .expect("writer seal grant");
    grants
        .install(grant_scope(&account, "writer", SessionLeaseOperation::Open))
        .expect("writer open grant");
    grants
        .install(grant_scope(&account, "creator", SessionLeaseOperation::Seal))
        .expect("creator seal grant");
    grants
        .install(grant_scope(&account, "creator", SessionLeaseOperation::Open))
        .expect("creator open grant");

    let service_xkey = XKey::new();
    let pinned = ServiceXkey::from_public_key(&service_xkey.public_key()).unwrap();
    let server = SessionLeaseServer::bind(
        issuer_client,
        custody,
        registry,
        grants,
        service_xkey,
        AdmissionLimit::default(),
    )
    .await
    .expect("session lease server");

    let stop = shutdown.child_token();
    tasks.spawn(async move {
        server.run(stop).await.expect("lease server");
    });
    LiveCluster {
        monitor: cluster.config(&monitor).unwrap(),
        writer: cluster.config(&writer).unwrap(),
        creator: cluster.config(&creator).unwrap(),
        storage: cluster.config(&storage).unwrap(),
        scheduler: cluster.config(&scheduler).unwrap(),
        reader: cluster.config(&reader).unwrap(),
        config: writer_config(&account, pinned.clone()),
        creator_config: creator_config(&account, pinned),
        tenant: client,
        holder,
        shutdown,
        tasks,
        _cluster: cluster,
    }
}
