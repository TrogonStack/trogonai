use async_nats::jetstream::kv::Operation;

use super::{AttachmentIndex, FloorWrite, IndexKey};
use crate::Store;
use crate::test_support::Server;

fn key_fixture() -> IndexKey {
    IndexKey::new(
        "import",
        "brd_01jd0000000000000000000a01",
        "thr_01jd0000000000000000000b01",
        &crate::attachments::attachment_id(uuid::Uuid::new_v4()),
    )
}

#[test]
fn import_index_checks_all_resource_ids() {
    let key = key_fixture();
    let encoded = key.to_key();
    assert_eq!(IndexKey::parse(&encoded), Some(key));
    for prefix in ["brd_", "thr_", "att_"] {
        assert!(IndexKey::parse(&encoded.replace(prefix, "")).is_none());
    }
}

#[tokio::test]
async fn live_entries_are_puts_and_delete_markers_are_absent() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await)
        .await
        .unwrap()
        .with_parent("tenant-a");
    let index = AttachmentIndex::open(&store.tenant_store().js).await.unwrap();
    let key = key_fixture();

    assert!(matches!(index.write_floor(&key, 4).await.unwrap(), FloorWrite::Written));
    let entry = index.bucket.entry(key.to_key()).await.unwrap().unwrap();
    assert_eq!(entry.operation, Operation::Put);
    assert_eq!(index.get(&key).await.unwrap().unwrap().1.floor, 4);

    assert!(index.delete_current(&key).await.unwrap());
    let marker = index.bucket.entry(key.to_key()).await.unwrap().unwrap();
    assert!(matches!(marker.operation, Operation::Delete | Operation::Purge));
    assert!(index.get(&key).await.unwrap().is_none());
    assert!(index.entries().await.unwrap().is_empty());

    assert!(matches!(index.write_floor(&key, 1).await.unwrap(), FloorWrite::Written));
    assert_eq!(index.get(&key).await.unwrap().unwrap().1.floor, 1);
}

#[tokio::test]
async fn concurrent_readds_keep_the_highest_floor() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await)
        .await
        .unwrap()
        .with_parent("tenant-a");
    let index = AttachmentIndex::open(&store.tenant_store().js).await.unwrap();
    let key = key_fixture();
    index.write_floor(&key, 4).await.unwrap();
    assert!(index.delete_current(&key).await.unwrap());

    let left = index.clone();
    let right = index.clone();
    let (first, second) = tokio::join!(async { left.write_floor(&key, 2).await.unwrap() }, async {
        right.write_floor(&key, 6).await.unwrap()
    },);

    assert!(matches!(first, FloorWrite::Written | FloorWrite::Unchanged));
    assert!(matches!(second, FloorWrite::Written | FloorWrite::Unchanged));
    assert_eq!(index.get(&key).await.unwrap().unwrap().1.floor, 6);
}

#[tokio::test]
async fn rescanning_an_unchanged_index_opens_no_consumer() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await)
        .await
        .unwrap()
        .with_parent("tenant-a");
    let index = AttachmentIndex::open(&store.tenant_store().js).await.unwrap();
    let key = key_fixture();
    index.write_floor(&key, 1).await.unwrap();
    let consumers = async || index.bucket.stream.get_info().await.unwrap().state.consumer_count;
    assert_eq!(index.scan(None).await.unwrap().into_result().unwrap().len(), 1);
    let caught_up = consumers().await;
    for _ in 0..3 {
        assert_eq!(index.scan(None).await.unwrap().into_result().unwrap().len(), 1);
    }
    assert_eq!(consumers().await, caught_up);
}
