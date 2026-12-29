//! A historical wrap can lose authorization independently of the registry head.

use async_nats::jetstream::{self, stream::RetentionPolicy};
use trogon_decider_runtime::EventId;
use trogon_sealing::{LeaseForOpen, LeaseForSeal, OpenLease, SealLease, SealingUnits};
use trogon_session_store::{LeasedSessionFactCodec, SessionFactCodec, SessionKey, SessionStreamProfile};
use uuid::Uuid;

use super::*;

const SESSION_NAMESPACE: &str = "sessions-retained-backend";
const EVENT_TYPE: &str = "trogonai.session.sessions.v1alpha1.SessionStarted";

/// Lease authority that debits the live registry through Session custody.
#[derive(Clone)]
struct RegistryCustodyAuthority<M> {
    custody: SessionGenerationCustody<TestKeys, M>,
    registry: SessionGenerationRegistry,
}

impl<M> LeaseForSeal for RegistryCustodyAuthority<M>
where
    M: trogon_key_management::WrapDek
        + trogon_key_management::UnwrapDek<Error = <M as trogon_key_management::WrapDek>::Error>
        + Clone
        + Send
        + Sync
        + 'static,
{
    type Error = SessionGenerationCustodyError;

    async fn lease_for_seal(&self, series: &SeriesId, units: SealingUnits) -> Result<SealLease, Self::Error> {
        assert_eq!(series, self.custody.series());
        self.custody.lease_for_seal(&self.registry, units).await
    }
}

impl<M> LeaseForOpen for RegistryCustodyAuthority<M>
where
    M: trogon_key_management::WrapDek
        + trogon_key_management::UnwrapDek<Error = <M as trogon_key_management::WrapDek>::Error>
        + Clone
        + Send
        + Sync
        + 'static,
{
    type Error = SessionGenerationCustodyError;

    async fn lease_for_open(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
        self.custody.lease_for_open(&self.registry, key_ref, wraps).await
    }
}

fn session_profile() -> SessionStreamProfile {
    SessionStreamProfile::new(STREAM, NatsToken::new(SESSION_NAMESPACE).expect("ns"), 3).expect("session profile")
}

fn session_stream_config() -> Config {
    Config {
        name: STREAM.into(),
        subjects: vec![format!("{SESSION_NAMESPACE}.session.sessions.>")],
        storage: StorageType::File,
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::New,
        max_bytes: 4 * 1024 * 1024,
        max_messages: 1024,
        max_message_size: 262_144,
        deny_delete: true,
        deny_purge: true,
        allow_atomic_publish: true,
        num_replicas: 3,
        ..Default::default()
    }
}

fn session_key(session: &str) -> SessionKey {
    SessionKey::new(NatsToken::new(SESSION_NAMESPACE).expect("ns"), session).expect("session key")
}

fn event_id(marker: u8) -> EventId {
    EventId::new(Uuid::from_bytes([marker; 16]))
}

async fn publish_fact(js: &jetstream::Context, session: &str, payload: Vec<u8>) {
    js.publish(
        format!("{SESSION_NAMESPACE}.session.sessions.{session}"),
        payload.into(),
    )
    .await
    .expect("publish")
    .await
    .expect("ack");
}

/// TLS cluster with the sealing-data-keys registry and the protected Session stream.
async fn live_registry_and_session_stream() -> (SessionGenerationRegistry, TlsJetStreamCluster, jetstream::Context) {
    let issuer = NatsToken::new("session-backend-retained").expect("issuer");
    let cluster = TlsJetStreamCluster::start(&[(
        issuer.clone(),
        serde_json::json!({
            "publish": [
                "$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS",
                "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS",
                "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
                format!("$KV.SEALING_DATA_KEYS.{ACCOUNT}.{STREAM}"),
                format!("$JS.API.STREAM.CREATE.{STREAM}"),
                format!("$JS.API.STREAM.INFO.{STREAM}"),
                format!("$JS.API.STREAM.MSG.GET.{STREAM}"),
                format!("{SESSION_NAMESPACE}.session.sessions.>")
            ],
            "subscribe": ["_INBOX.>"]
        }),
    )])
    .await;
    let config = cluster.config(&issuer).expect("issuer config");
    let client = connect_once(&config, config.auth.clone(), WAIT).await.expect("connect");
    let context = jetstream::new(client);
    context
        .create_stream(durable_stream_config())
        .await
        .expect("create sealing registry");
    context
        .create_stream(session_stream_config())
        .await
        .expect("create session stream");
    let registry = SessionGenerationRegistry::bind(context.clone())
        .await
        .expect("bind registry");
    (registry, cluster, context)
}

#[tokio::test]
async fn oldest_retained_wrap_still_reconciles_after_registry_rotation() {
    let (registry, _cluster, js) = live_registry_and_session_stream().await;
    let fixture = fixture();
    let platform = install_platform(&fixture);
    fixture.custody.initialize(&registry).await.expect("initialize");

    let authority = RegistryCustodyAuthority {
        custody: fixture.custody.clone(),
        registry: registry.clone(),
    };
    let codec = LeasedSessionFactCodec::new(authority, ACCOUNT, STREAM).expect("codec");

    let older = codec
        .seal(&session_key("older"), event_id(1), EVENT_TYPE, b"oldest-fact")
        .await
        .expect("seal gen1");
    publish_fact(&js, "older", older).await;
    let gen1 = registry.current(&series()).await.expect("gen1 current");
    assert_eq!(gen1.key_ref().generation().get(), 1);
    assert_eq!(gen1.wraps().as_slice()[0].kek_ref().as_str(), platform.as_str());

    // Rotate only the platform key. It must be possible to pause the older
    // key without affecting admission of the second generation.
    let replacement = key("replacement-platform");
    fixture.history.lock().push(historical(2, &replacement));
    fixture.tiers.insert(&replacement, TenantKeyTier::Platform);
    fixture.admission.insert(key_binding(&replacement, KeyState::Active));
    fixture
        .kms
        .0
        .install_key(replacement.clone(), tenant(), purpose(), Zeroizing::new([7u8; 32]))
        .unwrap();
    let newer = codec
        .seal(&session_key("newer"), event_id(2), EVENT_TYPE, b"current-fact")
        .await
        .expect("seal gen2");
    publish_fact(&js, "newer", newer).await;
    let current = registry.current(&series()).await.expect("gen2 current");
    assert_eq!(current.key_ref().generation().get(), 2);
    assert_eq!(current.wraps().as_slice().len(), 1);
    assert_eq!(current.wraps().as_slice()[0].kek_ref().as_str(), replacement.as_str());

    let reader = OldestRetainedSessionGenerationReader::open(js, &session_profile(), series())
        .await
        .expect("open retained reader");
    let oldest = reader
        .oldest_retained()
        .await
        .expect("scan")
        .expect("retained generation");
    assert_eq!(oldest.generation().get(), 1);
    assert_eq!(oldest.key_ref().series_id(), &series());
    assert_eq!(oldest.wraps().as_slice()[0].kek_ref().as_str(), platform.as_str());
    fixture
        .custody
        .lease_for_open(&registry, oldest.key_ref(), oldest.wraps())
        .await
        .expect("historical oldest wrap must still open after rotation");
    SessionGenerationCustodyPort::verify(&fixture.custody, current.key_ref(), current.wraps())
        .await
        .expect("current generation alone remains valid");

    let backend = SessionLeaseBackend::new(fixture.custody.clone(), registry.clone(), reader)
        .with_schedule(Duration::from_millis(40), Duration::from_secs(3))
        .expect("schedule");
    let mut ready = backend.reconcile(&current).await.expect("both keys still open");
    assert!(matches!(ready.has_changed(), Ok(false)));
    fixture.admission.pause(&platform);
    tokio::time::timeout(WAIT, ready.changed())
        .await
        .expect("historical refusal withdraws readiness")
        .unwrap();
    assert!(matches!(
        backend.reconcile(&current).await,
        Err(SessionLeaseBackendError::Custody(_))
    ));
    SessionGenerationCustodyPort::verify(&fixture.custody, current.key_ref(), current.wraps())
        .await
        .expect("current key alone is still valid");
}

#[tokio::test]
async fn malformed_retained_fact_withdraws_backend_readiness() {
    let (registry, _cluster, js) = live_registry_and_session_stream().await;
    let fixture = fixture();
    install_platform(&fixture);
    fixture.custody.initialize(&registry).await.unwrap();
    let current = registry.current(&series()).await.unwrap();
    let reader = OldestRetainedSessionGenerationReader::open(js.clone(), &session_profile(), series())
        .await
        .unwrap();
    let backend = SessionLeaseBackend::new(fixture.custody, registry, reader)
        .with_schedule(Duration::from_millis(40), Duration::from_secs(3))
        .unwrap();
    let mut ready = backend.reconcile(&current).await.unwrap();
    publish_fact(&js, "broken", b"malformed".to_vec()).await;
    tokio::time::timeout(WAIT, ready.changed())
        .await
        .expect("malformed history withdraws readiness")
        .unwrap();
    assert!(matches!(
        backend.reconcile(&current).await,
        Err(SessionLeaseBackendError::History(_))
    ));
}
