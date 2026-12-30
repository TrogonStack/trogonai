use async_nats::jetstream::kv;
use async_nats::jetstream::stream::StorageType;
use buffa::{EnumValue, Message as _};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sealing::SeriesId;
use trogonai_proto::sealing::v1::{SealingKeyInvalidation, SealingKeyInvalidationReason};

use super::{ProtectedInvalidationError, ProtectedInvalidationPublisher, encode_key_use_denied, series_key};
use crate::session_invalidation::constants::{
    HISTORY, MAX_AGE, SEALING_KEY_INVALIDATIONS_BUCKET, SESSION_EVENTS_STREAM,
};

fn series() -> SeriesId {
    format!("{}.SESSION_EVENTS", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap()
}

async fn provision(server: &JetStreamTestServer) -> async_nats::jetstream::Context {
    let js = server.jetstream().await;
    js.create_key_value(kv::Config {
        bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
        history: HISTORY,
        max_age: MAX_AGE,
        storage: StorageType::File,
        num_replicas: 1,
        ..Default::default()
    })
    .await
    .unwrap();
    js
}

#[test]
fn series_key_requires_trusted_session_events() {
    let files: SeriesId = format!("{}.OBJ_files", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap();
    assert!(matches!(
        series_key(&files, SESSION_EVENTS_STREAM),
        Err(ProtectedInvalidationError::Series)
    ));

    let bad: SeriesId = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA2.SESSION_EVENTS"
        .parse()
        .unwrap();
    assert!(matches!(
        series_key(&bad, SESSION_EVENTS_STREAM),
        Err(ProtectedInvalidationError::Series)
    ));

    let good = series();
    assert_eq!(series_key(&good, SESSION_EVENTS_STREAM).unwrap(), good.to_string());
}

#[test]
fn encoded_body_is_versioned_key_use_denied_without_series_or_keys() {
    let bytes = encode_key_use_denied().unwrap();
    let decoded = SealingKeyInvalidation::decode_from_slice(&bytes).unwrap();
    assert_eq!(
        decoded.reason,
        EnumValue::from(SealingKeyInvalidationReason::KeyUseDenied)
    );
    let debug = format!("{decoded:?}");
    assert!(!debug.contains("SESSION_EVENTS"));
    assert!(!debug.to_lowercase().contains("wrap"));
}

#[tokio::test]
async fn bind_refuses_a_missing_bucket() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    assert!(matches!(
        ProtectedInvalidationPublisher::bind_with_replicas(js, 1).await,
        Err(ProtectedInvalidationError::Bucket(_) | ProtectedInvalidationError::Stream(_))
    ));
}

#[tokio::test]
async fn publish_writes_acknowledged_key_use_denied_for_exact_series() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = ProtectedInvalidationPublisher::bind_with_replicas(js.clone(), 1)
        .await
        .unwrap();
    let series = series();

    let revision = publisher.publish_key_use_denied(&series).await.unwrap();
    assert!(revision >= 1);

    let store = js.get_key_value(SEALING_KEY_INVALIDATIONS_BUCKET).await.unwrap();
    let entry = store.entry(series.to_string()).await.unwrap().expect("entry");
    assert_eq!(entry.revision, revision);
    let decoded = SealingKeyInvalidation::decode_from_slice(&entry.value).unwrap();
    assert_eq!(
        decoded.reason,
        EnumValue::from(SealingKeyInvalidationReason::KeyUseDenied)
    );
}

#[tokio::test]
async fn publish_rejects_non_session_series_before_writing() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = ProtectedInvalidationPublisher::bind_with_replicas(js.clone(), 1)
        .await
        .unwrap();
    let files: SeriesId = format!("{}.OBJ_files", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap();

    assert!(matches!(
        publisher.publish_key_use_denied(&files).await,
        Err(ProtectedInvalidationError::Series)
    ));
    let store = js.get_key_value(SEALING_KEY_INVALIDATIONS_BUCKET).await.unwrap();
    assert!(store.get(files.to_string()).await.unwrap().is_none());
}

#[tokio::test]
async fn publish_failure_is_not_silent_success() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = ProtectedInvalidationPublisher::bind_with_replicas(js, 1).await.unwrap();
    drop(server);

    // Pre-put profile inspect or the put itself must fail closed; never Ok.
    assert!(publisher.publish_key_use_denied(&series()).await.is_err());
}

#[tokio::test]
async fn publish_fails_closed_after_profile_weakening() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = ProtectedInvalidationPublisher::bind_with_replicas(js.clone(), 1)
        .await
        .unwrap();

    let mut config = js
        .get_stream(format!("KV_{SEALING_KEY_INVALIDATIONS_BUCKET}"))
        .await
        .unwrap()
        .cached_info()
        .config
        .clone();
    // History > 1 leaves the protected profile; keep max_age so JetStream accepts the update.
    config.max_messages_per_subject = 2;
    js.update_stream(config).await.unwrap();

    assert!(matches!(
        publisher.publish_key_use_denied(&series()).await,
        Err(ProtectedInvalidationError::Configuration)
    ));
    let store = js.get_key_value(SEALING_KEY_INVALIDATIONS_BUCKET).await.unwrap();
    assert!(store.get(series().to_string()).await.unwrap().is_none());
}

#[tokio::test]
async fn publish_fails_closed_after_stream_replacement() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = ProtectedInvalidationPublisher::bind_with_replicas(js.clone(), 1)
        .await
        .unwrap();

    js.delete_key_value(SEALING_KEY_INVALIDATIONS_BUCKET).await.unwrap();
    js.create_key_value(kv::Config {
        bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
        history: HISTORY,
        max_age: MAX_AGE,
        storage: StorageType::File,
        num_replicas: 1,
        ..Default::default()
    })
    .await
    .unwrap();

    assert!(matches!(
        publisher.publish_key_use_denied(&series()).await,
        Err(ProtectedInvalidationError::StreamChanged
            | ProtectedInvalidationError::Bucket(_)
            | ProtectedInvalidationError::Stream(_)
            | ProtectedInvalidationError::Write(_))
    ));
}
