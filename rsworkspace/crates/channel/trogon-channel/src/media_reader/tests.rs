use super::{MediaReader, first_put};
use crate::{ChannelStore, Endpoint, MediaKey, MediaRecord, MimeType, PlatformRef};
use async_nats::jetstream;
use futures::StreamExt as _;
use trogon_nats::test_support::JetStreamTestServer;

/// A reader opens the bucket its store created, and only that: with no store
/// for the prefix there is nothing to read, and it says so rather than
/// creating a bucket nothing writes to.
#[tokio::test]
async fn a_reader_opens_the_stores_bucket_and_creates_none() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    assert!(MediaReader::open(&js, "nobody").await.is_err());
    ChannelStore::ensure(&js, "somebody").await.expect("store");
    assert!(MediaReader::open(&js, "somebody").await.is_ok());
    assert!(
        js.get_key_value("channel_media_nobody").await.is_err(),
        "the failed open created nothing"
    );
}

/// A watch that ends, fails to open or breaks off is replaced: the outcome is
/// still seen when it lands, and only the deadline says there is none.
#[tokio::test]
async fn a_broken_watch_is_replaced_until_the_outcome_lands() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "media3").await.expect("store");
    let key = MediaKey::of(
        &Endpoint::new("telegram", "bot", "42").expect("endpoint"),
        &PlatformRef::new("doc").expect("ref"),
    );
    let ready = MediaRecord::Ready {
        object_ref: "o-doc".to_string(),
        mime: MimeType::new("image/jpeg").expect("mime"),
        size: 10,
    };
    store.record_media(&key, &ready).await.expect("recorded");

    let media = store.media_reader().media;
    let key = key.to_string();
    let opened = std::cell::Cell::new(0);
    let value = first_put(async || {
        opened.set(opened.get() + 1);
        match opened.get() {
            1 => Ok(futures::stream::empty().boxed()),
            2 => Err(jetstream::kv::WatchError::new(jetstream::kv::WatchErrorKind::TimedOut)),
            3 => {
                let broken = jetstream::kv::WatcherError::new(jetstream::kv::WatcherErrorKind::Other);
                Ok(futures::stream::iter([Err(broken)]).boxed())
            }
            _ => media.watch_with_history(&key).await.map(|watch| watch.boxed()),
        }
    })
    .await;

    assert_eq!(opened.get(), 4);
    assert_eq!(
        serde_json::from_slice::<MediaRecord>(&value).expect("record"),
        ready
    );
}
