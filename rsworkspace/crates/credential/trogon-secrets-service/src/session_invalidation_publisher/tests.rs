use std::time::Duration;

use async_nats::jetstream::kv;
use async_nats::jetstream::stream::StorageType;
use buffa::{EnumValue, Message as _};
use trogon_key_custody::SEALING_KEY_INVALIDATIONS_BUCKET;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sealing::SeriesId;
use trogonai_proto::sealing::v1::{SealingKeyInvalidation, SealingKeyInvalidationReason};

use super::{SessionInvalidationPublish, SessionInvalidationPublishError, SessionInvalidationPublisher};

fn series() -> SeriesId {
    format!("{}.SESSION_EVENTS", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap()
}

async fn provision(server: &JetStreamTestServer) -> async_nats::jetstream::Context {
    let js = server.jetstream().await;
    js.create_key_value(kv::Config {
        bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
        history: 1,
        max_age: Duration::from_secs(3600),
        storage: StorageType::File,
        num_replicas: 1,
        ..Default::default()
    })
    .await
    .unwrap();
    js
}

#[tokio::test]
async fn bind_refuses_a_missing_bucket() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    assert!(matches!(
        SessionInvalidationPublisher::bind_with_replicas(js, 1).await,
        Err(SessionInvalidationPublishError::Bucket(_) | SessionInvalidationPublishError::Stream(_))
    ));
}

#[tokio::test]
async fn publish_writes_acknowledged_key_use_denied_for_exact_series() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = SessionInvalidationPublisher::bind_with_replicas(js.clone(), 1)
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
    let publisher = SessionInvalidationPublisher::bind_with_replicas(js.clone(), 1)
        .await
        .unwrap();
    let files: SeriesId = format!("{}.OBJ_files", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap();

    assert!(matches!(
        publisher.publish_key_use_denied(&files).await,
        Err(SessionInvalidationPublishError::Series)
    ));
    let store = js.get_key_value(SEALING_KEY_INVALIDATIONS_BUCKET).await.unwrap();
    assert!(store.get(files.to_string()).await.unwrap().is_none());
}

#[tokio::test]
async fn publish_failure_is_not_silent_success() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = SessionInvalidationPublisher::bind_with_replicas(js, 1).await.unwrap();
    drop(server);

    assert!(publisher.publish_key_use_denied(&series()).await.is_err());
}

#[tokio::test]
async fn publish_fails_closed_after_profile_weakening() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = SessionInvalidationPublisher::bind_with_replicas(js.clone(), 1)
        .await
        .unwrap();

    let mut config = js
        .get_stream(format!("KV_{SEALING_KEY_INVALIDATIONS_BUCKET}"))
        .await
        .unwrap()
        .cached_info()
        .config
        .clone();
    config.max_messages_per_subject = 2;
    js.update_stream(config).await.unwrap();

    assert!(matches!(
        publisher.publish_key_use_denied(&series()).await,
        Err(SessionInvalidationPublishError::Configuration)
    ));
}

#[tokio::test]
async fn publish_fails_closed_after_stream_replacement() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = SessionInvalidationPublisher::bind_with_replicas(js.clone(), 1)
        .await
        .unwrap();

    js.delete_key_value(SEALING_KEY_INVALIDATIONS_BUCKET).await.unwrap();
    js.create_key_value(kv::Config {
        bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
        history: 1,
        max_age: Duration::from_secs(3600),
        storage: StorageType::File,
        num_replicas: 1,
        ..Default::default()
    })
    .await
    .unwrap();

    assert!(matches!(
        publisher.publish_key_use_denied(&series()).await,
        Err(SessionInvalidationPublishError::StreamChanged
            | SessionInvalidationPublishError::Bucket(_)
            | SessionInvalidationPublishError::Stream(_)
            | SessionInvalidationPublishError::Write(_))
    ));
}
