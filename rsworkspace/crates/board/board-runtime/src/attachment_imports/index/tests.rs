use async_nats::jetstream::kv::Operation;

use super::{AttachmentIndex, FloorWrite, IndexKey};
use crate::Store;
use crate::test_support::Server;

#[tokio::test]
async fn live_entries_are_puts_and_delete_markers_are_absent() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await)
        .await
        .unwrap()
        .with_tenant_id("tenant-a");
    let index = AttachmentIndex::open(&store.tenant_store().js).await.unwrap();
    let key = IndexKey::new("import", "board", "message", "attachment");

    assert!(matches!(
        index.write_floor(&key, 4).await.unwrap(),
        FloorWrite::Written
    ));
    let entry = index.bucket.entry(key.to_key()).await.unwrap().unwrap();
    assert_eq!(entry.operation, Operation::Put);
    assert_eq!(index.get(&key).await.unwrap().unwrap().1.floor, 4);

    assert!(index.delete_current(&key).await.unwrap());
    let marker = index.bucket.entry(key.to_key()).await.unwrap().unwrap();
    assert!(matches!(marker.operation, Operation::Delete | Operation::Purge));
    assert!(index.get(&key).await.unwrap().is_none());
    assert!(index.entries().await.unwrap().is_empty());

    assert!(matches!(
        index.write_floor(&key, 1).await.unwrap(),
        FloorWrite::Written
    ));
    assert_eq!(index.get(&key).await.unwrap().unwrap().1.floor, 1);
}

#[tokio::test]
async fn concurrent_readds_keep_the_highest_floor() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await)
        .await
        .unwrap()
        .with_tenant_id("tenant-a");
    let index = AttachmentIndex::open(&store.tenant_store().js).await.unwrap();
    let key = IndexKey::new("import", "board", "message", "attachment");
    index.write_floor(&key, 4).await.unwrap();
    assert!(index.delete_current(&key).await.unwrap());

    let left = index.clone();
    let right = index.clone();
    let (first, second) = tokio::join!(
        async { left.write_floor(&key, 2).await.unwrap() },
        async { right.write_floor(&key, 6).await.unwrap() },
    );

    assert!(matches!(first, FloorWrite::Written | FloorWrite::Unchanged));
    assert!(matches!(second, FloorWrite::Written | FloorWrite::Unchanged));
    assert_eq!(index.get(&key).await.unwrap().unwrap().1.floor, 6);
}
