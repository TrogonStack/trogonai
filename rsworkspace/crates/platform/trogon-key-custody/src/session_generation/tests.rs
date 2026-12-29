use std::{
    io,
    time::{Duration, SystemTime},
};

use async_nats::jetstream::stream::{Config, DiscardPolicy, StorageType};
use buffa::Message as _;
use trogon_nats::test_support::{JetStreamTestServer, TlsJetStreamCluster};
use trogon_nats::{NatsToken, connect_once};
use trogon_sealing::{Generation, KekRef, ShareWrap, WrappedDek, WrappingAlgorithm};
use trogonai_proto::sealing::v1::{SessionGenerationRecord, session_generation_record};

use super::*;
use crate::files_generation::{FilesGenerationCustody, FilesGenerationError, FilesGenerationRegistry};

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

impl FilesGenerationCustody for Custody {
    type Error = io::Error;

    async fn prepare(&self, key_ref: &DataKeyRef) -> Result<ShareWraps, Self::Error> {
        SessionGenerationCustody::prepare(self, key_ref).await
    }

    async fn verify(&self, key_ref: &DataKeyRef, stored: &ShareWraps) -> Result<(), Self::Error> {
        SessionGenerationCustody::verify(self, key_ref, stored).await
    }
}

const CUSTODY: Custody = Custody;

fn series() -> SeriesId {
    format!("{}.SESSION_EVENTS", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap()
}

fn other_series() -> SeriesId {
    "ABBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB.SESSION_EVENTS"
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

fn units(n: u64) -> SealingUnits {
    SealingUnits::new(n).unwrap()
}

fn entry(series: &SeriesId, generation: u32, reserved: SealingUnits, at: SystemTime) -> SessionGeneration {
    SessionGeneration::new(
        DataKeyRef::new(series.clone(), Generation::new(generation).unwrap()),
        wraps(generation),
        at,
        reserved,
        at,
    )
    .unwrap()
}

fn stream_config() -> Config {
    Config {
        name: "KV_SEALING_DATA_KEYS".into(),
        subjects: vec!["$KV.SEALING_DATA_KEYS.>".into()],
        storage: StorageType::File,
        discard: DiscardPolicy::New,
        max_messages_per_subject: 1,
        deny_delete: true,
        deny_purge: true,
        num_replicas: 1,
        ..Default::default()
    }
}

async fn registry() -> (JetStreamTestServer, SessionGenerationRegistry) {
    let server = JetStreamTestServer::start().await;
    let context = server.jetstream().await;
    context.create_stream(stream_config()).await.unwrap();
    let registry = SessionGenerationRegistry::bind_with_replicas(context, 1).await.unwrap();
    (server, registry)
}

#[test]
fn wire_preserves_wrap_order_and_rejects_invalid_fields() {
    let series = series();
    let generation = entry(&series, 7, units(17), SystemTime::now());
    let encoded = generation.encode();
    assert_eq!(SessionGeneration::decode(&series, &encoded).unwrap(), generation);
    let other = other_series();
    assert!(matches!(
        SessionGeneration::decode(&other, &encoded),
        Err(SessionGenerationError::Corrupt)
    ));

    let wire = SessionGenerationRecord::decode_from_slice(&encoded).unwrap();
    for malformed in [
        SessionGenerationRecord {
            reserved_units: SealingUnits::GENERATION_CAP.get() + 1,
            ..wire.clone()
        },
        SessionGenerationRecord {
            sealing_state: session_generation_record::SealingState::Unspecified.into(),
            ..wire.clone()
        },
        SessionGenerationRecord {
            cutover: session_generation_record::Cutover::Unspecified.into(),
            ..wire.clone()
        },
        SessionGenerationRecord {
            wrapped_deks: vec![wire.wrapped_deks[0].clone(); 2],
            ..wire.clone()
        },
        SessionGenerationRecord {
            last_reserved_at: buffa_types::google::protobuf::Timestamp::default().into(),
            ..wire
        },
    ] {
        assert!(matches!(
            SessionGeneration::decode(&series, &malformed.encode_to_vec()),
            Err(SessionGenerationError::Corrupt)
        ));
    }
}

#[test]
fn generation_does_not_reuse_numbers_or_accept_a_backwards_clock() {
    let now = SystemTime::now();
    let mut current = entry(&series(), u32::MAX, SealingUnits::GENERATION_CAP, now);
    assert!(matches!(
        current.successor(),
        Err(SessionGenerationError::GenerationExhausted)
    ));
    assert!(matches!(
        current.try_reserve(units(1), now - Duration::from_secs(1)),
        Err(SessionGenerationError::Clock)
    ));
    assert_eq!(current.reserved(), SealingUnits::GENERATION_CAP);
}

#[tokio::test]
async fn native_session_initialization_rejects_files_and_wrong_stream() {
    let (_server, registry) = registry().await;
    let series = series();
    let files_series = format!("{}.OBJ_files", series.tenant()).parse().unwrap();
    let wrong_stream = format!("{}.OTHER_EVENTS", series.tenant()).parse().unwrap();
    assert!(matches!(
        registry.initialize(&files_series, &CUSTODY).await,
        Err(SessionGenerationError::Series)
    ));
    assert!(matches!(
        registry.initialize(&wrong_stream, &CUSTODY).await,
        Err(SessionGenerationError::Series)
    ));
    assert!(matches!(
        FilesGenerationRegistry::bind_with_replicas(registry.store.context.clone(), 1)
            .await
            .unwrap()
            .initialize(&series, &CUSTODY)
            .await,
        Err(FilesGenerationError::Series)
    ));

    let bad_checksum = format!("{}.SESSION_EVENTS", "A".repeat(55) + "B").parse().unwrap();
    assert!(matches!(
        registry.initialize(&bad_checksum, &CUSTODY).await,
        Err(SessionGenerationError::Series)
    ));
    registry.initialize(&series, &CUSTODY).await.unwrap();
    for amount in [0, 2, 4096] {
        assert!(matches!(
            registry.reserve(&series, units(amount), &CUSTODY).await,
            Err(SessionGenerationError::Units)
        ));
    }
    assert_eq!(registry.current(&series).await.unwrap().reserved(), SealingUnits::ZERO);
    let reservation = registry.reserve(&series, units(1), &CUSTODY).await.unwrap();
    assert_eq!(reservation.units(), units(1));
    assert_eq!(reservation.generation().key_ref().generation().get(), 1);
    assert_eq!(
        ConfirmedSealReservation::key_ref(&reservation),
        reservation.generation().key_ref()
    );
    assert_eq!(
        ConfirmedSealReservation::wraps(&reservation),
        reservation.generation().wraps()
    );
    assert_eq!(ConfirmedSealReservation::units(&reservation), units(1));
    assert_eq!(registry.current(&series).await.unwrap().reserved(), units(1));
}

#[tokio::test]
async fn native_session_rotation_commits_age_rotation() {
    let (_server, registry) = registry().await;
    let series = series();
    let old = entry(
        &series,
        1,
        units(25),
        SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60),
    );
    let initial_revision = registry.commit(&session_key(&series).unwrap(), 0, &old).await.unwrap();
    let reservation = registry.reserve(&series, units(1), &CUSTODY).await.unwrap();
    assert_eq!(reservation.revision().get(), initial_revision.get() + 1);
    assert_eq!(reservation.generation().key_ref().generation().get(), 2);
    assert_eq!(reservation.generation().wraps(), &wraps(2));
    assert_eq!(reservation.generation().reserved(), units(1));
}

#[tokio::test]
async fn concurrent_session_writers_pay_for_distinct_reservations_on_one_successor() {
    let series = series();
    let provisioner = NatsToken::new("provisioner").unwrap();
    let writer = NatsToken::new("issuer-a").unwrap();
    let other_writer = NatsToken::new("issuer-b").unwrap();
    let access = serde_json::json!({
        "publish": [
            "$JS.API.STREAM.INFO.KV_SEALING_DATA_KEYS",
            "$JS.API.STREAM.MSG.GET.KV_SEALING_DATA_KEYS",
            format!("$KV.SEALING_DATA_KEYS.{series}")
        ],
        "subscribe": ["_INBOX.>"]
    });
    let cluster = TlsJetStreamCluster::start(&[
        (
            provisioner.clone(),
            serde_json::json!({
                "publish": ["$JS.API.STREAM.CREATE.KV_SEALING_DATA_KEYS"],
                "subscribe": ["_INBOX.>"]
            }),
        ),
        (writer.clone(), access.clone()),
        (other_writer.clone(), access),
    ])
    .await;
    let connect = async |name: &NatsToken| {
        let config = cluster.config(name).unwrap();
        let client = connect_once(&config, config.auth.clone(), Duration::from_secs(5))
            .await
            .unwrap();
        async_nats::jetstream::new(client)
    };
    connect(&provisioner)
        .await
        .create_stream(Config {
            num_replicas: 3,
            ..stream_config()
        })
        .await
        .unwrap();
    let registry = SessionGenerationRegistry::bind(connect(&writer).await).await.unwrap();
    let peer = SessionGenerationRegistry::bind(connect(&other_writer).await)
        .await
        .unwrap();
    let old = entry(&series, 1, SealingUnits::GENERATION_CAP, SystemTime::now());
    registry.commit(&session_key(&series).unwrap(), 0, &old).await.unwrap();
    let (left, right) = tokio::join!(
        registry.reserve(&series, units(1), &CUSTODY),
        peer.reserve(&series, units(1), &CUSTODY)
    );
    let (left, right) = (left.unwrap(), right.unwrap());
    assert_ne!(left.revision(), right.revision());
    assert_eq!(left.generation().key_ref(), right.generation().key_ref());
    assert_eq!(left.generation().wraps(), right.generation().wraps());
    let current = registry.current(&series).await.unwrap();
    assert_eq!(current.key_ref().generation().get(), 2);
    assert_eq!(current.reserved(), units(2));
}

#[test]
fn registry_refuses_a_wrap_that_cannot_fit_a_lease() {
    let series = series();
    let encoded = entry(&series, 1, units(1), SystemTime::now()).encode();
    let mut wire = SessionGenerationRecord::decode_from_slice(&encoded).unwrap();
    wire.wrapped_deks[0].wrapped_dek = vec![1; 65_537];
    assert!(matches!(
        SessionGeneration::decode(&series, &wire.encode_to_vec()),
        Err(SessionGenerationError::Corrupt)
    ));
}
