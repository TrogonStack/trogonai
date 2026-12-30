use async_nats::jetstream::{kv, stream::StorageType};
use buffa::{EnumValue, Message as _};
use tokio_util::sync::CancellationToken;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sealing::SeriesId;
use trogonai_proto::sealing::v1::{SealingKeyInvalidation, SealingKeyInvalidationReason};

use super::{
    JournalInvalidationDenied, JournalInvalidationHealth, JournalInvalidationPublisher,
    JournalInvalidationPublisherError, JournalInvalidationWatch, JournalInvalidationWatchError,
};
use crate::journal_generation::JournalStore;
use crate::session_invalidation::{
    HISTORY, MAX_AGE, ProtectedInvalidationPublisher, SEALING_KEY_INVALIDATIONS_BUCKET, SessionInvalidationWatch,
};

fn tenant() -> String {
    nkeys::KeyPair::new_account().public_key()
}

fn journal_series(journal: JournalStore) -> SeriesId {
    format!("{}.{}", tenant(), journal.as_str()).parse().unwrap()
}

fn session_series() -> SeriesId {
    format!("{}.SESSION_EVENTS", tenant()).parse().unwrap()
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

async fn wait_ready(
    states: &mut super::JournalInvalidationReceiver,
) -> Result<super::JournalInvalidationReady, JournalInvalidationDenied> {
    loop {
        if let Ok(ready) = states.require_ready() {
            return Ok(ready);
        }
        states.changed().await?;
    }
}

#[tokio::test]
async fn watch_rejects_sibling_journal_series() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let sibling = journal_series(JournalStore::SenderRecoveries);

    assert!(matches!(
        JournalInvalidationWatch::bind_with_replicas(js, JournalStore::PrimaryCompletions, sibling, 1).await,
        Err(JournalInvalidationWatchError::Series)
    ));
}

#[tokio::test]
async fn watch_rejects_wrong_store_and_session_series() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;

    let recoveries = journal_series(JournalStore::SenderRecoveries);
    assert!(matches!(
        JournalInvalidationWatch::bind_with_replicas(js.clone(), JournalStore::PrimaryCompletions, recoveries, 1).await,
        Err(JournalInvalidationWatchError::Series)
    ));

    assert!(matches!(
        JournalInvalidationWatch::bind_with_replicas(js.clone(), JournalStore::PrimaryCompletions, session_series(), 1)
            .await,
        Err(JournalInvalidationWatchError::Series)
    ));

    let bad: SeriesId = format!(
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA2.{}",
        JournalStore::PrimaryCompletions.as_str()
    )
    .parse()
    .unwrap();
    assert!(matches!(
        JournalInvalidationWatch::bind_with_replicas(js, JournalStore::PrimaryCompletions, bad, 1).await,
        Err(JournalInvalidationWatchError::Series)
    ));
}

#[tokio::test]
async fn session_constructors_still_reject_journal_series() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let primary = journal_series(JournalStore::PrimaryCompletions);

    assert!(matches!(
        SessionInvalidationWatch::bind_with_replicas(js.clone(), primary.clone(), 1).await,
        Err(crate::session_invalidation::SessionInvalidationWatchError::Series)
    ));

    let publisher = ProtectedInvalidationPublisher::bind_with_replicas(js, 1).await.unwrap();
    assert!(matches!(
        publisher.publish_key_use_denied(&primary).await,
        Err(crate::session_invalidation::ProtectedInvalidationError::Series)
    ));
}

#[tokio::test]
async fn publisher_rejects_sibling_session_and_wrong_store() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let publisher = JournalInvalidationPublisher::bind_with_replicas(js.clone(), JournalStore::PrimaryCompletions, 1)
        .await
        .unwrap();

    let sibling = journal_series(JournalStore::SenderRecoveries);
    assert!(matches!(
        publisher.publish_key_use_denied(&sibling).await,
        Err(JournalInvalidationPublisherError::Series)
    ));
    assert!(matches!(
        publisher.publish_key_use_denied(&session_series()).await,
        Err(JournalInvalidationPublisherError::Series)
    ));

    let store = js.get_key_value(SEALING_KEY_INVALIDATIONS_BUCKET).await.unwrap();
    assert!(store.get(sibling.to_string()).await.unwrap().is_none());
    assert!(store.get(session_series().to_string()).await.unwrap().is_none());
}

#[tokio::test]
async fn jetstream_publish_and_watch_drive_typed_state_for_pinned_journal() {
    let server = JetStreamTestServer::start().await;
    let js = provision(&server).await;
    let journal = JournalStore::SenderRecoveries;
    let series = journal_series(journal);

    let publisher = JournalInvalidationPublisher::bind_with_replicas(js.clone(), journal, 1)
        .await
        .unwrap();
    assert_eq!(publisher.journal(), journal);

    let watch = JournalInvalidationWatch::bind_with_replicas(js.clone(), journal, series.clone(), 1)
        .await
        .unwrap();
    assert_eq!(watch.journal(), journal);
    assert_eq!(watch.series(), &series);
    let mut states = watch.subscribe();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.child_token();
        async move { watch.run(shutdown).await }
    });

    let ready = wait_ready(&mut states).await.unwrap();
    assert_eq!(ready.boundary(), 0);
    assert_eq!(ready.applied(), 0);
    assert_eq!(ready.health_generation(), 0);

    let revision = publisher.publish_key_use_denied(&series).await.unwrap();
    assert!(revision >= 1);

    loop {
        let state = states.borrow_and_update().unwrap();
        if state.applied() >= revision {
            assert!(matches!(state.health(), JournalInvalidationHealth::Ready));
            assert_eq!(state.require_ready().unwrap().advertised_revision(), revision);
            break;
        }
        states.changed().await.unwrap();
    }

    let store = js.get_key_value(SEALING_KEY_INVALIDATIONS_BUCKET).await.unwrap();
    let entry = store.entry(series.to_string()).await.unwrap().expect("entry");
    assert_eq!(entry.revision, revision);
    let decoded = SealingKeyInvalidation::decode_from_slice(&entry.value).unwrap();
    assert_eq!(
        decoded.reason,
        EnumValue::from(SealingKeyInvalidationReason::KeyUseDenied)
    );

    let holder = states.holder().unwrap();
    assert_eq!(
        trogon_sealing::InvalidationWatermark::applied_revision(&holder, &series),
        Some(revision)
    );
    assert_eq!(
        trogon_sealing::InvalidationWatermark::applied_revision(
            &holder,
            &journal_series(JournalStore::PrimaryCompletions)
        ),
        None
    );

    shutdown.cancel();
    task.await.unwrap().unwrap();
    assert_eq!(
        states.state().unwrap_err(),
        JournalInvalidationDenied::Unhealthy(super::JournalInvalidationUnhealthy::WatchLost)
    );
}
