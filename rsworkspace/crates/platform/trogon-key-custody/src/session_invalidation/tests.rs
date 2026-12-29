use std::time::Duration;

use async_nats::jetstream::{
    kv,
    stream::{Config, DiscardPolicy, StorageType},
};
use buffa::{EnumValue, Message as _};
use futures::StreamExt as _;
use tokio_util::sync::CancellationToken;
use trogon_nats::jetstream::NativeKvScope;
use trogon_nats::{NatsToken, test_support::JetStreamTestServer};
use trogon_sealing::SeriesId;
use trogonai_proto::sealing::v1::{SealingKeyInvalidation, SealingKeyInvalidationReason};

use super::SessionInvalidationWatchError;
use super::constants::{HISTORY, MAX_AGE, SEALING_KEY_INVALIDATIONS_BUCKET};
use super::profile::is_protected;
use super::state::{
    SessionInvalidationDenied, SessionInvalidationHealth, SessionInvalidationUnhealthy, SessionInvalidationWatchState,
};
use super::watch::{ResumeProbe, SessionInvalidationWatch};

fn series() -> SeriesId {
    format!("{}.SESSION_EVENTS", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap()
}

fn other_series() -> SeriesId {
    format!("{}.SESSION_EVENTS", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap()
}

fn invalidation(reason: SealingKeyInvalidationReason) -> bytes::Bytes {
    SealingKeyInvalidation {
        reason: EnumValue::from(reason),
    }
    .encode_to_vec()
    .into()
}

async fn provision(server: &JetStreamTestServer) -> (async_nats::jetstream::Context, kv::Store) {
    let js = server.jetstream().await;
    let store = js
        .create_key_value(kv::Config {
            bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
            history: HISTORY,
            max_age: MAX_AGE,
            storage: StorageType::File,
            num_replicas: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    (js, store)
}

async fn wait_ready(
    states: &mut super::watch::SessionInvalidationReceiver,
) -> Result<super::state::SessionInvalidationReady, SessionInvalidationDenied> {
    loop {
        if let Ok(ready) = states.require_ready() {
            return Ok(ready);
        }
        states.changed().await?;
    }
}

async fn wait_unhealthy(
    states: &mut super::watch::SessionInvalidationReceiver,
) -> Result<SessionInvalidationWatchState, SessionInvalidationDenied> {
    loop {
        let state = states.borrow_and_update()?;
        if matches!(state.health(), SessionInvalidationHealth::Unhealthy(_)) {
            return Ok(state);
        }
        states.changed().await?;
    }
}

async fn drop_watch_consumers(js: &async_nats::jetstream::Context) {
    let stream = js
        .get_stream(format!("KV_{SEALING_KEY_INVALIDATIONS_BUCKET}"))
        .await
        .unwrap();
    let mut names = stream.consumer_names();
    while let Some(name) = names.next().await {
        let name = name.unwrap();
        let _ = stream.delete_consumer(&name).await;
    }
}

#[test]
fn protected_profile_matches_operator_kv_bucket() {
    let scope = NativeKvScope::new(NatsToken::new(SEALING_KEY_INVALIDATIONS_BUCKET).unwrap()).unwrap();
    let protected = Config {
        name: scope.stream().into(),
        subjects: vec![format!("$KV.{}.>", scope.bucket())],
        storage: StorageType::File,
        num_replicas: 1,
        discard: DiscardPolicy::New,
        max_messages_per_subject: HISTORY,
        max_age: MAX_AGE,
        deny_delete: true,
        deny_purge: false,
        allow_rollup: true,
        allow_direct: true,
        ..Default::default()
    };
    assert!(is_protected(&protected, &scope, 1));
    assert!(!is_protected(
        &Config {
            max_age: Duration::ZERO,
            ..protected.clone()
        },
        &scope,
        1
    ));
    assert!(!is_protected(
        &Config {
            max_messages_per_subject: 2,
            ..protected.clone()
        },
        &scope,
        1
    ));
    assert!(!is_protected(
        &Config {
            storage: StorageType::Memory,
            ..protected
        },
        &scope,
        1
    ));
}

#[test]
fn typed_state_denies_until_ready_and_signals_unhealthy() {
    let catching_up = SessionInvalidationWatchState::catching_up(10, 4, 0);
    assert_eq!(catching_up.require_ready(), Err(SessionInvalidationDenied::NotReady));
    assert_eq!(catching_up.advertised_revision(), None);

    let ready = SessionInvalidationWatchState::ready(10, 4, 0);
    let granted = ready.require_ready().unwrap();
    assert_eq!(granted.boundary(), 10);
    assert_eq!(granted.applied(), 4);
    assert_eq!(granted.health_generation(), 0);
    assert_eq!(granted.advertised_revision(), 10);

    let raised = SessionInvalidationWatchState::ready(10, 12, 1);
    assert_eq!(raised.require_ready().unwrap().advertised_revision(), 12);
    assert_eq!(raised.require_ready().unwrap().health_generation(), 1);

    let unhealthy = SessionInvalidationWatchState::unhealthy(SessionInvalidationUnhealthy::WatchLost, 10, 4, 2);
    assert_eq!(
        unhealthy.require_ready(),
        Err(SessionInvalidationDenied::Unhealthy(
            SessionInvalidationUnhealthy::WatchLost
        ))
    );
    assert_eq!(unhealthy.health_generation(), 2);
}

#[tokio::test]
async fn empty_bucket_live_put_and_shutdown_drive_typed_state() {
    let server = JetStreamTestServer::start().await;
    let (js, store) = provision(&server).await;
    let series = series();
    let watch = SessionInvalidationWatch::bind_with_replicas(js, series.clone(), 1)
        .await
        .unwrap();
    let mut states = watch.subscribe();
    assert_eq!(states.series(), &series);
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.child_token();
        async move { watch.run(shutdown).await }
    });

    let ready = wait_ready(&mut states).await.unwrap();
    assert_eq!(ready.boundary(), 0);
    assert_eq!(ready.applied(), 0);
    assert_eq!(ready.advertised_revision(), 0);
    assert_eq!(ready.health_generation(), 0);
    assert!(!states.authority_changed(ready.health_generation()));

    let revision = store
        .put(
            series.to_string(),
            invalidation(SealingKeyInvalidationReason::KeyDisabled),
        )
        .await
        .unwrap();
    loop {
        let state = states.borrow_and_update().unwrap();
        if state.applied() >= revision {
            assert!(matches!(state.health(), SessionInvalidationHealth::Ready));
            assert_eq!(state.boundary(), 0);
            assert_eq!(state.require_ready().unwrap().advertised_revision(), revision);
            break;
        }
        states.changed().await.unwrap();
    }

    shutdown.cancel();
    task.await.unwrap().unwrap();
    assert_eq!(
        states.state().unwrap_err(),
        SessionInvalidationDenied::Unhealthy(SessionInvalidationUnhealthy::WatchLost)
    );
    assert!(states.authority_changed(ready.health_generation()));
}

#[tokio::test]
async fn unrelated_series_raises_boundary_without_falsely_gapping_the_watched_series() {
    let server = JetStreamTestServer::start().await;
    let (js, store) = provision(&server).await;
    let series = series();
    let foreign = other_series();

    let foreign_revision = store
        .put(
            foreign.to_string(),
            invalidation(SealingKeyInvalidationReason::Compromise),
        )
        .await
        .unwrap();
    let series_revision = store
        .put(series.to_string(), bytes::Bytes::from_static(b"not-a-proto"))
        .await
        .unwrap();
    assert!(series_revision > foreign_revision);

    let watch = SessionInvalidationWatch::bind_with_replicas(js, series.clone(), 1)
        .await
        .unwrap();
    let mut states = watch.subscribe();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.child_token();
        async move { watch.run(shutdown).await }
    });

    let ready = wait_ready(&mut states).await.unwrap();
    assert_eq!(ready.boundary(), series_revision);
    assert_eq!(ready.applied(), series_revision);
    assert_eq!(ready.advertised_revision(), series_revision);

    // Another tenant's invalidation advances the global sequence; the watched
    // series keeps its watermark and stays Ready (not a history gap).
    let later_foreign = store
        .put(
            foreign.to_string(),
            invalidation(SealingKeyInvalidationReason::KeyDisabled),
        )
        .await
        .unwrap();
    assert!(later_foreign > series_revision);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let state = states.state().unwrap();
    assert!(matches!(state.health(), SessionInvalidationHealth::Ready));
    assert_eq!(state.applied(), series_revision);
    assert_eq!(state.boundary(), series_revision);

    let next_series = store
        .put(
            series.to_string(),
            invalidation(SealingKeyInvalidationReason::Compromise),
        )
        .await
        .unwrap();
    assert!(next_series > later_foreign);
    loop {
        let state = states.borrow_and_update().unwrap();
        if state.applied() >= next_series {
            assert!(matches!(state.health(), SessionInvalidationHealth::Ready));
            assert_eq!(state.applied(), next_series);
            break;
        }
        states.changed().await.unwrap();
    }

    shutdown.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn closed_sender_and_health_generation_change_withdraw_authority() {
    let server = JetStreamTestServer::start().await;
    let (js, _) = provision(&server).await;
    let series = series();
    let watch = SessionInvalidationWatch::bind_with_replicas(js, series.clone(), 1)
        .await
        .unwrap();
    let mut states = watch.subscribe();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.child_token();
        async move { watch.run(shutdown).await }
    });

    let ready = wait_ready(&mut states).await.unwrap();
    assert!(!states.authority_changed(ready.health_generation()));

    shutdown.cancel();
    task.await.unwrap().unwrap();

    // Drop closes the watch sender; grants must not stay authorized on a stale Ready.
    assert!(states.authority_changed(ready.health_generation()));
    assert_eq!(
        states.require_ready().unwrap_err(),
        SessionInvalidationDenied::Unhealthy(SessionInvalidationUnhealthy::WatchLost)
    );
}

#[tokio::test]
async fn quick_unhealthy_resume_raises_health_generation() {
    let (tx, rx) = tokio::sync::watch::channel(SessionInvalidationWatchState::ready(3, 1, 0));
    let series = series();
    let mut receiver = super::watch::SessionInvalidationReceiver::new(series.clone(), rx);
    let granted = receiver.require_ready().unwrap();
    assert_eq!(granted.health_generation(), 0);

    // Coalesce Unhealthy then Ready the way a fast resume can.
    tx.send_replace(SessionInvalidationWatchState::unhealthy(
        SessionInvalidationUnhealthy::ConnectionLost,
        3,
        1,
        1,
    ));
    tx.send_replace(SessionInvalidationWatchState::ready(3, 1, 1));

    let state = receiver.borrow_and_update().unwrap();
    assert!(matches!(state.health(), SessionInvalidationHealth::Ready));
    assert!(receiver.authority_changed(granted.health_generation()));
    let resumed = receiver.require_ready().unwrap();
    assert_eq!(resumed.health_generation(), 1);
    assert!(!receiver.authority_changed(resumed.health_generation()));
}

#[tokio::test]
async fn idle_resume_returns_ready_without_a_new_event() {
    let server = JetStreamTestServer::start().await;
    let (js, store) = provision(&server).await;
    let series = series();
    let first = store
        .put(
            series.to_string(),
            invalidation(SealingKeyInvalidationReason::KeyDisabled),
        )
        .await
        .unwrap();

    let watch = SessionInvalidationWatch::bind_with_replicas(js.clone(), series.clone(), 1)
        .await
        .unwrap();
    let mut states = watch.subscribe();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.child_token();
        async move { watch.run(shutdown).await }
    });

    let ready = wait_ready(&mut states).await.unwrap();
    assert_eq!(ready.applied(), first);
    let prior_generation = ready.health_generation();

    drop_watch_consumers(&js).await;
    // A fast reconnect may coalesce both notifications into Ready.
    let resumed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            states.changed().await.unwrap();
            if let Ok(ready) = states.require_ready()
                && ready.health_generation() > prior_generation
            {
                break ready;
            }
        }
    })
    .await
    .expect("idle watch did not recover");
    assert!(states.authority_changed(prior_generation));
    assert_eq!(resumed.applied(), first);
    assert_eq!(resumed.boundary(), ready.boundary());
    assert!(resumed.health_generation() > prior_generation);
    assert!(!states.authority_changed(resumed.health_generation()));

    shutdown.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn resume_after_missed_same_key_update_advances_watermark_before_ready() {
    let server = JetStreamTestServer::start().await;
    let (js, store) = provision(&server).await;
    let series = series();
    let first = store
        .put(
            series.to_string(),
            invalidation(SealingKeyInvalidationReason::KeyDisabled),
        )
        .await
        .unwrap();

    let probe = ResumeProbe::new();
    let watch = SessionInvalidationWatch::bind_with_replicas(js.clone(), series.clone(), 1)
        .await
        .unwrap()
        .with_resume_probe(probe.clone());
    let mut states = watch.subscribe();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let shutdown = shutdown.child_token();
        async move { watch.run(shutdown).await }
    });

    let ready = wait_ready(&mut states).await.unwrap();
    assert_eq!(ready.applied(), first);
    let prior_generation = ready.health_generation();

    drop_watch_consumers(&js).await;
    let unhealthy = tokio::time::timeout(Duration::from_secs(30), wait_unhealthy(&mut states))
        .await
        .expect("watch loss")
        .unwrap();
    assert!(unhealthy.health_generation() > prior_generation);
    assert!(matches!(
        unhealthy.require_ready(),
        Err(SessionInvalidationDenied::Unhealthy(_))
    ));

    // Hold resume after subscribe and before the leader last-key so the missed
    // same-key put is retained for the exact leader watermark, not raced live.
    tokio::time::timeout(Duration::from_secs(10), probe.wait_entered())
        .await
        .expect("resume started");
    let missed = store
        .put(
            series.to_string(),
            invalidation(SealingKeyInvalidationReason::Compromise),
        )
        .await
        .unwrap();
    assert!(missed > first);
    assert!(
        states.require_ready().is_err(),
        "must stay unavailable until leader catch-up finishes"
    );
    probe.release();

    let resumed = wait_ready(&mut states).await.unwrap();
    assert_eq!(resumed.applied(), missed);
    assert_eq!(resumed.boundary(), ready.boundary());
    assert!(resumed.health_generation() >= unhealthy.health_generation());
    assert!(states.authority_changed(prior_generation));
    assert!(!states.authority_changed(resumed.health_generation()));

    shutdown.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn missing_or_weak_bucket_is_refused_and_series_is_validated() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let series = series();

    assert!(matches!(
        SessionInvalidationWatch::bind_with_replicas(js.clone(), series.clone(), 1).await,
        Err(SessionInvalidationWatchError::Bucket(_) | SessionInvalidationWatchError::Stream(_))
    ));

    js.create_key_value(kv::Config {
        bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
        history: HISTORY,
        max_age: Duration::from_secs(60),
        storage: StorageType::File,
        num_replicas: 1,
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(matches!(
        SessionInvalidationWatch::bind_with_replicas(js, series, 1).await,
        Err(SessionInvalidationWatchError::Configuration)
    ));

    let server = JetStreamTestServer::start().await;
    let (js, _) = provision(&server).await;
    let files: SeriesId = format!("{}.OBJ_files", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap();
    assert!(matches!(
        SessionInvalidationWatch::bind_with_replicas(js.clone(), files, 1).await,
        Err(SessionInvalidationWatchError::Series)
    ));

    let bad_checksum: SeriesId = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA2.SESSION_EVENTS"
        .parse()
        .unwrap();
    assert!(matches!(
        SessionInvalidationWatch::bind_with_replicas(js, bad_checksum, 1).await,
        Err(SessionInvalidationWatchError::Series)
    ));
}
