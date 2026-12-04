use super::{Opened, Opener};
use std::time::Duration;
use trogon_channel::{ChannelAccount, ChannelStore, Endpoint, MediaKey, MediaRecord, MimeType, PlatformRef};
use trogon_nats::jetstream::MockObjectStore;
use trogon_nats::test_support::JetStreamTestServer;

pub(crate) fn key(account: &str, file_id: &str) -> MediaKey {
    MediaKey::of(
        &Endpoint::new("telegram", account, "42").expect("endpoint"),
        &PlatformRef::new(file_id).expect("handle"),
    )
}

pub(crate) async fn ready(
    store: &ChannelStore,
    objects: &MockObjectStore,
    key: &MediaKey,
    mime: &str,
    bytes: &'static [u8],
    size: u64,
) {
    objects.seed(&key.to_string(), bytes::Bytes::from_static(bytes));
    store
        .record_media(
            key,
            &MediaRecord::Ready {
                object_ref: key.to_string(),
                mime: MimeType::new(mime).expect("mime"),
                size,
            },
        )
        .await
        .expect("recorded");
}

pub(crate) fn opener(store: ChannelStore, objects: MockObjectStore) -> Opener<MockObjectStore> {
    Opener {
        media: store.media_reader(),
        objects,
        account: ChannelAccount::new("telegram", "mybot").expect("account"),
        wait: Duration::from_millis(300),
        max_inline_bytes: 8,
    }
}

/// A ready file is handed over whole; one the downloader gave up on says why;
/// one nobody recorded is unavailable once the wait runs out.
#[tokio::test]
async fn an_attachment_opens_as_its_bytes_its_failure_or_unavailable() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "open").await.expect("store");
    let objects = MockObjectStore::new();
    ready(&store, &objects, &key("mybot", "photo"), "image/jpeg", b"jpegdata", 8).await;
    store
        .record_media(
            &key("mybot", "gone"),
            &MediaRecord::Failed {
                error: "refused".to_string(),
            },
        )
        .await
        .expect("recorded");
    let opener = opener(store, objects);

    match opener.open(" telegram.mybot.photo ").await.expect("opened") {
        Opened::File {
            key: opened,
            mime,
            bytes,
        } => {
            assert_eq!(opened, key("mybot", "photo"));
            assert_eq!((mime.as_str(), bytes.as_slice()), ("image/jpeg", &b"jpegdata"[..]));
        }
        other => panic!("expected the file, got {other:?}"),
    }
    assert!(matches!(
        opener.open("telegram.mybot.gone").await.expect("opened"),
        Opened::Failed { error } if error == "refused"
    ));
    assert!(matches!(
        opener.open("telegram.mybot.never").await.expect("opened"),
        Opened::Unavailable
    ));
}

/// A key is the agent's to pass, so it is checked: it must be one, and it must
/// name this session's bot. Another account's file is refused even when it
/// exists.
#[tokio::test]
async fn a_malformed_key_or_another_accounts_file_is_refused() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "refuse").await.expect("store");
    let objects = MockObjectStore::new();
    ready(&store, &objects, &key("otherbot", "photo"), "image/jpeg", b"jpeg", 4).await;
    let opener = opener(store, objects);

    assert!(matches!(
        opener.open("not a key").await.expect("opened"),
        Opened::NotAKey(_)
    ));
    assert!(matches!(
        opener.open("telegram.otherbot.photo").await.expect("opened"),
        Opened::OtherAccount
    ));
}

/// The limit holds whether the record says the file is too big, which is
/// refused without fetching it, or the stored object turns out bigger than its
/// record.
#[tokio::test]
async fn a_file_over_the_inline_limit_is_reported_not_sent() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "large").await.expect("store");
    let objects = MockObjectStore::new();
    // Recorded too large, with no bytes behind it: refusing it must not
    // fetch it.
    store
        .record_media(
            &key("mybot", "big"),
            &MediaRecord::Ready {
                object_ref: "nothing-stored".to_string(),
                mime: MimeType::new("image/png").expect("mime"),
                size: 10,
            },
        )
        .await
        .expect("recorded");
    ready(&store, &objects, &key("mybot", "liar"), "image/png", b"0123456789", 4).await;
    let opener = opener(store, objects);

    for file in ["big", "liar"] {
        let opened = opener.open(&format!("telegram.mybot.{file}")).await.expect("opened");
        assert!(matches!(opened, Opened::TooLarge { max: 8 }), "{file}: {opened:?}");
    }
}
