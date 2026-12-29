use std::{
    io,
    time::{Duration, SystemTime},
};

use async_nats::{
    HeaderMap,
    jetstream::stream::{Config, DiscardPolicy, PersistenceMode, StorageType},
};
use buffa::Message as _;
use tokio::sync::Barrier;
use trogon_nats::{NatsToken, jetstream::NativeKvScope, test_support::JetStreamTestServer};
use trogon_sealing::{Generation, KekRef, ShareWrap, WrappedDek, WrappingAlgorithm};
use trogonai_proto::sealing::v1::{FilesGenerationRecord, files_generation_record};

use super::*;
use crate::generation_accounting::{MAX_CAS_ATTEMPTS, RECORD_LIMIT, StoreError, retry_on_conflict};
use crate::session_generation::{SessionGenerationCustody, SessionGenerationError, SessionGenerationRegistry};

mod profile {
    pub(super) use crate::generation_accounting::is_durable;
}

struct Custody {
    first_generation_barrier: Option<Barrier>,
    denied: Option<u32>,
}

impl FilesGenerationCustody for Custody {
    type Error = io::Error;

    async fn prepare(&self, key_ref: &DataKeyRef) -> Result<ShareWraps, Self::Error> {
        Ok(wraps(key_ref.generation().get()))
    }

    async fn verify(&self, key_ref: &DataKeyRef, stored: &ShareWraps) -> Result<(), Self::Error> {
        let generation = key_ref.generation().get();
        if generation == 1
            && let Some(barrier) = &self.first_generation_barrier
        {
            barrier.wait().await;
        }
        if self.denied == Some(generation) || stored != &wraps(generation) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

const CUSTODY: Custody = Custody {
    first_generation_barrier: None,
    denied: None,
};

fn series() -> SeriesId {
    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA.OBJ_files"
        .parse()
        .unwrap()
}

fn other_series() -> SeriesId {
    "ABBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB.OBJ_files"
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

fn entry(series: &SeriesId, generation: u32, reserved: SealingUnits, at: SystemTime) -> FilesGeneration {
    FilesGeneration::new(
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

async fn registry() -> (JetStreamTestServer, FilesGenerationRegistry) {
    let server = JetStreamTestServer::start().await;
    let context = server.jetstream().await;
    context.create_stream(stream_config()).await.unwrap();
    let registry = FilesGenerationRegistry::bind_with_replicas(context, 1).await.unwrap();
    (server, registry)
}

#[test]
fn wire_preserves_wrap_order_and_rejects_invalid_fields() {
    let series = series();
    let generation = entry(&series, 7, units(17), SystemTime::now());
    let encoded = generation.encode();
    assert_eq!(FilesGeneration::decode(&series, &encoded).unwrap(), generation);
    let other = other_series();
    assert!(matches!(
        FilesGeneration::decode(&other, &encoded),
        Err(FilesGenerationError::Corrupt)
    ));

    let wire = FilesGenerationRecord::decode_from_slice(&encoded).unwrap();
    for malformed in [
        FilesGenerationRecord {
            reserved_units: SealingUnits::GENERATION_CAP.get() + 1,
            ..wire.clone()
        },
        FilesGenerationRecord {
            sealing_state: files_generation_record::SealingState::Unspecified.into(),
            ..wire.clone()
        },
        FilesGenerationRecord {
            cutover: files_generation_record::Cutover::Unspecified.into(),
            ..wire.clone()
        },
        FilesGenerationRecord {
            wrapped_deks: vec![wire.wrapped_deks[0].clone(); 2],
            ..wire.clone()
        },
        FilesGenerationRecord {
            last_reserved_at: buffa_types::google::protobuf::Timestamp::default().into(),
            ..wire
        },
    ] {
        assert!(matches!(
            FilesGeneration::decode(&series, &malformed.encode_to_vec()),
            Err(FilesGenerationError::Corrupt)
        ));
    }
    let mut extra_field = encoded.to_vec();
    extra_field.extend_from_slice(&[0x40, 0x01]);
    assert!(matches!(
        FilesGeneration::decode(&series, &extra_field),
        Err(FilesGenerationError::Corrupt)
    ));
}

#[test]
fn generation_does_not_reuse_numbers_or_accept_a_backwards_clock() {
    let now = SystemTime::now();
    let mut current = entry(&series(), u32::MAX, SealingUnits::GENERATION_CAP, now);
    assert!(matches!(
        current.successor(),
        Err(FilesGenerationError::GenerationExhausted)
    ));
    assert!(matches!(
        current.try_reserve(units(1), now - Duration::from_secs(1)),
        Err(FilesGenerationError::Clock)
    ));
    assert_eq!(current.reserved(), SealingUnits::GENERATION_CAP);
}

#[tokio::test]
async fn retries_only_explicit_conflicts_with_a_fixed_budget() {
    let mut calls = 0;
    let conflict = retry_on_conflict(|| {
        calls += 1;
        std::future::ready(Err::<(), _>(StoreError::Write(NativeKvCasError::Conflict)))
    })
    .await;
    assert!(matches!(
        FilesGenerationError::from(conflict.unwrap_err()),
        FilesGenerationError::Contended
    ));
    assert_eq!(calls, MAX_CAS_ATTEMPTS);

    calls = 0;
    let uncertain = retry_on_conflict(|| {
        calls += 1;
        std::future::ready(Err::<(), _>(StoreError::Write(
            NativeKvCasError::InvalidAcknowledgement,
        )))
    })
    .await;
    assert!(matches!(
        FilesGenerationError::from(uncertain.unwrap_err()),
        FilesGenerationError::Write(NativeKvCasError::InvalidAcknowledgement)
    ));
    assert_eq!(calls, 1);
}

#[tokio::test]
async fn native_conditional_initialization_and_exact_reservation_are_durable() {
    let (_server, registry) = registry().await;
    let series = series();
    assert!(matches!(
        registry.reserve(&series, units(1), &CUSTODY).await,
        Err(FilesGenerationError::Missing)
    ));
    let other_store = format!("{}.KV_files", series.tenant()).parse().unwrap();
    assert!(matches!(
        registry.initialize(&other_store, &CUSTODY).await,
        Err(FilesGenerationError::Series)
    ));
    let session_series = format!("{}.SESSION_EVENTS", series.tenant()).parse().unwrap();
    assert!(matches!(
        registry.initialize(&session_series, &CUSTODY).await,
        Err(FilesGenerationError::Series)
    ));
    let (one, two) = tokio::join!(
        registry.initialize(&series, &CUSTODY),
        registry.initialize(&series, &CUSTODY)
    );
    assert!(matches!(
        (one, two),
        (Ok(()), Err(FilesGenerationError::AlreadyInitialized))
            | (Err(FilesGenerationError::AlreadyInitialized), Ok(()))
    ));
    let key = files_key(&series).unwrap();
    let (initial_revision, initial) = registry.read(&series, &key).await.unwrap().unwrap();
    assert_eq!(initial.key_ref().generation().get(), 1);
    assert_eq!(initial.reserved(), SealingUnits::ZERO);
    assert_eq!(initial.wraps(), &wraps(1));

    assert!(matches!(
        registry.reserve(&series, SealingUnits::ZERO, &CUSTODY).await,
        Err(FilesGenerationError::Units)
    ));
    assert!(matches!(
        registry
            .reserve(&series, units(SealingUnits::SEAL_CAP.get() + 1), &CUSTODY)
            .await,
        Err(FilesGenerationError::Units)
    ));
    let reservation = registry.reserve(&series, units(17), &CUSTODY).await.unwrap();
    assert_eq!(reservation.units(), units(17));
    assert_eq!(reservation.revision().get(), initial_revision.get() + 1);
    assert_eq!(reservation.generation().key_ref(), initial.key_ref());
    assert_eq!(reservation.generation().wraps(), initial.wraps());
    assert_eq!(reservation.generation().created_at(), initial.created_at());
    assert!(matches!(
        registry.commit(&key, initial_revision.get(), &initial).await,
        Err(FilesGenerationError::Write(NativeKvCasError::Conflict))
    ));

    let reopened = FilesGenerationRegistry::bind_with_replicas(registry.store.context.clone(), 1)
        .await
        .unwrap();
    assert_eq!(&reopened.current(&series).await.unwrap(), reservation.generation());
    assert_eq!(reopened.current(&series).await.unwrap().reserved(), units(17));
}

#[tokio::test]
async fn native_rotation_refuses_unverified_successor_then_commits_age_rotation() {
    let (_server, registry) = registry().await;
    let series = series();
    let old = entry(
        &series,
        1,
        units(25),
        SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60),
    );
    let initial_revision = registry.commit(&files_key(&series).unwrap(), 0, &old).await.unwrap();
    for denied in [1, 2] {
        let denied = Custody {
            denied: Some(denied),
            ..CUSTODY
        };
        assert!(matches!(
            registry.reserve(&series, units(3), &denied).await,
            Err(FilesGenerationError::Custody(_))
        ));
        assert_eq!(registry.current(&series).await.unwrap(), old);
    }
    let reservation = registry.reserve(&series, units(3), &CUSTODY).await.unwrap();
    assert_eq!(reservation.revision().get(), initial_revision.get() + 1);
    assert_eq!(reservation.generation().key_ref().generation().get(), 2);
    assert_eq!(reservation.generation().wraps(), &wraps(2));
    assert_eq!(reservation.generation().reserved(), units(3));
    assert_eq!(&registry.current(&series).await.unwrap(), reservation.generation());
}

#[tokio::test]
async fn native_racing_replicas_install_one_successor_and_keep_both_debits() {
    let (_server, registry) = registry().await;
    let series = series();
    let nearly_full = units(SealingUnits::GENERATION_CAP.get() - 1);
    let initial = entry(&series, 1, nearly_full, SystemTime::now());
    registry
        .commit(&files_key(&series).unwrap(), 0, &initial)
        .await
        .unwrap();
    let filled = registry.reserve(&series, units(1), &CUSTODY).await.unwrap();
    assert_eq!(filled.generation().key_ref().generation().get(), 1);
    assert_eq!(filled.generation().reserved(), SealingUnits::GENERATION_CAP);

    let replica = FilesGenerationRegistry::bind_with_replicas(registry.store.context.clone(), 1)
        .await
        .unwrap();
    let custody = Custody {
        first_generation_barrier: Some(Barrier::new(2)),
        ..CUSTODY
    };
    let (left, right) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(
            registry.reserve(&series, units(3), &custody),
            replica.reserve(&series, units(5), &custody)
        )
    })
    .await
    .unwrap();
    let (left, right) = (left.unwrap(), right.unwrap());
    assert_eq!(left.generation().key_ref(), right.generation().key_ref());
    assert_eq!(left.generation().key_ref().generation().get(), 2);
    assert_ne!(left.revision(), right.revision());
    let current = registry.current(&series).await.unwrap();
    assert_eq!(current.wraps(), &wraps(2));
    assert_eq!(current.reserved(), units(8));
}

#[tokio::test]
async fn native_tombstone_and_corruption_never_reinitialize_or_reserve() {
    let (_server, registry) = registry().await;
    let series = series();
    let wrong_series = other_series();
    let mut headers = HeaderMap::new();
    headers.insert("KV-Operation", "DEL");
    let subject = registry.store.scope.subject(&files_key(&series).unwrap());
    let valid = entry(&series, 1, units(7), SystemTime::now()).encode();
    registry
        .store
        .context
        .publish_with_headers(subject.clone(), headers, valid)
        .await
        .unwrap()
        .await
        .unwrap();
    assert!(matches!(
        registry.current(&series).await,
        Err(FilesGenerationError::Tombstone)
    ));
    assert!(matches!(
        registry.initialize(&series, &CUSTODY).await,
        Err(FilesGenerationError::Tombstone)
    ));
    assert!(matches!(
        registry.reserve(&series, units(1), &CUSTODY).await,
        Err(FilesGenerationError::Tombstone)
    ));

    let corrupt = entry(&wrong_series, 1, units(7), SystemTime::now()).encode();
    registry
        .store
        .context
        .publish(subject, corrupt)
        .await
        .unwrap()
        .await
        .unwrap();
    assert!(matches!(
        registry.current(&series).await,
        Err(FilesGenerationError::Corrupt)
    ));
    assert!(matches!(
        registry.reserve(&series, units(1), &CUSTODY).await,
        Err(FilesGenerationError::Corrupt)
    ));
    assert!(matches!(
        registry.initialize(&series, &CUSTODY).await,
        Err(FilesGenerationError::Corrupt)
    ));
}

#[tokio::test]
async fn native_registry_refuses_unknown_fields_in_nested_timestamps() {
    let (_server, registry) = registry().await;
    let series = series();
    let subject = registry.store.scope.subject(&files_key(&series).unwrap());
    let at = SystemTime::UNIX_EPOCH + Duration::new(1, 1);
    let expected = entry(&series, 1, units(7), at);
    let encoded = expected.encode();
    let valid = FilesGenerationRecord::decode_from_slice(&encoded).unwrap();
    // One second, one nanosecond, and an unknown varint field.
    let timestamp = buffa_types::google::protobuf::Timestamp::decode_from_slice(&[8, 1, 16, 1, 24, 1]).unwrap();
    assert_eq!(timestamp.encode_to_vec(), [8, 1, 16, 1, 24, 1]);
    registry
        .store
        .context
        .publish(subject.clone(), encoded)
        .await
        .unwrap()
        .await
        .unwrap();
    assert_eq!(registry.current(&series).await.unwrap(), expected);
    for record in [
        FilesGenerationRecord {
            created_at: timestamp.clone().into(),
            ..valid.clone()
        },
        FilesGenerationRecord {
            last_reserved_at: timestamp.into(),
            ..valid
        },
    ] {
        registry
            .store
            .context
            .publish(subject.clone(), record.encode_to_vec().into())
            .await
            .unwrap()
            .await
            .unwrap();
        assert!(matches!(
            registry.current(&series).await,
            Err(FilesGenerationError::Corrupt)
        ));
    }
}

#[tokio::test]
async fn native_registry_rechecks_durability_before_charging() {
    let (_server, registry) = registry().await;
    let series = series();
    assert!(matches!(
        FilesGenerationRegistry::bind(registry.store.context.clone()).await,
        Err(FilesGenerationError::Configuration)
    ));
    registry.initialize(&series, &CUSTODY).await.unwrap();
    let mut config = stream_config();
    config.max_age = Duration::from_secs(3600);
    registry.store.context.update_stream(config).await.unwrap();
    assert!(matches!(
        registry.reserve(&series, units(1), &CUSTODY).await,
        Err(FilesGenerationError::Configuration)
    ));
    let (_, generation) = registry
        .read(&series, &files_key(&series).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(generation.reserved(), SealingUnits::ZERO);
}

#[test]
fn durable_profile_rejects_async_persistence_and_destructive_modes() {
    let scope = NativeKvScope::new(NatsToken::new(SEALING_DATA_KEYS_BUCKET).unwrap()).unwrap();
    let durable = Config {
        num_replicas: 3,
        ..stream_config()
    };
    assert!(profile::is_durable(&durable, &scope, 3));
    for unsafe_config in [
        Config {
            persist_mode: Some(PersistenceMode::Async),
            ..durable.clone()
        },
        Config {
            storage: StorageType::Memory,
            ..durable.clone()
        },
        Config {
            max_messages: 3,
            ..durable.clone()
        },
        Config {
            max_messages_per_subject: 2,
            ..durable.clone()
        },
        Config {
            allow_rollup: true,
            ..durable.clone()
        },
        Config {
            deny_delete: false,
            ..durable.clone()
        },
        Config {
            deny_purge: false,
            ..durable.clone()
        },
        Config {
            allow_message_ttl: true,
            ..durable
        },
    ] {
        assert!(!profile::is_durable(&unsafe_config, &scope, 3));
    }
}

#[test]
fn durable_profile_requires_room_for_the_largest_generation_record() {
    let scope = NativeKvScope::new(NatsToken::new(SEALING_DATA_KEYS_BUCKET).unwrap()).unwrap();
    let durable = Config {
        num_replicas: 3,
        ..stream_config()
    };
    let record_limit = i32::try_from(RECORD_LIMIT.get()).unwrap();

    assert!(profile::is_durable(&durable, &scope, 3));
    for max_message_size in [-1, record_limit] {
        assert!(profile::is_durable(
            &Config {
                max_message_size,
                ..durable.clone()
            },
            &scope,
            3
        ));
    }
    for max_message_size in [1, 1024, record_limit - 1] {
        assert!(!profile::is_durable(
            &Config {
                max_message_size,
                ..durable.clone()
            },
            &scope,
            3
        ));
    }
}

impl SessionGenerationCustody for Custody {
    type Error = io::Error;

    async fn prepare(&self, key_ref: &DataKeyRef) -> Result<ShareWraps, Self::Error> {
        FilesGenerationCustody::prepare(self, key_ref).await
    }

    async fn verify(&self, key_ref: &DataKeyRef, stored: &ShareWraps) -> Result<(), Self::Error> {
        FilesGenerationCustody::verify(self, key_ref, stored).await
    }
}

#[tokio::test]
async fn native_files_and_session_registries_reject_each_others_series() {
    let server = JetStreamTestServer::start().await;
    let context = server.jetstream().await;
    context.create_stream(stream_config()).await.unwrap();
    let files = FilesGenerationRegistry::bind_with_replicas(context.clone(), 1)
        .await
        .unwrap();
    let sessions = SessionGenerationRegistry::bind_with_replicas(context, 1).await.unwrap();
    let files_series = series();
    let session_series = format!("{}.SESSION_EVENTS", files_series.tenant()).parse().unwrap();
    let wrong_session = format!("{}.OTHER_EVENTS", files_series.tenant()).parse().unwrap();

    assert!(matches!(
        files.initialize(&session_series, &CUSTODY).await,
        Err(FilesGenerationError::Series)
    ));
    assert!(matches!(
        sessions.initialize(&files_series, &CUSTODY).await,
        Err(SessionGenerationError::Series)
    ));
    assert!(matches!(
        sessions.initialize(&wrong_session, &CUSTODY).await,
        Err(SessionGenerationError::Series)
    ));

    files.initialize(&files_series, &CUSTODY).await.unwrap();
    sessions.initialize(&session_series, &CUSTODY).await.unwrap();
    assert!(matches!(
        files.reserve(&session_series, units(1), &CUSTODY).await,
        Err(FilesGenerationError::Series)
    ));
    assert!(matches!(
        sessions.reserve(&files_series, units(1), &CUSTODY).await,
        Err(SessionGenerationError::Series)
    ));
    assert_eq!(
        files.current(&files_series).await.unwrap().reserved(),
        SealingUnits::ZERO
    );
    assert_eq!(
        sessions.current(&session_series).await.unwrap().reserved(),
        SealingUnits::ZERO
    );
}
