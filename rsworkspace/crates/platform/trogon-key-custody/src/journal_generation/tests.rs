use std::{
    io,
    time::{Duration, SystemTime},
};

use async_nats::jetstream::stream::{Config, DiscardPolicy, StorageType};
use buffa::Message as _;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sealing::{Generation, KekRef, ShareWrap, WrappedDek, WrappingAlgorithm};
use trogonai_proto::sealing::v1::{JournalGenerationRecord, journal_generation_record};

use super::*;
use crate::files_generation::{FilesGenerationCustody, FilesGenerationError, FilesGenerationRegistry};
use crate::session_generation::{SessionGenerationCustody, SessionGenerationError, SessionGenerationRegistry};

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

impl SessionGenerationCustody for Custody {
    type Error = io::Error;

    async fn prepare(&self, key_ref: &DataKeyRef) -> Result<ShareWraps, Self::Error> {
        JournalGenerationCustody::prepare(self, key_ref).await
    }

    async fn verify(&self, key_ref: &DataKeyRef, stored: &ShareWraps) -> Result<(), Self::Error> {
        JournalGenerationCustody::verify(self, key_ref, stored).await
    }
}

impl FilesGenerationCustody for Custody {
    type Error = io::Error;

    async fn prepare(&self, key_ref: &DataKeyRef) -> Result<ShareWraps, Self::Error> {
        JournalGenerationCustody::prepare(self, key_ref).await
    }

    async fn verify(&self, key_ref: &DataKeyRef, stored: &ShareWraps) -> Result<(), Self::Error> {
        JournalGenerationCustody::verify(self, key_ref, stored).await
    }
}

const CUSTODY: Custody = Custody;

fn tenant() -> String {
    nkeys::KeyPair::new_account().public_key()
}

fn series(store: JournalStore) -> SeriesId {
    format!("{}.{}", tenant(), store.as_str()).parse().unwrap()
}

fn series_for(tenant: &str, store: &str) -> SeriesId {
    format!("{tenant}.{store}").parse().unwrap()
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

fn entry(series: &SeriesId, generation: u32, reserved: SealingUnits, at: SystemTime) -> JournalGeneration {
    JournalGeneration::new(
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

async fn registry(journal: JournalStore) -> (JetStreamTestServer, JournalGenerationRegistry) {
    let server = JetStreamTestServer::start().await;
    let context = server.jetstream().await;
    context.create_stream(stream_config()).await.unwrap();
    let registry = JournalGenerationRegistry::bind_with_replicas(context, journal, 1)
        .await
        .unwrap();
    (server, registry)
}

#[test]
fn wire_preserves_wrap_order_and_rejects_malformed_history() {
    let series = series(JournalStore::PrimaryCompletions);
    let generation = entry(&series, 7, units(17), SystemTime::now());
    let encoded = generation.encode();
    assert_eq!(JournalGeneration::decode(&series, &encoded).unwrap(), generation);

    let other = series_for(
        "ABBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
        PROVIDER_PRIMARY_COMPLETIONS_STREAM,
    );
    assert!(matches!(
        JournalGeneration::decode(&other, &encoded),
        Err(JournalGenerationError::Corrupt)
    ));

    let wire = JournalGenerationRecord::decode_from_slice(&encoded).unwrap();
    for malformed in [
        JournalGenerationRecord {
            reserved_units: SealingUnits::GENERATION_CAP.get() + 1,
            ..wire.clone()
        },
        JournalGenerationRecord {
            sealing_state: journal_generation_record::SealingState::Unspecified.into(),
            ..wire.clone()
        },
        JournalGenerationRecord {
            cutover: journal_generation_record::Cutover::Unspecified.into(),
            ..wire.clone()
        },
        JournalGenerationRecord {
            wrapped_deks: vec![wire.wrapped_deks[0].clone(); 2],
            ..wire.clone()
        },
        JournalGenerationRecord {
            last_reserved_at: buffa_types::google::protobuf::Timestamp::default().into(),
            ..wire
        },
    ] {
        assert!(matches!(
            JournalGeneration::decode(&series, &malformed.encode_to_vec()),
            Err(JournalGenerationError::Corrupt)
        ));
    }

    let mut extra_field = encoded.to_vec();
    extra_field.extend_from_slice(&[0x40, 0x01]);
    assert!(matches!(
        JournalGeneration::decode(&series, &extra_field),
        Err(JournalGenerationError::Corrupt)
    ));
}

#[test]
fn generation_does_not_reuse_numbers_or_accept_a_backwards_clock() {
    let now = SystemTime::now();
    let mut current = entry(
        &series(JournalStore::SenderRecoveries),
        u32::MAX,
        SealingUnits::GENERATION_CAP,
        now,
    );
    assert!(matches!(
        current.successor(),
        Err(JournalGenerationError::GenerationExhausted)
    ));
    assert!(matches!(
        current.try_reserve(units(1), now - Duration::from_secs(1)),
        Err(JournalGenerationError::Clock)
    ));
    assert_eq!(current.reserved(), SealingUnits::GENERATION_CAP);
}

#[tokio::test]
async fn bound_registry_rejects_any_other_series() {
    let (_server, registry) = registry(JournalStore::PrimaryCompletions).await;
    let tenant = tenant();
    let allowed = series_for(&tenant, PROVIDER_PRIMARY_COMPLETIONS_STREAM);
    let sibling = series_for(&tenant, PROVIDER_SENDER_RECOVERIES_STREAM);
    let session = series_for(&tenant, "SESSION_EVENTS");
    let files = series_for(&tenant, "OBJ_files");
    let other = series_for(&tenant, "OTHER_EVENTS");
    let bad_checksum = series_for(&("A".repeat(55) + "B"), PROVIDER_PRIMARY_COMPLETIONS_STREAM);

    for refused in [&sibling, &session, &files, &other, &bad_checksum] {
        assert!(
            matches!(
                registry.initialize(refused, &CUSTODY).await,
                Err(JournalGenerationError::Series)
            ),
            "expected Series refusal for {refused}"
        );
        assert!(matches!(
            registry.reserve(refused, units(1), &CUSTODY).await,
            Err(JournalGenerationError::Series)
        ));
        assert!(matches!(
            registry.current(refused).await,
            Err(JournalGenerationError::Series)
        ));
    }

    assert!(matches!(
        SessionGenerationRegistry::bind_with_replicas(registry.store.context.clone(), 1)
            .await
            .unwrap()
            .initialize(&allowed, &CUSTODY)
            .await,
        Err(SessionGenerationError::Series)
    ));
    assert!(matches!(
        FilesGenerationRegistry::bind_with_replicas(registry.store.context.clone(), 1)
            .await
            .unwrap()
            .initialize(&allowed, &CUSTODY)
            .await,
        Err(FilesGenerationError::Series)
    ));

    registry.initialize(&allowed, &CUSTODY).await.unwrap();
    for amount in [0, 2, 4096] {
        assert!(matches!(
            registry.reserve(&allowed, units(amount), &CUSTODY).await,
            Err(JournalGenerationError::Units)
        ));
    }
    assert_eq!(registry.current(&allowed).await.unwrap().reserved(), SealingUnits::ZERO);
    let reservation = registry.reserve(&allowed, units(1), &CUSTODY).await.unwrap();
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
    assert_eq!(registry.current(&allowed).await.unwrap().reserved(), units(1));
}

#[tokio::test]
async fn cross_store_debit_is_refused_for_sibling_and_foreign_registries() {
    let server = JetStreamTestServer::start().await;
    let context = server.jetstream().await;
    context.create_stream(stream_config()).await.unwrap();
    let primary = JournalGenerationRegistry::bind_with_replicas(context.clone(), JournalStore::PrimaryCompletions, 1)
        .await
        .unwrap();
    let recoveries = JournalGenerationRegistry::bind_with_replicas(context.clone(), JournalStore::SenderRecoveries, 1)
        .await
        .unwrap();
    let tenant = tenant();
    let primary_series = series_for(&tenant, PROVIDER_PRIMARY_COMPLETIONS_STREAM);
    let recovery_series = series_for(&tenant, PROVIDER_SENDER_RECOVERIES_STREAM);

    primary.initialize(&primary_series, &CUSTODY).await.unwrap();
    recoveries.initialize(&recovery_series, &CUSTODY).await.unwrap();

    assert!(matches!(
        primary.initialize(&recovery_series, &CUSTODY).await,
        Err(JournalGenerationError::Series)
    ));
    assert!(matches!(
        recoveries.initialize(&primary_series, &CUSTODY).await,
        Err(JournalGenerationError::Series)
    ));
    assert!(matches!(
        primary.reserve(&recovery_series, units(1), &CUSTODY).await,
        Err(JournalGenerationError::Series)
    ));
    assert!(matches!(
        recoveries.reserve(&primary_series, units(1), &CUSTODY).await,
        Err(JournalGenerationError::Series)
    ));
    assert!(matches!(
        primary.current(&recovery_series).await,
        Err(JournalGenerationError::Series)
    ));
    assert!(matches!(
        recoveries.current(&primary_series).await,
        Err(JournalGenerationError::Series)
    ));

    let session = series_for(&tenant, "SESSION_EVENTS");
    SessionGenerationRegistry::bind_with_replicas(context.clone(), 1)
        .await
        .unwrap()
        .initialize(&session, &CUSTODY)
        .await
        .unwrap();
    assert!(matches!(
        primary.reserve(&session, units(1), &CUSTODY).await,
        Err(JournalGenerationError::Series)
    ));
    assert!(matches!(
        recoveries.reserve(&session, units(1), &CUSTODY).await,
        Err(JournalGenerationError::Series)
    ));

    assert_eq!(primary.journal(), JournalStore::PrimaryCompletions);
    assert_eq!(recoveries.journal(), JournalStore::SenderRecoveries);
    assert_eq!(
        primary
            .reserve(&primary_series, units(1), &CUSTODY)
            .await
            .unwrap()
            .units(),
        units(1)
    );
    assert_eq!(
        recoveries
            .reserve(&recovery_series, units(1), &CUSTODY)
            .await
            .unwrap()
            .units(),
        units(1)
    );
}

#[tokio::test]
async fn native_journal_rotation_commits_age_rotation() {
    let (_server, registry) = registry(JournalStore::SenderRecoveries).await;
    let series = series(JournalStore::SenderRecoveries);
    let old = entry(
        &series,
        1,
        units(25),
        SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60),
    );
    let initial_revision = registry
        .commit(&journal_key(&series, JournalStore::SenderRecoveries).unwrap(), 0, &old)
        .await
        .unwrap();
    let reservation = registry.reserve(&series, units(1), &CUSTODY).await.unwrap();
    assert_eq!(reservation.revision().get(), initial_revision.get() + 1);
    assert_eq!(reservation.generation().key_ref().generation().get(), 2);
    assert_eq!(reservation.generation().wraps(), &wraps(2));
    assert_eq!(reservation.generation().reserved(), units(1));
}

#[test]
fn registry_refuses_a_wrap_that_cannot_fit_a_lease() {
    let series = series(JournalStore::PrimaryCompletions);
    let encoded = entry(&series, 1, units(1), SystemTime::now()).encode();
    let mut wire = JournalGenerationRecord::decode_from_slice(&encoded).unwrap();
    wire.wrapped_deks[0].wrapped_dek = vec![1; 65_537];
    assert!(matches!(
        JournalGeneration::decode(&series, &wire.encode_to_vec()),
        Err(JournalGenerationError::Corrupt)
    ));
}
