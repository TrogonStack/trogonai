#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::convert::Infallible;
use std::num::NonZeroU64;
use std::time::Duration;

use async_nats::jetstream;
use nkeys::{KeyPair, KeyPairType};
use trogon_decider_runtime::EventId;
use trogon_nats::{NatsToken, test_support::JetStreamTestServer};
use trogon_sealing::{
    DataKey, DataKeyRef, Generation, KekRef, LeaseForOpen, LeaseForSeal, MessageFullName, NamingKey, ObjectName,
    ObjectStoreName, OpenLease, SealLease, SealedEnvelope, Sealer, SealingAlgorithm, SealingContext, SealingUnits,
    SeriesId, Share, ShareWrap, ShareWraps, StoreName, StreamName, WrappedDek, WrappingAlgorithm, derive_keys,
};
use trogon_std::env::{ReadEnv, SystemEnv};
use uuid::Uuid;

use super::{OldestRetainedSessionGenerationError, OldestRetainedSessionGenerationReader};
use crate::SessionFactCodec;
use crate::SessionKey;
use crate::SessionStreamProfile;
use crate::sealed::leased::LeasedSessionFactCodec;

const STREAM: &str = "SESSION_EVENTS";
const NAMESPACE: &str = "sessions-retained";
const PLATFORM_KEY: &str = "platform-key";

async fn server() -> JetStreamTestServer {
    match SystemEnv.var("TROGON_SESSION_TEST_NETWORK") {
        Ok(network) => JetStreamTestServer::start_on_network(&network).await,
        Err(_) => JetStreamTestServer::start().await,
    }
}

fn tenant() -> String {
    let key = KeyPair::new_account();
    assert_eq!(key.key_pair_type(), KeyPairType::Account);
    key.public_key()
}

fn series_for(tenant: &str) -> SeriesId {
    SeriesId::new(
        tenant.parse().unwrap(),
        StoreName::Stream(StreamName::new(STREAM).unwrap()),
    )
}

fn profile() -> SessionStreamProfile {
    SessionStreamProfile::new(STREAM, NatsToken::new(NAMESPACE).unwrap(), 1).unwrap()
}

fn stream_config() -> jetstream::stream::Config {
    jetstream::stream::Config {
        name: STREAM.into(),
        subjects: vec![format!("{NAMESPACE}.session.sessions.>")],
        storage: jetstream::stream::StorageType::File,
        retention: jetstream::stream::RetentionPolicy::Limits,
        discard: jetstream::stream::DiscardPolicy::New,
        max_bytes: 4 * 1024 * 1024,
        max_messages: 1024,
        max_message_size: 262144,
        deny_delete: true,
        deny_purge: true,
        allow_atomic_publish: true,
        num_replicas: 1,
        ..Default::default()
    }
}

#[derive(Clone)]
struct FixedAuthority {
    series: SeriesId,
    generation: Generation,
    share: [u8; 32],
    wraps: ShareWraps,
}

impl FixedAuthority {
    fn new(tenant: &str, generation: u32, wrap_marker: u8) -> Self {
        let wraps = ShareWraps::new(vec![ShareWrap::new(
            KekRef::new(PLATFORM_KEY).unwrap(),
            WrappingAlgorithm::EnvelopeWrappingV1,
            WrappedDek::new(vec![wrap_marker; 8]).unwrap(),
        )])
        .unwrap();
        Self {
            series: series_for(tenant),
            generation: Generation::new(generation).unwrap(),
            share: [wrap_marker; 32],
            wraps,
        }
    }

    fn keys(&self) -> (DataKey, NamingKey) {
        derive_keys(
            &[Share::new(self.share)],
            SealingAlgorithm::Aes256GcmHkdfSha256,
            &self.series,
            self.generation,
        )
        .unwrap()
    }
}

impl LeaseForSeal for FixedAuthority {
    type Error = Infallible;

    async fn lease_for_seal(&self, series: &SeriesId, units: SealingUnits) -> Result<SealLease, Self::Error> {
        assert_eq!(series, &self.series);
        assert_eq!(units.get(), 1);
        let (data_key, naming_key) = self.keys();
        Ok(SealLease::new(data_key, naming_key, self.wraps.clone()))
    }
}

impl LeaseForOpen for FixedAuthority {
    type Error = Infallible;

    async fn lease_for_open(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
        assert_eq!(key_ref.series_id(), &self.series);
        assert_eq!(key_ref.generation(), self.generation);
        assert_eq!(wraps, &self.wraps);
        let (data_key, _) = self.keys();
        Ok(OpenLease::new(data_key, wraps.clone()))
    }
}

async fn seal_fact(tenant: &str, generation: u32, wrap_marker: u8, session: &str) -> Vec<u8> {
    let authority = FixedAuthority::new(tenant, generation, wrap_marker);
    let codec = LeasedSessionFactCodec::new(authority, tenant, STREAM).unwrap();
    assert_eq!(codec.stream_name().as_str(), profile().stream_name());
    let key = SessionKey::new(NatsToken::new(NAMESPACE).unwrap(), session).unwrap();
    let event_id = EventId::new(Uuid::from_bytes([generation as u8; 16]));
    let sealed = codec
        .seal(
            &key,
            event_id,
            "trogonai.session.sessions.v1alpha1.SessionStarted",
            b"fact-plaintext-must-not-leak",
        )
        .await
        .unwrap();
    // Prove the retained reader inspects real sealed fact encoding, not a
    // hand-built stand-in, and that plaintext stays out of the stored bytes.
    let envelope = SealedEnvelope::decode(&sealed).expect("sealed Session fact");
    assert_eq!(envelope.series_id(), &series_for(tenant));
    assert_eq!(envelope.generation().get(), generation);
    assert!(
        !sealed
            .windows(b"fact-plaintext-must-not-leak".len())
            .any(|window| window == b"fact-plaintext-must-not-leak")
    );
    sealed
}

fn unexpected_store_envelope(tenant: &str) -> Vec<u8> {
    let series: SeriesId = format!("{tenant}.OBJ_files").parse().unwrap();
    let generation = Generation::new(1).unwrap();
    let wraps = ShareWraps::new(vec![ShareWrap::new(
        KekRef::new(PLATFORM_KEY).unwrap(),
        WrappingAlgorithm::EnvelopeWrappingV1,
        WrappedDek::new(vec![7; 8]).unwrap(),
    )])
    .unwrap();
    let (data_key, _) = derive_keys(
        &[Share::new([7; 32])],
        SealingAlgorithm::Aes256GcmHkdfSha256,
        &series,
        generation,
    )
    .unwrap();
    let context = SealingContext::object(
        tenant.parse().unwrap(),
        "OBJ_files".parse::<ObjectStoreName>().unwrap(),
        ObjectName::new("imports/abc/1/nonce").unwrap(),
        MessageFullName::new("trogonai.files.imports.v1alpha1.FileStored").unwrap(),
    );
    Sealer::new(data_key, wraps)
        .seal_envelope(&context, b"object")
        .unwrap()
        .encode()
}

async fn publish(js: &jetstream::Context, session: &str, payload: Vec<u8>) {
    js.publish(format!("{NAMESPACE}.session.sessions.{session}"), payload.into())
        .await
        .unwrap()
        .await
        .unwrap();
}

#[tokio::test]
async fn yields_the_lowest_retained_generation_across_out_of_order_appends() {
    let server = server().await;
    let js = server.jetstream().await;
    js.create_stream(stream_config()).await.unwrap();

    let authorized = tenant();
    let foreign = tenant();
    // Higher generation lands first; a delayed lower generation follows, with a
    // foreign Session tenant envelope interleaved on the shared stream.
    let newer = seal_fact(&authorized, 2, 4, "newer").await;
    let foreign_first = seal_fact(&foreign, 1, 9, "foreign").await;
    let older = seal_fact(&authorized, 1, 3, "older").await;
    publish(&js, "newer", newer).await;
    publish(&js, "foreign", foreign_first).await;
    publish(&js, "older", older).await;

    let reader = OldestRetainedSessionGenerationReader::open(js, &profile(), series_for(&authorized))
        .await
        .unwrap();
    assert_ne!(reader.series().tenant().as_str(), NAMESPACE);
    assert_eq!(reader.series().store().to_string(), STREAM);
    assert_eq!(profile().stream_name(), STREAM);

    let oldest = reader.oldest_retained().await.unwrap().expect("retained generation");
    assert_eq!(oldest.generation().get(), 1);
    assert_eq!(oldest.key_ref().series_id(), &series_for(&authorized));
    assert_eq!(oldest.wraps().as_slice()[0].wrapped_dek().as_bytes(), &[3; 8]);
    let debug = format!("{oldest:?}");
    assert!(debug.contains("OldestRetainedSessionGeneration"));
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains("data_key"));
    assert!(!debug.to_lowercase().contains("plaintext"));
    assert!(!debug.contains(PLATFORM_KEY));
    assert!(!debug.contains("WrappedDek"));
    assert!(!debug.contains("[3, 3, 3, 3, 3, 3, 3, 3]"));
}

#[tokio::test]
async fn empty_streams_and_foreign_only_history_yield_absence() {
    let server = server().await;
    let js = server.jetstream().await;
    js.create_stream(stream_config()).await.unwrap();

    let authorized = tenant();
    let reader = OldestRetainedSessionGenerationReader::open(js.clone(), &profile(), series_for(&authorized))
        .await
        .unwrap();
    assert!(reader.oldest_retained().await.unwrap().is_none());

    let foreign = seal_fact(&tenant(), 1, 1, "foreign-only").await;
    publish(&js, "foreign-only", foreign).await;
    assert!(reader.oldest_retained().await.unwrap().is_none());
}

#[tokio::test]
async fn refuses_unauthenticated_series_and_profile_mismatch() {
    let server = server().await;
    let js = server.jetstream().await;
    js.create_stream(stream_config()).await.unwrap();

    let files: SeriesId = format!("{}.OBJ_files", tenant()).parse().unwrap();
    assert!(matches!(
        OldestRetainedSessionGenerationReader::open(js.clone(), &profile(), files).await,
        Err(OldestRetainedSessionGenerationError::Series)
    ));

    let bad_checksum: SeriesId = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA2.SESSION_EVENTS"
        .parse()
        .unwrap();
    assert!(matches!(
        OldestRetainedSessionGenerationReader::open(js.clone(), &profile(), bad_checksum).await,
        Err(OldestRetainedSessionGenerationError::Series)
    ));

    let other_profile = SessionStreamProfile::new("OTHER_EVENTS", NatsToken::new(NAMESPACE).unwrap(), 1).unwrap();
    assert!(matches!(
        OldestRetainedSessionGenerationReader::open(js, &other_profile, series_for(&tenant())).await,
        Err(OldestRetainedSessionGenerationError::ProfileSeriesMismatch)
    ));
}

#[tokio::test]
async fn fails_closed_for_malformed_unexpected_store_conflicts_bounds_and_replacement() {
    let server = server().await;
    let js = server.jetstream().await;
    js.create_stream(stream_config()).await.unwrap();

    let authorized = tenant();
    publish(&js, "broken", b"not-a-sealed-envelope".to_vec()).await;
    let reader = OldestRetainedSessionGenerationReader::open(js.clone(), &profile(), series_for(&authorized))
        .await
        .unwrap();
    assert!(matches!(
        reader.oldest_retained().await,
        Err(OldestRetainedSessionGenerationError::MalformedEnvelope)
    ));

    js.delete_stream(STREAM).await.unwrap();
    js.create_stream(stream_config()).await.unwrap();
    publish(&js, "object", unexpected_store_envelope(&authorized)).await;
    let against_object = OldestRetainedSessionGenerationReader::open(js.clone(), &profile(), series_for(&authorized))
        .await
        .unwrap();
    assert!(matches!(
        against_object.oldest_retained().await,
        Err(OldestRetainedSessionGenerationError::MalformedEnvelope)
    ));

    js.delete_stream(STREAM).await.unwrap();
    js.create_stream(stream_config()).await.unwrap();
    let first = seal_fact(&authorized, 1, 3, "conflict-a").await;
    let conflict = seal_fact(&authorized, 1, 5, "conflict-b").await;
    publish(&js, "conflict-a", first).await;
    publish(&js, "conflict-b", conflict).await;
    let against_conflict = OldestRetainedSessionGenerationReader::open(js.clone(), &profile(), series_for(&authorized))
        .await
        .unwrap();
    assert!(matches!(
        against_conflict.oldest_retained().await,
        Err(OldestRetainedSessionGenerationError::ConflictingWraps)
    ));

    js.delete_stream(STREAM).await.unwrap();
    js.create_stream(stream_config()).await.unwrap();
    let foreign = seal_fact(&tenant(), 1, 1, "a").await;
    publish(&js, "a", foreign.clone()).await;
    publish(&js, "b", foreign.clone()).await;
    publish(&js, "c", foreign).await;
    let bounded = OldestRetainedSessionGenerationReader::open_with_limit(
        js.clone(),
        &profile(),
        series_for(&authorized),
        NonZeroU64::new(2).unwrap(),
    )
    .await
    .unwrap();
    assert!(matches!(
        bounded.oldest_retained().await,
        Err(OldestRetainedSessionGenerationError::IncompleteHistory)
    ));

    let pinned = OldestRetainedSessionGenerationReader::open(js.clone(), &profile(), series_for(&authorized))
        .await
        .unwrap();
    js.delete_stream(STREAM).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    js.create_stream(stream_config()).await.unwrap();
    assert!(matches!(
        pinned.oldest_retained().await,
        Err(OldestRetainedSessionGenerationError::StreamChanged)
            | Err(OldestRetainedSessionGenerationError::Inspect(_))
            | Err(OldestRetainedSessionGenerationError::Read(_))
    ));
}
