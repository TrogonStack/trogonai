use std::sync::Arc;

use anyhow::Result;
use async_nats::jetstream::kv;

use super::TrackedBucket;
use crate::test_support::Server;

async fn bucket(server: &Server) -> Result<Arc<kv::Store>> {
    let bucket = server
        .jetstream()
        .await
        .create_key_value(kv::Config {
            bucket: "tracked".into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    Ok(Arc::new(bucket))
}

async fn consumers(bucket: &kv::Store) -> Result<usize> {
    Ok(bucket.stream.get_info().await?.state.consumer_count)
}

#[tokio::test]
async fn follows_writes_deletes_and_purges() -> Result<()> {
    let server = Server::start().await;
    let bucket = bucket(&server).await?;
    bucket.put("before", "1".into()).await?;
    let tracked = TrackedBucket::new(bucket.clone());
    assert_eq!(tracked.live_keys().await?, ["before"]);

    bucket.put("a.b", "1".into()).await?;
    bucket.put("c", "1".into()).await?;
    bucket.put("a.b", "2".into()).await?;
    assert_eq!(tracked.live_keys().await?, ["a.b", "before", "c"]);

    bucket.delete("before").await?;
    bucket.purge("c").await?;
    assert_eq!(tracked.live_keys().await?, ["a.b"]);

    bucket.put("c", "2".into()).await?;
    assert_eq!(tracked.live_keys().await?, ["a.b", "c"]);
    assert_eq!(TrackedBucket::new(bucket).live_keys().await?, ["a.b", "c"]);
    Ok(())
}

#[tokio::test]
async fn an_unchanged_bucket_is_listed_without_a_consumer() -> Result<()> {
    let server = Server::start().await;
    let bucket = bucket(&server).await?;
    let tracked = TrackedBucket::new(bucket.clone());
    for _ in 0..3 {
        assert!(tracked.live_keys().await?.is_empty());
    }
    assert_eq!(consumers(&bucket).await?, 0);

    bucket.put("key", "1".into()).await?;
    assert_eq!(tracked.live_keys().await?, ["key"]);
    let caught_up = consumers(&bucket).await?;
    for _ in 0..3 {
        assert_eq!(tracked.live_keys().await?, ["key"]);
    }
    assert_eq!(consumers(&bucket).await?, caught_up);
    Ok(())
}
