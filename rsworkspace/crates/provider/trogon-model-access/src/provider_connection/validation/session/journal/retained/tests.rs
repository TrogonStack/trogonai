use std::num::NonZeroU64;

use async_nats::jetstream;
use nkeys::{KeyPair, KeyPairType};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sealing::{
    EventType, Generation, KekRef, NatsMessageId, Sealer, SealingAlgorithm, SealingContext, SeriesId, Share, ShareWrap,
    ShareWraps, StoreName, StoredSubject, StreamName, TenantId, WrappedDek, WrappingAlgorithm, derive_keys,
};
use trogon_secrets_client::TenantAccount;
use uuid::Uuid;

use super::{
    OldestRetainedJournalGenerationError, OldestRetainedJournalGenerationReader, oldest_retained_journal_generation,
    primary_completion_series, sender_recovery_series,
};
use crate::provider_connection::validation::session::{
    PRIMARY_COMPLETIONS_STREAM, SENDER_RECOVERY_STREAM, primary_completion_subjects, sender_recovery_subjects,
};

const PLATFORM_KEY: &str = "platform-key";
const KIND: &str = "trogonai.model_access.v1.SenderRecoveryRecord";

async fn server() -> JetStreamTestServer {
    JetStreamTestServer::start_with_atomic_batches().await
}

fn tenant() -> TenantAccount {
    let key = KeyPair::new_account();
    assert_eq!(key.key_pair_type(), KeyPairType::Account);
    TenantAccount::parse(&key.public_key()).unwrap()
}

fn stream_config(name: &str, subjects: Vec<String>) -> jetstream::stream::Config {
    jetstream::stream::Config {
        name: name.into(),
        subjects,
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

fn seal_envelope(tenant: &TenantAccount, stream: &str, generation: u32, wrap_marker: u8, subject: &str) -> Vec<u8> {
    let series = SeriesId::new(
        TenantId::new(tenant.as_str()).unwrap(),
        StoreName::from(StreamName::new(stream).unwrap()),
    );
    let generation = Generation::new(generation).unwrap();
    let wraps = ShareWraps::new(vec![ShareWrap::new(
        KekRef::new(PLATFORM_KEY).unwrap(),
        WrappingAlgorithm::EnvelopeWrappingV1,
        WrappedDek::new(vec![wrap_marker; 8]).unwrap(),
    )])
    .unwrap();
    let (data_key, _) = derive_keys(
        &[Share::new([wrap_marker; 32])],
        SealingAlgorithm::Aes256GcmHkdfSha256,
        &series,
        generation,
    )
    .unwrap();
    let kind = if stream == PRIMARY_COMPLETIONS_STREAM {
        <trogon_session_store::wire::CompleteAssistantMessage as buffa::MessageName>::FULL_NAME
    } else {
        KIND
    };
    let context = SealingContext::stream_event(
        TenantId::new(tenant.as_str()).unwrap(),
        StreamName::new(stream).unwrap(),
        StoredSubject::new(subject).unwrap(),
        NatsMessageId::new(Uuid::new_v4().to_string()).unwrap(),
        EventType::new(kind).unwrap(),
    );
    let sealed = Sealer::new(data_key, wraps)
        .seal_envelope(&context, b"journal-plaintext-must-not-leak")
        .unwrap()
        .encode();
    assert!(
        !sealed
            .windows(b"journal-plaintext-must-not-leak".len())
            .any(|window| window == b"journal-plaintext-must-not-leak")
    );
    sealed
}

async fn publish(js: &jetstream::Context, subject: &str, payload: Vec<u8>) {
    js.publish(subject.to_owned(), payload.into())
        .await
        .unwrap()
        .await
        .unwrap();
}

#[tokio::test]
async fn yields_the_lowest_retained_generation_across_out_of_order_appends() {
    let server = server().await;
    let js = server.jetstream().await;
    let authorized = tenant();
    let foreign = tenant();
    js.create_stream(stream_config(
        PRIMARY_COMPLETIONS_STREAM,
        vec![
            primary_completion_subjects(&authorized),
            primary_completion_subjects(&foreign),
        ],
    ))
    .await
    .unwrap();

    let newer_subject = format!(
        "{authorized}.model_access.v1.primary_completion.aaaa.{}",
        Uuid::new_v4()
    );
    let foreign_subject = format!("{foreign}.model_access.v1.primary_completion.bbbb.{}", Uuid::new_v4());
    let older_subject = format!(
        "{authorized}.model_access.v1.primary_completion.cccc.{}",
        Uuid::new_v4()
    );
    publish(
        &js,
        &newer_subject,
        seal_envelope(&authorized, PRIMARY_COMPLETIONS_STREAM, 2, 4, &newer_subject),
    )
    .await;
    publish(
        &js,
        &foreign_subject,
        seal_envelope(&foreign, PRIMARY_COMPLETIONS_STREAM, 1, 9, &foreign_subject),
    )
    .await;
    publish(
        &js,
        &older_subject,
        seal_envelope(&authorized, PRIMARY_COMPLETIONS_STREAM, 1, 3, &older_subject),
    )
    .await;

    let series = primary_completion_series(&authorized).unwrap();
    let reader = OldestRetainedJournalGenerationReader::primary_completions(js.clone(), authorized.clone())
        .await
        .unwrap();
    assert_eq!(reader.series(), &series);
    assert_eq!(reader.tenant(), &authorized);
    assert_eq!(reader.stream_name(), PRIMARY_COMPLETIONS_STREAM);

    let oldest = reader.oldest_retained().await.unwrap().expect("retained generation");
    assert_eq!(oldest.generation().get(), 1);
    assert_eq!(oldest.key_ref().series_id(), &series);
    assert_eq!(oldest.wraps().as_slice()[0].wrapped_dek().as_bytes(), &[3; 8]);
    let debug = format!("{oldest:?}");
    assert!(debug.contains("OldestRetainedJournalGeneration"));
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains("data_key"));
    assert!(!debug.to_lowercase().contains("plaintext"));
    assert!(!debug.contains(PLATFORM_KEY));
    assert!(!debug.contains("WrappedDek"));
    assert!(!debug.contains("[3, 3, 3, 3, 3, 3, 3, 3]"));

    let oneshot = oldest_retained_journal_generation(js, series).await.unwrap().unwrap();
    assert_eq!(oneshot.generation().get(), 1);
}

#[tokio::test]
async fn empty_streams_and_foreign_only_history_yield_absence() {
    let server = server().await;
    let js = server.jetstream().await;
    let authorized = tenant();
    let foreign = tenant();
    js.create_stream(stream_config(
        SENDER_RECOVERY_STREAM,
        vec![
            sender_recovery_subjects(&authorized),
            sender_recovery_subjects(&foreign),
        ],
    ))
    .await
    .unwrap();

    let reader = OldestRetainedJournalGenerationReader::sender_recoveries(js.clone(), authorized.clone())
        .await
        .unwrap();
    assert!(reader.oldest_retained().await.unwrap().is_none());

    let subject = format!("{foreign}.model_access.v1.sender_recovery.dead.beef");
    publish(
        &js,
        &subject,
        seal_envelope(&foreign, SENDER_RECOVERY_STREAM, 1, 1, &subject),
    )
    .await;
    assert!(reader.oldest_retained().await.unwrap().is_none());
}

#[tokio::test]
async fn refuses_unauthenticated_series_and_missing_streams() {
    let server = server().await;
    let js = server.jetstream().await;
    let account = tenant();
    js.create_stream(stream_config(
        PRIMARY_COMPLETIONS_STREAM,
        vec![primary_completion_subjects(&account)],
    ))
    .await
    .unwrap();

    let files: SeriesId = format!("{}.OBJ_files", account).parse().unwrap();
    assert!(matches!(
        OldestRetainedJournalGenerationReader::open(js.clone(), files).await,
        Err(OldestRetainedJournalGenerationError::Series)
    ));

    let session: SeriesId = format!("{account}.SESSION_EVENTS").parse().unwrap();
    assert!(matches!(
        OldestRetainedJournalGenerationReader::open(js.clone(), session).await,
        Err(OldestRetainedJournalGenerationError::Series)
    ));

    let sibling = sender_recovery_series(&account).unwrap();
    assert!(matches!(
        OldestRetainedJournalGenerationReader::open(js, sibling).await,
        Err(OldestRetainedJournalGenerationError::OpenStream(_)) | Err(OldestRetainedJournalGenerationError::Profile)
    ));
}

#[tokio::test]
async fn fails_closed_for_malformed_conflicts_bounds_and_replacement() {
    let server = server().await;
    let js = server.jetstream().await;
    let authorized = tenant();
    js.create_stream(stream_config(
        PRIMARY_COMPLETIONS_STREAM,
        vec![primary_completion_subjects(&authorized)],
    ))
    .await
    .unwrap();

    publish(
        &js,
        &format!(
            "{authorized}.model_access.v1.primary_completion.broken.{}",
            Uuid::new_v4()
        ),
        b"not-a-sealed-envelope".to_vec(),
    )
    .await;
    let reader = OldestRetainedJournalGenerationReader::primary_completions(js.clone(), authorized.clone())
        .await
        .unwrap();
    assert!(matches!(
        reader.oldest_retained().await,
        Err(OldestRetainedJournalGenerationError::MalformedEnvelope)
    ));

    js.delete_stream(PRIMARY_COMPLETIONS_STREAM).await.unwrap();
    js.create_stream(stream_config(
        PRIMARY_COMPLETIONS_STREAM,
        vec![primary_completion_subjects(&authorized)],
    ))
    .await
    .unwrap();
    let subject_a = format!("{authorized}.model_access.v1.primary_completion.conflict.a");
    let subject_b = format!("{authorized}.model_access.v1.primary_completion.conflict.b");
    publish(
        &js,
        &subject_a,
        seal_envelope(&authorized, PRIMARY_COMPLETIONS_STREAM, 1, 3, &subject_a),
    )
    .await;
    publish(
        &js,
        &subject_b,
        seal_envelope(&authorized, PRIMARY_COMPLETIONS_STREAM, 1, 5, &subject_b),
    )
    .await;
    let against_conflict = OldestRetainedJournalGenerationReader::primary_completions(js.clone(), authorized.clone())
        .await
        .unwrap();
    assert!(matches!(
        against_conflict.oldest_retained().await,
        Err(OldestRetainedJournalGenerationError::ConflictingWraps)
    ));

    js.delete_stream(PRIMARY_COMPLETIONS_STREAM).await.unwrap();
    js.create_stream(stream_config(
        PRIMARY_COMPLETIONS_STREAM,
        vec![primary_completion_subjects(&authorized)],
    ))
    .await
    .unwrap();
    for label in ["a", "b", "c"] {
        let subject = format!("{authorized}.model_access.v1.primary_completion.bound.{label}");
        publish(
            &js,
            &subject,
            seal_envelope(&authorized, PRIMARY_COMPLETIONS_STREAM, 2, 1, &subject),
        )
        .await;
    }
    let bounded = OldestRetainedJournalGenerationReader::open_with_limit(
        js.clone(),
        primary_completion_series(&authorized).unwrap(),
        NonZeroU64::new(2).unwrap(),
    )
    .await
    .unwrap();
    assert!(matches!(
        bounded.oldest_retained().await,
        Err(OldestRetainedJournalGenerationError::IncompleteHistory)
    ));

    let pinned = OldestRetainedJournalGenerationReader::primary_completions(js.clone(), authorized)
        .await
        .unwrap();
    js.delete_stream(PRIMARY_COMPLETIONS_STREAM).await.unwrap();
    js.create_stream(stream_config(
        PRIMARY_COMPLETIONS_STREAM,
        vec![primary_completion_subjects(&tenant())],
    ))
    .await
    .unwrap();
    assert!(matches!(
        pinned.oldest_retained().await,
        Err(OldestRetainedJournalGenerationError::StreamChanged)
            | Err(OldestRetainedJournalGenerationError::Inspect(_))
            | Err(OldestRetainedJournalGenerationError::Profile)
            | Err(OldestRetainedJournalGenerationError::Read(_))
    ));
}

#[tokio::test]
async fn refuses_a_sibling_or_foreign_envelope_on_a_local_subject() {
    let server = server().await;
    let js = server.jetstream().await;
    let local = tenant();
    let foreign = tenant();
    let subject = format!("{local}.model_access.v1.primary_completion.wrong.route");
    for (account, store) in [(&local, SENDER_RECOVERY_STREAM), (&foreign, PRIMARY_COMPLETIONS_STREAM)] {
        js.create_stream(stream_config(
            PRIMARY_COMPLETIONS_STREAM,
            vec![primary_completion_subjects(&local)],
        ))
        .await
        .unwrap();
        publish(&js, &subject, seal_envelope(account, store, 1, 4, &subject)).await;
        let reader = OldestRetainedJournalGenerationReader::primary_completions(js.clone(), local.clone())
            .await
            .unwrap();
        assert!(matches!(
            reader.oldest_retained().await,
            Err(OldestRetainedJournalGenerationError::MalformedEnvelope)
        ));
        js.delete_stream(PRIMARY_COMPLETIONS_STREAM).await.unwrap();
    }
}
