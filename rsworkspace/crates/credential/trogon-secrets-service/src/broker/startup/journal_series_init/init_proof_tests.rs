//! Retained-history and restore-fence composition for first Journal generation.
//!
//! These tests exercise the shared production
//! [`super::initialize_first_generation`] path: real [`RestoreFence`]
//! attestation, [`OldestRetainedJournalGenerationReader`],
//! [`JournalGenerationRegistry::initialize`] through the custody trait, and
//! post-create rechecks.

use std::io;
use std::sync::Mutex;
use std::time::Duration;

use async_nats::jetstream::kv;
use async_nats::jetstream::stream::{Config, DiscardPolicy, RetentionPolicy, StorageType};
use tokio::sync::oneshot;
use trogon_key_custody::journal_generation::{
    JournalGenerationCustody, JournalGenerationError, JournalGenerationRegistry, JournalStore,
};
use trogon_nats::{connect_once, test_support::TlsJetStreamCluster};
use trogon_sealing::{
    DataKeyRef, EventType, Generation, KekRef, NatsMessageId, Sealer, SealingAlgorithm, SealingContext, SeriesId,
    Share, ShareWrap, ShareWraps, StoredSubject, StreamName, WrappedDek, WrappingAlgorithm, derive_keys,
};
use trogon_session_store::{
    OldestRetainedJournalGenerationReader, PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX,
    PROVIDER_PRIMARY_COMPLETIONS_STREAM,
};

use crate::broker::store::{RESTORE_FENCE_BUCKET, RestoreFence};

use super::{JournalSeriesOperatorError, UnsafeJournalSeriesRestore, initialize_first_generation};

struct Custody;

impl JournalGenerationCustody for Custody {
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

impl JournalGenerationCustody for GateCustody {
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
const JOURNAL: JournalStore = JournalStore::PrimaryCompletions;
const MAX_SEALED_JOURNAL_FACT_BYTES: i32 = 262_144;
const WAIT: Duration = Duration::from_secs(5);

fn series() -> SeriesId {
    format!(
        "{}.{}",
        nkeys::KeyPair::new_account().public_key(),
        PROVIDER_PRIMARY_COMPLETIONS_STREAM
    )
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

fn journal_subject(tenant: &str, suffix: &str) -> String {
    format!("{tenant}.model_access.v1.primary_completion.{suffix}.item")
}

fn journal_stream_config(subjects: Vec<String>) -> Config {
    Config {
        name: PROVIDER_PRIMARY_COMPLETIONS_STREAM.into(),
        subjects,
        storage: StorageType::File,
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::New,
        max_bytes: 4 * 1024 * 1024,
        max_messages: 1024,
        max_message_size: MAX_SEALED_JOURNAL_FACT_BYTES,
        deny_delete: true,
        deny_purge: true,
        allow_atomic_publish: true,
        num_replicas: 3,
        ..Default::default()
    }
}

async fn fixtures() -> (
    TlsJetStreamCluster,
    JournalGenerationRegistry,
    async_nats::jetstream::Context,
    RestoreFence,
) {
    let issuer = trogon_nats::NatsToken::new("journal-series-init").unwrap();
    let cluster = TlsJetStreamCluster::start(&[
        (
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
                    format!("$JS.API.STREAM.CREATE.{PROVIDER_PRIMARY_COMPLETIONS_STREAM}"),
                    format!("$JS.API.STREAM.INFO.{PROVIDER_PRIMARY_COMPLETIONS_STREAM}"),

                    format!("*{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}")
                ],
                "subscribe": ["_INBOX.>"]
            }),
        ),
        (
            trogon_nats::NatsToken::new("journal-series-reader").unwrap(),
            serde_json::json!({
                "publish": [
                    format!("$JS.API.STREAM.INFO.{PROVIDER_PRIMARY_COMPLETIONS_STREAM}"),
                    format!("$JS.API.STREAM.MSG.GET.{PROVIDER_PRIMARY_COMPLETIONS_STREAM}")
                ],
                "subscribe": ["_INBOX.>"]
            }),
        ),
    ])
    .await;
    let config = cluster.config(&issuer).expect("issuer config");
    let client = connect_once(&config, config.auth.clone(), WAIT).await.expect("connect");
    let context = async_nats::jetstream::new(client);
    context.create_stream(registry_stream_config()).await.unwrap();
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
    let registry = JournalGenerationRegistry::bind(context.clone(), JOURNAL).await.unwrap();
    (cluster, registry, context, fence)
}

async fn ensure_journal_subjects(js: &async_nats::jetstream::Context, subjects: Vec<String>) {
    js.create_stream(journal_stream_config(subjects)).await.unwrap();
}

async fn reader_for(cluster: &TlsJetStreamCluster, series: SeriesId) -> OldestRetainedJournalGenerationReader {
    let config = cluster
        .config(&trogon_nats::NatsToken::new("journal-series-reader").unwrap())
        .unwrap();
    let client = connect_once(&config, config.auth.clone(), WAIT)
        .await
        .expect("history reader");
    let js = async_nats::jetstream::new(client);
    OldestRetainedJournalGenerationReader::open(js, series).await.unwrap()
}

fn sealed_fact(series: &SeriesId, generation: u32, subject: &str) -> Vec<u8> {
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
    let stored_subject = StoredSubject::new(subject.to_owned()).unwrap();
    let context = SealingContext::stream_event(
        series.tenant().clone(),
        StreamName::new(PROVIDER_PRIMARY_COMPLETIONS_STREAM).unwrap(),
        stored_subject,
        NatsMessageId::new(format!("msg-{}", subject.rsplit('.').next().unwrap_or("journal"))).unwrap(),
        EventType::new(<trogon_session_store::wire::CompleteAssistantMessage as buffa::MessageName>::FULL_NAME)
            .unwrap(),
    );
    Sealer::new(data_key, wraps)
        .seal_envelope(&context, b"journal-fact-plaintext-must-not-leak")
        .unwrap()
        .encode()
}

async fn publish_fact(js: &async_nats::jetstream::Context, subject: &str, payload: Vec<u8>) {
    js.publish(subject.to_owned(), payload.into())
        .await
        .unwrap()
        .await
        .unwrap();
}

#[tokio::test]
async fn initializes_only_when_registry_and_empty_journal_history_agree() {
    let (cluster, registry, js, fence) = fixtures().await;
    let series = series();
    let foreign_series = self::series();
    ensure_journal_subjects(
        &js,
        vec![
            format!(
                "{}{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}",
                series.tenant().as_str()
            ),
            format!(
                "{}{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}",
                foreign_series.tenant().as_str()
            ),
        ],
    )
    .await;
    let foreign = reader_for(&cluster, foreign_series).await;
    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &foreign).await,
        Err(JournalSeriesOperatorError::HistoryMismatch)
    ));
    let reader = reader_for(&cluster, series.clone()).await;

    initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader)
        .await
        .unwrap();
    let current = registry.current(&series).await.unwrap();
    assert_eq!(current.key_ref().generation().get(), 1);
    assert_eq!(current.reserved(), trogon_sealing::SealingUnits::ZERO);
    assert_eq!(fence.current().await.unwrap(), 1);
    assert!(reader.oldest_retained().await.unwrap().is_none());
}

#[tokio::test]
async fn refuses_already_initialized_series_without_rewriting() {
    let (cluster, registry, js, fence) = fixtures().await;
    let series = series();
    ensure_journal_subjects(
        &js,
        vec![format!(
            "{}{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}",
            series.tenant().as_str()
        )],
    )
    .await;
    let reader = reader_for(&cluster, series.clone()).await;

    initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader)
        .await
        .unwrap();
    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader).await,
        Err(JournalSeriesOperatorError::AlreadyInitialized)
    ));
}

#[tokio::test]
async fn fence_advance_during_create_refuses_verification_and_repeat_initialization() {
    let (cluster, registry, js, fence) = fixtures().await;
    let series = series();
    ensure_journal_subjects(
        &js,
        vec![format!(
            "{}{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}",
            series.tenant().as_str()
        )],
    )
    .await;
    let reader = reader_for(&cluster, series.clone()).await;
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
        Err(JournalSeriesOperatorError::PostCreateVerification)
    ));
    assert_eq!(registry.current(&series).await.unwrap().key_ref().generation().get(), 1);
    let reader = reader_for(&cluster, series.clone()).await;
    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader).await,
        Err(JournalSeriesOperatorError::AlreadyInitialized)
    ));
}

#[tokio::test]
async fn refuses_missing_registry_resurrection_when_journal_history_retains_the_series() {
    let (cluster, registry, js, fence) = fixtures().await;
    let series = series();
    ensure_journal_subjects(
        &js,
        vec![format!(
            "{}{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}",
            series.tenant().as_str()
        )],
    )
    .await;
    let subject = journal_subject(series.tenant().as_str(), "retained");
    publish_fact(&js, &subject, sealed_fact(&series, 1, &subject)).await;
    let reader = reader_for(&cluster, series.clone()).await;

    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader).await,
        Err(JournalSeriesOperatorError::UnsafeRestore(
            UnsafeJournalSeriesRestore::RetainedHistory
        ))
    ));
    assert!(matches!(
        registry.current(&series).await,
        Err(JournalGenerationError::Missing)
    ));
}

#[tokio::test]
async fn allows_a_new_tenant_when_only_foreign_sealed_history_exists() {
    let (cluster, registry, js, fence) = fixtures().await;
    let authorized = series();
    let foreign = series();
    ensure_journal_subjects(
        &js,
        vec![
            format!(
                "{}{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}",
                authorized.tenant().as_str()
            ),
            format!(
                "{}{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}",
                foreign.tenant().as_str()
            ),
        ],
    )
    .await;
    let foreign_subject = journal_subject(foreign.tenant().as_str(), "foreign");
    publish_fact(&js, &foreign_subject, sealed_fact(&foreign, 1, &foreign_subject)).await;
    let reader = reader_for(&cluster, authorized.clone()).await;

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
        Err(JournalGenerationError::Missing)
    ));
}

#[tokio::test]
async fn refuses_unmarked_or_malformed_history_instead_of_treating_it_as_absence() {
    let (cluster, registry, js, fence) = fixtures().await;
    let series = series();
    ensure_journal_subjects(
        &js,
        vec![format!(
            "{}{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}",
            series.tenant().as_str()
        )],
    )
    .await;
    let subject = journal_subject(series.tenant().as_str(), "plain");
    publish_fact(&js, &subject, b"not-a-sealed-envelope".to_vec()).await;
    let reader = reader_for(&cluster, series.clone()).await;

    assert!(matches!(
        initialize_first_generation(&fence, &registry, &series, &CUSTODY, &reader).await,
        Err(JournalSeriesOperatorError::UnsafeRestore(
            UnsafeJournalSeriesRestore::History(_)
        ))
    ));
    assert!(matches!(
        registry.current(&series).await,
        Err(JournalGenerationError::Missing)
    ));
}

#[tokio::test]
async fn registry_tombstones_and_corruption_are_never_first_creation() {
    let (cluster, registry, js, fence) = fixtures().await;
    let deleted = series();
    let corrupt = series();
    ensure_journal_subjects(
        &js,
        [&deleted, &corrupt]
            .map(|id| format!("{}{PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX}", id.tenant().as_str()))
            .to_vec(),
    )
    .await;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("KV-Operation", "DEL");
    js.publish_with_headers(format!("$KV.SEALING_DATA_KEYS.{deleted}"), headers, Vec::new().into())
        .await
        .unwrap()
        .await
        .unwrap();
    publish_fact(&js, &format!("$KV.SEALING_DATA_KEYS.{corrupt}"), vec![255]).await;
    let reader = reader_for(&cluster, deleted.clone()).await;
    assert!(matches!(
        initialize_first_generation(&fence, &registry, &deleted, &CUSTODY, &reader).await,
        Err(JournalSeriesOperatorError::UnsafeRestore(
            UnsafeJournalSeriesRestore::Tombstone
        ))
    ));
    let reader = reader_for(&cluster, corrupt.clone()).await;
    assert!(matches!(
        initialize_first_generation(&fence, &registry, &corrupt, &CUSTODY, &reader).await,
        Err(JournalSeriesOperatorError::Registry(JournalGenerationError::Corrupt))
    ));
    assert!(matches!(
        registry.current(&deleted).await,
        Err(JournalGenerationError::Tombstone)
    ));
    assert!(matches!(
        registry.current(&corrupt).await,
        Err(JournalGenerationError::Corrupt)
    ));
}
