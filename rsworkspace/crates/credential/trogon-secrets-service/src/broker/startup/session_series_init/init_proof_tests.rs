//! Retained-history and restore-fence composition for first Session generation.
//!
//! These tests exercise the shared production
//! [`super::initialize_first_generation`] path: real [`RestoreFence`]
//! attestation, [`OldestRetainedSessionGenerationReader`],
//! [`SessionGenerationRegistry::initialize`] through the custody trait, and
//! post-create rechecks.

use std::io;
use std::sync::Mutex;
use std::time::Duration;

use async_nats::jetstream::kv;
use async_nats::jetstream::stream::{Config, DiscardPolicy, RetentionPolicy, StorageType};
use tokio::sync::oneshot;
use trogon_key_custody::session_generation::{
    SessionGenerationCustody, SessionGenerationError, SessionGenerationRegistry,
};
use trogon_nats::NatsToken;
use trogon_nats::{connect_once, test_support::TlsJetStreamCluster};
use trogon_sealing::{
    DataKeyRef, EventType, Generation, KekRef, NatsMessageId, Sealer, SealingAlgorithm, SealingContext, SeriesId,
    Share, ShareWrap, ShareWraps, StoredSubject, StreamName, WrappedDek, WrappingAlgorithm, derive_keys,
};
use trogon_session_store::{OldestRetainedSessionGenerationReader, SessionStreamProfile};

use crate::broker::store::{RESTORE_FENCE_BUCKET, RestoreFence};

use super::{SessionSeriesOperatorError, UnsafeSessionSeriesRestore, initialize_first_generation};

struct Custody;

impl SessionGenerationCustody for Custody {
    type Error = io::Error;

    async fn prepare(&self, key_ref: &DataKeyRef) -> Result<ShareWraps, Self::Error> {
        Ok(wraps(key_ref.generation().get()))
    }

    async fn verify(&self, key_ref: &DataKeyRef, stored: &ShareWraps) -> Result<(), Self::Error> {
        if stored != &wraps(key_ref.generation().get()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

/// Blocks inside `prepare` so a concurrent restore-fence advance can land in
/// the create window after the pre-create attestation and before post-create
/// verification.
struct GateCustody {
    entered_prepare: Mutex<Option<oneshot::Sender<()>>>,
    release_prepare: Mutex<Option<oneshot::Receiver<()>>>,
}

impl SessionGenerationCustody for GateCustody {
    type Error = io::Error;

    async fn prepare(&self, key_ref: &DataKeyRef) -> Result<ShareWraps, Self::Error> {
        if let Some(entered) = self
            .entered_prepare
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = entered.send(());
        }
        let release = self
            .release_prepare
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(release) = release {
            release.await.map_err(|_| io::ErrorKind::Interrupted)?;
        }
        Ok(wraps(key_ref.generation().get()))
    }

    async fn verify(&self, key_ref: &DataKeyRef, stored: &ShareWraps) -> Result<(), Self::Error> {
        if stored != &wraps(key_ref.generation().get()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

const CUSTODY: Custody = Custody;
const NAMESPACE: &str = "sessions-init";
const SESSION_EVENTS: &str = "SESSION_EVENTS";
const MAX_SEALED_SESSION_FACT_BYTES: i32 = 262_144;
const WAIT: Duration = Duration::from_secs(5);

fn series() -> SeriesId {
    format!("{}.SESSION_EVENTS", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap()
}

fn wraps(generation: u32) -> ShareWraps {
    let wrap = |key| {
        ShareWrap::new(
            KekRef::new(key).unwrap(),
            WrappingAlgorithm::EnvelopeWrappingV1,
            WrappedDek::new(generation.to_be_bytes().to_vec()).unwrap(),
        )
    };
    ShareWraps::new(vec![wrap("platform_key"), wrap("customer_key")]).unwrap()
}

fn registry_stream_config() -> Config {
    Config {
        name: "KV_SEALING_DATA_KEYS".into(),
        subjects: vec!["$KV.SEALING_DATA_KEYS.>".into()],
        storage: StorageType::File,
        discard: DiscardPolicy::New,
        max_messages_per_subject: 1,
        deny_delete: true,
        deny_purge: true,
        num_replicas: 3,
        ..Default::default()
    }
}

fn session_stream_config() -> Config {
    Config {
        name: SESSION_EVENTS.into(),
        subjects: vec![format!("{NAMESPACE}.session.sessions.>")],
        storage: StorageType::File,
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::New,
        max_bytes: 4 * 1024 * 1024,
        max_messages: 1024,
        max_message_size: MAX_SEALED_SESSION_FACT_BYTES,
        deny_delete: true,
        deny_purge: true,
        allow_atomic_publish: true,
        num_replicas: 3,
        ..Default::default()
    }
}

fn profile() -> SessionStreamProfile {
    SessionStreamProfile::new(SESSION_EVENTS, NatsToken::new(NAMESPACE).unwrap(), 3).unwrap()
}

async fn fixtures() -> (
    TlsJetStreamCluster,
    SessionGenerationRegistry,
    async_nats::jetstream::Context,
    RestoreFence,
) {
    let issuer = NatsToken::new("session-series-init").unwrap();
    let cluster = TlsJetStreamCluster::start(&[(
        issuer.clone(),
        serde_json::json!({
            "publish": [
                "$JS.API.INFO",
                "$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS",
                "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS",
                "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
                "$KV.SEALING_DATA_KEYS.>",
                format!("$JS.API.STREAM.CREATE.KV_{RESTORE_FENCE_BUCKET}"),
                format!("$JS.API.STREAM.INFO.KV_{RESTORE_FENCE_BUCKET}"),
                format!("$JS.API.STREAM.MSG.GET.KV_{RESTORE_FENCE_BUCKET}"),
                format!("$JS.API.DIRECT.GET.KV_{RESTORE_FENCE_BUCKET}.$KV.{RESTORE_FENCE_BUCKET}.restore-fence"),
                format!("$KV.{RESTORE_FENCE_BUCKET}.>"),
                format!("$JS.API.STREAM.CREATE.{SESSION_EVENTS}"),
                format!("$JS.API.STREAM.INFO.{SESSION_EVENTS}"),
                format!("$JS.API.STREAM.MSG.GET.{SESSION_EVENTS}"),
                format!("{NAMESPACE}.session.sessions.>")
            ],
            "subscribe": ["_INBOX.>"]
        }),
    )])
    .await;
    let config = cluster.config(&issuer).expect("issuer config");
    let client = connect_once(&config, config.auth.clone(), WAIT).await.expect("connect");
    let context = async_nats::jetstream::new(client);
    context.create_stream(registry_stream_config()).await.unwrap();
    context.create_stream(session_stream_config()).await.unwrap();
    let fence_bucket = context
        .create_key_value(kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            history: 1,
            storage: StorageType::File,
            num_replicas: 3,
            ..Default::default()
        })
        .await
        .expect("restore fence bucket");
    let fence = RestoreFence::new(fence_bucket);
    assert_eq!(fence.advance().await.expect("initialize fence"), 1);
    let registry = SessionGenerationRegistry::bind(context.clone()).await.unwrap();
    (cluster, registry, context, fence)
}

async fn reader_for(js: async_nats::jetstream::Context, series: SeriesId) -> OldestRetainedSessionGenerationReader {
    OldestRetainedSessionGenerationReader::open(js, &profile(), series)
        .await
        .unwrap()
}

fn sealed_fact(series: &SeriesId, generation: u32, subject_suffix: &str) -> Vec<u8> {
    let generation = Generation::new(generation).unwrap();
    let wraps = ShareWraps::new(vec![ShareWrap::new(
        KekRef::new("platform_key").unwrap(),
        WrappingAlgorithm::EnvelopeWrappingV1,
        WrappedDek::new(vec![generation.get() as u8; 8]).unwrap(),
    )])
    .unwrap();
    let share = [generation.get() as u8; 32];
    let (data_key, _) = derive_keys(
        &[Share::new(share)],
        SealingAlgorithm::Aes256GcmHkdfSha256,
        series,
        generation,
    )
    .unwrap();
    let subject = StoredSubject::new(format!("{NAMESPACE}.session.sessions.{subject_suffix}")).unwrap();
    let context = SealingContext::stream_event(
        series.tenant().clone(),
        StreamName::new(SESSION_EVENTS).unwrap(),
        subject,
        NatsMessageId::new(format!("msg-{subject_suffix}")).unwrap(),
        EventType::new("trogonai.session.sessions.v1alpha1.SessionStarted").unwrap(),
    );
    Sealer::new(data_key, wraps)
        .seal_envelope(&context, b"fact-plaintext-must-not-leak")
        .unwrap()
        .encode()
}

async fn publish_fact(js: &async_nats::jetstream::Context, session: &str, payload: Vec<u8>) {
    js.publish(format!("{NAMESPACE}.session.sessions.{session}"), payload.into())
        .await
        .unwrap()
        .await
        .unwrap();
}

#[tokio::test]
async fn initializes_only_when_registry_and_empty_session_history_agree() {
    let (_cluster, registry, js, fence) = fixtures().await;
    let series = series();
    let foreign = reader_for(js.clone(), self::series()).await;
    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &foreign).await,
        Err(SessionSeriesOperatorError::HistoryMismatch)
    ));
    let reader = reader_for(js, series.clone()).await;

    initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader)
        .await
        .unwrap();
    assert_eq!(registry.current(&series).await.unwrap().key_ref().generation().get(), 1);
    assert_eq!(fence.current().await.unwrap(), 1);
}

#[tokio::test]
async fn refuses_already_initialized_series_without_rewriting() {
    let (_cluster, registry, js, fence) = fixtures().await;
    let series = series();
    let reader = reader_for(js, series.clone()).await;

    initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader)
        .await
        .unwrap();
    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader).await,
        Err(SessionSeriesOperatorError::AlreadyInitialized)
    ));
}

#[tokio::test]
async fn fence_advance_during_create_refuses_verification_and_repeat_initialization() {
    let (_cluster, registry, js, fence) = fixtures().await;
    let series = series();
    let reader = reader_for(js.clone(), series.clone()).await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let custody = GateCustody {
        entered_prepare: Mutex::new(Some(entered_tx)),
        release_prepare: Mutex::new(Some(release_rx)),
    };

    let create = tokio::spawn({
        let series = series.clone();
        let fence = fence.clone();
        let registry = registry.clone();
        async move { initialize_first_generation(&fence, &registry, &series, &custody, &reader).await }
    });

    tokio::time::timeout(WAIT, entered_rx)
        .await
        .expect("custody preparation deadline")
        .expect("create reached custody prepare");
    assert_eq!(fence.advance().await.expect("advance during create"), 2);
    release_tx.send(()).expect("release create");

    assert!(matches!(
        create.await.expect("join create"),
        Err(SessionSeriesOperatorError::PostCreateVerification)
    ));
    assert_eq!(registry.current(&series).await.unwrap().key_ref().generation().get(), 1);
    let reader = reader_for(js, series.clone()).await;
    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader).await,
        Err(SessionSeriesOperatorError::AlreadyInitialized)
    ));
}

#[tokio::test]
async fn refuses_missing_registry_resurrection_when_session_history_retains_the_series() {
    let (_cluster, registry, js, fence) = fixtures().await;
    let series = series();
    publish_fact(&js, "sess-a", sealed_fact(&series, 1, "sess-a")).await;
    let reader = reader_for(js, series.clone()).await;

    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader).await,
        Err(SessionSeriesOperatorError::UnsafeRestore(
            UnsafeSessionSeriesRestore::RetainedHistory
        ))
    ));
    assert!(matches!(
        registry.current(&series).await,
        Err(SessionGenerationError::Missing)
    ));
}

#[tokio::test]
async fn allows_a_new_tenant_when_only_foreign_sealed_history_exists() {
    let (_cluster, registry, js, fence) = fixtures().await;
    let authorized = series();
    let foreign = series();
    publish_fact(&js, "foreign", sealed_fact(&foreign, 1, "foreign")).await;
    let reader = reader_for(js, authorized.clone()).await;

    initialize_first_generation(&fence, &registry, &authorized, &CUSTODY, &reader)
        .await
        .unwrap();
    assert_eq!(
        registry
            .current(&authorized)
            .await
            .unwrap()
            .key_ref()
            .generation()
            .get(),
        1
    );
    assert!(matches!(
        registry.current(&foreign).await,
        Err(SessionGenerationError::Missing)
    ));
}

#[tokio::test]
async fn refuses_unmarked_or_malformed_history_instead_of_treating_it_as_absence() {
    let (_cluster, registry, js, fence) = fixtures().await;
    let series = series();
    publish_fact(&js, "plain", b"not-a-sealed-envelope".to_vec()).await;
    let reader = reader_for(js, series.clone()).await;

    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader).await,
        Err(SessionSeriesOperatorError::UnsafeRestore(
            UnsafeSessionSeriesRestore::History(_)
        ))
    ));
    assert!(matches!(
        registry.current(&series).await,
        Err(SessionGenerationError::Missing)
    ));
}
