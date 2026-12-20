//! Explicit application-owned checkpoint markers.

use std::sync::Arc;

use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap, CHECKPOINT_FUNCTION};
use durable_nats_sdk::durable::{
    ensure_journal_consumed, ArgsDigest, ChildIdSequencer, DurableEngine, EffectsCache,
};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::replay::{replay, ReplayOutcome};
use durable_nats_sdk::worker::Registry;

const RUN: &str = "run/checkpoint";

fn local() -> Arc<Transport> {
    Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"))
}

fn context(
    transport: &Arc<Transport>,
    cache: Arc<EffectsCache>,
) -> (Context, Arc<ChildIdSequencer>) {
    let cursor = Arc::new(ChildIdSequencer::new());
    let ctx = Context::new(
        RUN,
        1,
        0,
        cache,
        cursor.clone(),
        Default::default(),
        transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    (ctx, cursor)
}

#[tokio::test]
async fn sparse_restore_requires_state_and_still_checks_the_tail() {
    let transport = local();
    let (first, _) = context(&transport, Arc::default());
    assert_eq!(first.restore_checkpoint::<u32>().await.unwrap(), None);
    for n in 0..=110 {
        first.checkpoint(&n).await.unwrap();
    }
    let tail = first.uuid().await.unwrap();

    let cache = Arc::new(EffectsCache::new());
    let engine = DurableEngine::new(transport.clone());
    assert_eq!(
        engine.load_checkpoint_cache(RUN, &cache).await.unwrap(),
        112
    );
    assert!(cache.get("run/checkpoint/0").await.is_none());
    let (resumed, cursor) = context(&transport, cache.clone());
    assert!(resumed.now().await.is_err());
    assert_eq!(
        resumed.restore_checkpoint::<u32>().await.unwrap(),
        Some(110)
    );
    assert!(matches!(
        ensure_journal_consumed(Ok(()), RUN, &cache, &cursor).await,
        Err(ClientError::Nondeterminism { .. })
    ));
    assert_eq!(resumed.uuid().await.unwrap(), tail);
    assert!(resumed.restore_checkpoint::<u32>().await.is_err());
    assert_eq!(cursor.position().await, 112);
    ensure_journal_consumed(Ok(()), RUN, &cache, &cursor)
        .await
        .unwrap();
}

#[tokio::test]
async fn interrupted_checkpoint_is_a_frontier_offline_and_repaired_live() {
    let transport = local();
    let client = PromiseClient::new(transport.clone());
    client
        .create(CreateOptions::new(RUN, i64::MAX).tag("workflow:fn", "loop"))
        .await
        .unwrap();
    let (first, _) = context(&transport, Arc::default());
    first.checkpoint(&50).await.unwrap();
    let engine = DurableEngine::new(transport.clone());
    let args = [codec::encode(&100).unwrap()];
    let id = "run/checkpoint/1";
    engine
        .create_child_promise(
            id,
            RUN,
            CHECKPOINT_FUNCTION,
            codec::encode(&args).unwrap(),
            &ArgsDigest::of(&args).unwrap(),
            None,
        )
        .await
        .unwrap();

    let mut registry = Registry::new();
    registry.register("loop", |ctx, _| async move {
        assert_eq!(ctx.restore_checkpoint::<u32>().await?, None);
        ctx.checkpoint(&50).await?;
        ctx.checkpoint(&100).await?;
        codec::encode(&100)
    });
    let report = replay(transport.clone(), &registry, RUN).await.unwrap();
    assert_eq!(report.calls.len(), 2);
    assert!(matches!(report.outcome, ReplayOutcome::Frontier { .. }));
    assert!(client.get(id).await.unwrap().is_pending());

    let cache = Arc::new(EffectsCache::new());
    engine.load_checkpoint_cache(RUN, &cache).await.unwrap();
    let (retry, _) = context(&transport, cache);
    assert_eq!(retry.restore_checkpoint::<u32>().await.unwrap(), Some(50));
    retry.checkpoint(&100).await.unwrap();
    let cache = Arc::new(EffectsCache::new());
    engine.load_cache(RUN, &cache).await.unwrap();
    let (resumed, _) = context(&transport, cache);
    assert_eq!(
        resumed.restore_checkpoint::<u32>().await.unwrap(),
        Some(100)
    );
}

#[tokio::test]
async fn conflicting_attempt_and_corrupt_outcome_cannot_advance_recovery() {
    let transport = local();
    let (first, _) = context(&transport, Arc::default());
    let (racing, _) = context(&transport, Arc::default());
    first.checkpoint(&50).await.unwrap();
    assert!(matches!(
        racing.checkpoint(&51).await,
        Err(ClientError::Nondeterminism { .. })
    ));

    let cache = Arc::new(EffectsCache::new());
    DurableEngine::new(transport.clone())
        .load_cache(RUN, &cache)
        .await
        .unwrap();
    let mut marker = cache.get("run/checkpoint/0").await.unwrap();
    marker.value = codec::encode(&51).unwrap();
    cache.insert(marker).await;
    let (resumed, cursor) = context(&transport, cache);
    assert!(matches!(
        resumed.restore_checkpoint::<u32>().await,
        Err(ClientError::Nondeterminism { .. })
    ));
    assert_eq!(cursor.position().await, 0);
}

#[cfg(feature = "payload-protection")]
#[tokio::test]
async fn protected_checkpoint_survives_key_rotation() {
    use durable_nats_sdk::protection::PayloadCodec;
    use durable_nats_sdk::{KeyAlias, KeyEntry, OriginProtection, PayloadProtection};
    let network = Arc::new(LocalNetwork::new());
    let transport = |current: &str| {
        let keys = ["old", "new"]
            .into_iter()
            .enumerate()
            .map(|(i, alias)| {
                let entry =
                    KeyEntry::new([i as u8 + 1; 32], [i as u8 + 3; 32], alias != current).unwrap();
                (KeyAlias::parse(alias).unwrap(), entry)
            })
            .collect();
        let origin = OriginProtection::new(KeyAlias::parse(current).unwrap(), keys).unwrap();
        let protection = PayloadProtection::single("test", origin);
        let codec = PayloadCodec::for_origin("test", Some(&protection)).unwrap();
        Arc::new(Transport::with_codec(network.clone(), "test", codec))
    };
    let (first, _) = context(&transport("old"), Arc::default());
    first.checkpoint(&50).await.unwrap();
    let rotated = transport("new");
    let cache = Arc::new(EffectsCache::new());
    DurableEngine::new(rotated.clone())
        .load_checkpoint_cache(RUN, &cache)
        .await
        .unwrap();
    let (resumed, _) = context(&rotated, cache);
    assert_eq!(resumed.restore_checkpoint::<u32>().await.unwrap(), Some(50));
}
