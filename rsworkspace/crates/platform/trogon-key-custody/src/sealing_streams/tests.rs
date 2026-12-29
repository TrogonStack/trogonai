use std::{num::NonZeroUsize, time::Duration};

use async_nats::jetstream::{
    kv,
    stream::{DiscardPolicy, StorageType},
};
use trogon_nats::jetstream::NativeKvScope;
use trogon_nats::test_support::TlsJetStreamCluster;
use trogon_nats::{NatsToken, connect_once};
use trogon_sealing::SeriesId;

use super::*;
use crate::generation_accounting::{MINIMUM_REPLICAS, is_durable};
use crate::session_generation::SessionGenerationRegistry;
use crate::session_invalidation::{SessionInvalidationWatch, is_protected};

fn three() -> NonZeroUsize {
    NonZeroUsize::new(MINIMUM_REPLICAS).unwrap()
}

fn series() -> SeriesId {
    format!("{}.SESSION_EVENTS", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap()
}

async fn admin_js(cluster: &TlsJetStreamCluster) -> async_nats::jetstream::Context {
    let admin = NatsToken::new("fixture-admin").unwrap();
    let config = cluster.config(&admin).unwrap();
    let client = connect_once(&config, config.auth.clone(), Duration::from_secs(5))
        .await
        .unwrap();
    async_nats::jetstream::new(client)
}

#[test]
fn stream_names_match_bucket_constants() {
    assert_eq!(
        sealing_data_keys_stream_name(),
        format!("KV_{SEALING_DATA_KEYS_BUCKET}")
    );
    assert_eq!(
        sealing_key_invalidations_stream_name(),
        format!("KV_{SEALING_KEY_INVALIDATIONS_BUCKET}")
    );
}

#[test]
fn operator_configs_satisfy_the_protected_validators() {
    let data_keys = NativeKvScope::new(NatsToken::new(SEALING_DATA_KEYS_BUCKET).unwrap()).unwrap();
    let invalidations = NativeKvScope::new(NatsToken::new(SEALING_KEY_INVALIDATIONS_BUCKET).unwrap()).unwrap();
    let data_keys_config = sealing_data_keys_stream_config(three());
    let invalidations_config = sealing_key_invalidations_stream_config(three());

    assert!(is_durable(&data_keys_config, &data_keys, MINIMUM_REPLICAS));
    assert!(is_protected(&invalidations_config, &invalidations, MINIMUM_REPLICAS));
    assert!(!is_durable(
        &Config {
            allow_rollup: true,
            deny_purge: false,
            ..data_keys_config
        },
        &data_keys,
        MINIMUM_REPLICAS
    ));
}

#[tokio::test]
async fn ensure_refuses_a_sub_minimum_replica_request() {
    let cluster = TlsJetStreamCluster::start(&[]).await;
    let js = admin_js(&cluster).await;

    let error = ensure_sealing_data_keys_stream(&js, NonZeroUsize::MIN)
        .await
        .unwrap_err();
    assert!(matches!(error, EnsureSealingStreamError::Replicas));
    assert!(js.get_stream(sealing_data_keys_stream_name()).await.is_err());
}

#[tokio::test]
async fn provisioning_is_idempotent_and_attaches_production_readers() {
    let cluster = TlsJetStreamCluster::start(&[]).await;
    let js = admin_js(&cluster).await;

    let (first_data, first_invalidations) = ensure_sealing_streams(&js, three()).await.unwrap();
    let first_data_created = first_data.cached_info().created;
    let first_invalidations_created = first_invalidations.cached_info().created;

    let (again_data, again_invalidations) = ensure_sealing_streams(&js, three()).await.unwrap();
    assert_eq!(again_data.cached_info().created, first_data_created);
    assert_eq!(again_invalidations.cached_info().created, first_invalidations_created);
    assert!(is_durable(
        &again_data.cached_info().config,
        &NativeKvScope::new(NatsToken::new(SEALING_DATA_KEYS_BUCKET).unwrap()).unwrap(),
        MINIMUM_REPLICAS
    ));
    assert!(is_protected(
        &again_invalidations.cached_info().config,
        &NativeKvScope::new(NatsToken::new(SEALING_KEY_INVALIDATIONS_BUCKET).unwrap()).unwrap(),
        MINIMUM_REPLICAS
    ));

    SessionGenerationRegistry::bind(js.clone()).await.unwrap();
    SessionInvalidationWatch::bind(js, series()).await.unwrap();
}

#[tokio::test]
async fn refuses_an_ordinary_kv_data_keys_bucket_without_changing_it() {
    let cluster = TlsJetStreamCluster::start(&[]).await;
    let js = admin_js(&cluster).await;
    js.create_key_value(kv::Config {
        bucket: SEALING_DATA_KEYS_BUCKET.into(),
        history: 1,
        storage: StorageType::File,
        num_replicas: MINIMUM_REPLICAS,
        ..Default::default()
    })
    .await
    .unwrap();
    let before = js
        .get_stream(sealing_data_keys_stream_name())
        .await
        .unwrap()
        .cached_info()
        .config
        .clone();
    assert!(before.allow_rollup);
    assert!(!before.deny_purge);

    let error = ensure_sealing_data_keys_stream(&js, three()).await.unwrap_err();
    assert!(matches!(
        error,
        EnsureSealingStreamError::ConfigMismatch {
            stream: "KV_SEALING_DATA_KEYS"
        }
    ));

    let kept = js
        .get_stream(sealing_data_keys_stream_name())
        .await
        .unwrap()
        .cached_info()
        .config
        .clone();
    assert_eq!(kept.allow_rollup, before.allow_rollup);
    assert_eq!(kept.deny_purge, before.deny_purge);
    assert_eq!(kept.discard, DiscardPolicy::New);
    assert!(SessionGenerationRegistry::bind(js).await.is_err());
}

#[tokio::test]
async fn refuses_a_weakened_invalidations_stream_without_changing_it() {
    let cluster = TlsJetStreamCluster::start(&[]).await;
    let js = admin_js(&cluster).await;
    let mut weakened = sealing_key_invalidations_stream_config(three());
    weakened.max_age = Duration::ZERO;
    js.create_stream(weakened.clone()).await.unwrap();

    let error = ensure_sealing_key_invalidations_stream(&js, three()).await.unwrap_err();
    assert!(matches!(
        error,
        EnsureSealingStreamError::ConfigMismatch {
            stream: "KV_SEALING_KEY_INVALIDATIONS"
        }
    ));

    let kept = js
        .get_stream(sealing_key_invalidations_stream_name())
        .await
        .unwrap()
        .cached_info()
        .config
        .clone();
    assert_eq!(kept.max_age, Duration::ZERO);
    assert!(SessionInvalidationWatch::bind(js, series()).await.is_err());
}
