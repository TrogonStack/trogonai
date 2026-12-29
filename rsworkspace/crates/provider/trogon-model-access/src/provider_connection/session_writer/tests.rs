use super::*;
use nkeys::{KeyPair, XKey};
use std::sync::atomic::{AtomicBool, Ordering};
use trogon_credential_domain::RuntimeServiceId;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_sealing::SeriesId;
use trogon_secrets_client::{RuntimeService, ServiceXkey, SessionLeasePermission, TenantAccount};

struct Monitor(SeriesId, AtomicBool);
impl SessionInvalidationWatermark for Monitor {
    fn applied_revision(&self, series: &SeriesId) -> Option<u64> {
        (series == &self.0 && self.1.load(Ordering::Acquire)).then_some(1)
    }
}

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn binding(permission: SessionLeasePermission) -> SessionLeaseClientConfig {
    SessionLeaseClientConfig::new(
        tenant(),
        RuntimeService::new(&RuntimeServiceId::new("supervisor").unwrap()).unwrap(),
        permission,
        ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap(),
    )
}

fn monitor(config: &SessionLeaseClientConfig) -> Monitor {
    Monitor(
        format!("{}.SESSION_EVENTS", config.tenant()).parse().unwrap(),
        AtomicBool::new(true),
    )
}

fn scope(config: &SessionLeaseClientConfig) -> SupervisedSessionScope {
    SupervisedSessionScope {
        tenant: config.tenant().clone(),
        caller: SubjectPrincipal::from_tokens("service", "supervisor").unwrap(),
        key: SessionKey::new(NatsToken::new("workspace").unwrap(), "session").unwrap(),
    }
}

#[test]
fn only_the_execution_owner_can_attach_its_session_series() {
    let config = binding(SessionLeasePermission::Writer);
    let owner = scope(&config);
    let profile = |name: &str, ns: &str| SessionStreamProfile::new(name, NatsToken::new(ns).unwrap(), 3).unwrap();
    let valid = profile(SESSION_EVENTS_STORE, "workspace");
    check_scope(&config, &owner, &valid).unwrap();
    for name in ["PROVIDER_SENDER_RECOVERIES", "PROVIDER_PRIMARY_COMPLETIONS"] {
        assert!(check_scope(&config, &owner, &profile(name, "workspace")).is_err());
    }
    assert!(check_scope(&config, &owner, &profile(SESSION_EVENTS_STORE, "other")).is_err());
    let mut wrong = owner.clone();
    wrong.tenant = tenant();
    assert!(check_scope(&config, &wrong, &valid).is_err());
    for (kind, id) in [("person", "supervisor"), ("service", "other")] {
        wrong = owner.clone();
        wrong.caller = SubjectPrincipal::from_tokens(kind, id).unwrap();
        assert!(check_scope(&config, &wrong, &valid).is_err());
    }
}

#[tokio::test]
async fn no_unauthenticated_or_open_only_writer() {
    let nats = NatsConfig::new(vec!["nats://127.0.0.1:1".into()], NatsAuth::None);
    let config = binding(SessionLeasePermission::OpenOnly);
    assert!(matches!(
        ManagedSessionWriter::connect(&nats, config.clone(), monitor(&config)).await,
        Err(ManagedSessionWriterError::PermissionDenied)
    ));
    let config = binding(SessionLeasePermission::Writer);
    assert!(matches!(
        ManagedSessionWriter::connect(&nats, config.clone(), monitor(&config)).await,
        Err(ManagedSessionWriterError::Unauthenticated)
    ));
}

#[tokio::test]
async fn scoped_writer_opens_protected_storage_and_stops_on_monitor_loss() {
    use async_nats::jetstream::stream::{Config, DiscardPolicy, StorageType};
    use futures_util::StreamExt as _;
    use serde_json::json;
    use std::time::Duration;
    use trogon_nats::{connect_once, test_support::TlsJetStreamCluster};
    use trogon_sealing::{LeaseForSeal, SealingUnits};
    use trogon_secrets_client::SessionLeaseError;
    let config = binding(SessionLeasePermission::Writer);
    let prefix = config.inbox_prefix().unwrap();
    let workload = NatsToken::new("writer").unwrap();
    let storage = NatsToken::new("storage").unwrap();
    let seal = config.subject_for_seal();
    let cluster=TlsJetStreamCluster::start(&[
        (workload.clone(),json!({"publish":[seal,config.subject_for_open()],"subscribe":[format!("{prefix}.>")]})),
        (storage.clone(),json!({"publish":["$JS.API.INFO","$JS.API.STREAM.CREATE.SESSION_EVENTS","$JS.API.STREAM.CREATE.KV_SNAPSHOTS","$JS.API.STREAM.INFO.SESSION_EVENTS","$JS.API.STREAM.INFO.KV_SNAPSHOTS",format!("{prefix}.>")],"subscribe":["_INBOX.>",seal]}))
    ]).await;
    let storage = cluster.config(&storage).unwrap();
    let backend = connect_once(&storage, storage.auth.clone(), Duration::from_secs(5))
        .await
        .unwrap();
    let js = jetstream::new(backend.clone());
    js.create_stream(Config {
        name: SESSION_EVENTS_STORE.into(),
        subjects: vec!["workspace.session.sessions.>".into()],
        allow_atomic_publish: true,
        storage: StorageType::File,
        max_messages: 1024,
        max_bytes: 4194304,
        max_message_size: 262144,
        discard: DiscardPolicy::New,
        deny_delete: true,
        deny_purge: true,
        num_replicas: 3,
        ..Default::default()
    })
    .await
    .unwrap();
    js.create_key_value(jetstream::kv::Config {
        bucket: "SNAPSHOTS".into(),
        num_replicas: 3,
        ..Default::default()
    })
    .await
    .unwrap();
    let mut requests = backend.subscribe(seal).await.unwrap();
    backend.flush().await.unwrap();
    let nats = cluster.config(&workload).unwrap();
    let watch = Arc::new(monitor(&config));
    let writer = ManagedSessionWriter::connect(&nats, config.clone(), watch.clone())
        .await
        .unwrap();
    let profile = SessionStreamProfile::new(SESSION_EVENTS_STORE, NatsToken::new("workspace").unwrap(), 3).unwrap();
    writer
        .open(scope(&config), &profile, js.clone(), "SNAPSHOTS", Arc::new(()))
        .await
        .unwrap();
    let authority = writer.codec.authority();
    let series = authority.series();
    let seal_once = || authority.lease_for_seal(&series, SealingUnits::new(1).unwrap());
    let reply = async {
        let request = tokio::time::timeout(Duration::from_secs(5), requests.next())
            .await
            .unwrap()
            .unwrap();
        let inbox = request.reply.unwrap();
        assert!(inbox.as_str().starts_with(&format!("{prefix}.")));
        backend.publish(inbox, vec![0xff].into()).await.unwrap();
    };
    let (result, ()) = tokio::join!(seal_once(), reply);
    assert!(matches!(result, Err(SessionLeaseError::MalformedReply)));
    watch.1.store(false, Ordering::Release);
    assert!(matches!(seal_once().await, Err(SessionLeaseError::WatchUnavailable)));
    assert!(matches!(
        writer
            .open(scope(&config), &profile, js, "SNAPSHOTS", Arc::new(()))
            .await,
        Err(ManagedSessionWriterError::Watch)
    ));
}
