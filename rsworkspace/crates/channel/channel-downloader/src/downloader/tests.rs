use super::{Downloader, Handled, Settled};
use crate::fetch::{FetchError, FetchFile};
use crate::media_message::{MediaFile, MediaMessage, ParseMedia};
use async_nats::jetstream::consumer::{PullConsumer, pull};
use channel_acp_port::{DeliveryLimit, GroupAdmission};
use futures::StreamExt;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::Semaphore;
use trogon_channel::store::PrincipalRecord;
use trogon_channel::{
    Attachment, AttachmentKind, ChannelAccount, ChannelStore, Endpoint, MediaKey, MediaOutcome, MediaRecord, MimeType,
    PlatformRef, PlatformUserId, PrincipalId, SafeToken,
};
use trogon_nats::jetstream::{ClaimBucket, ClaimBucketBinding, ClaimResolver, MockObjectStore};
use trogon_nats::test_support::JetStreamTestServer;

const LINKED_CHAT: i64 = 42;
const UNLINKED_CHAT: i64 = 7;
const GROUP: i64 = -100;
const MAX_BYTES: u64 = 1_000;
const RETRY_PAUSE: Duration = Duration::from_millis(50);
/// A message the platform cannot read, as when a lookup it needs fails.
const UNREADABLE: &[u8] = b"unreadable";

#[derive(Debug, thiserror::Error)]
#[error("scripted failure")]
struct ScriptedError;

fn transient() -> FetchError<ScriptedError> {
    FetchError::Transient {
        source: ScriptedError,
        retry_after: None,
    }
}

enum Answer {
    Bytes(&'static [u8]),
    /// The file, after a while.
    Slow(Duration, &'static [u8]),
    /// Not this time, and meanwhile another attempt recorded the file.
    OvertakenBy(Box<ChannelStore>, MediaRecord),
    Refused,
    Transient,
    /// Not before this long.
    RateLimited(Duration),
}

/// A platform answering fetches from a script, counting how often it is
/// asked: a fetch nobody scripted is a fetch that should not have happened.
#[derive(Default)]
struct Files {
    answers: RefCell<VecDeque<Answer>>,
    asked: Cell<usize>,
}

impl Files {
    fn answering(answers: impl IntoIterator<Item = Answer>) -> Self {
        Self {
            answers: RefCell::new(answers.into_iter().collect()),
            asked: Cell::new(0),
        }
    }
}

impl FetchFile for Files {
    type Error = ScriptedError;

    async fn fetch(&self, file: &MediaFile, _max: u64) -> Result<Vec<u8>, FetchError<Self::Error>> {
        assert_eq!(
            file.source,
            format!("https://files.test/{}", file.attachment.platform_ref),
            "the fetch is handed the source the platform read"
        );
        let handle = &file.attachment.platform_ref;
        self.asked.set(self.asked.get() + 1);
        let answer = self.answers.borrow_mut().pop_front().expect("an unscripted fetch");
        match answer {
            Answer::Bytes(bytes) => Ok(bytes.to_vec()),
            Answer::Slow(wait, bytes) => {
                tokio::time::sleep(wait).await;
                Ok(bytes.to_vec())
            }
            Answer::OvertakenBy(store, record) => {
                store
                    .record_media(&MediaKey::of(&endpoint(LINKED_CHAT), handle), &record)
                    .await
                    .expect("recorded");
                Err(transient())
            }
            Answer::Refused => Err(FetchError::Refused(ScriptedError)),
            Answer::Transient => Err(transient()),
            Answer::RateLimited(wait) => Err(FetchError::Transient {
                source: ScriptedError,
                retry_after: Some(wait),
            }),
        }
    }
}

fn account() -> ChannelAccount {
    ChannelAccount::new("telegram", "mybot").expect("valid account")
}

fn endpoint(chat: i64) -> Endpoint {
    account().endpoint_for(&SafeToken::from(chat))
}

fn key(chat: i64, file_id: &str) -> MediaKey {
    MediaKey::of(&endpoint(chat), &PlatformRef::new(file_id).expect("valid handle"))
}

/// A platform whose raw message is `{"chat", "from", "files": [{"ref", "size"}]}`:
/// the downloader asks no more of a platform than which files a message
/// carries and where.
struct Media;

impl ParseMedia for Media {
    type Error = ScriptedError;

    async fn media(&self, body: &[u8]) -> Result<Option<MediaMessage>, Self::Error> {
        if body == UNREADABLE {
            return Err(ScriptedError);
        }
        let raw: serde_json::Value = serde_json::from_slice(body).expect("a test message");
        let files = raw["files"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|file| {
                let handle = file["ref"].as_str().expect("a ref");
                MediaFile {
                    attachment: Attachment {
                        kind: AttachmentKind::Document,
                        mime: MimeType::new("application/pdf").expect("mime"),
                        size: file["size"].as_u64(),
                        platform_ref: PlatformRef::new(handle).expect("valid handle"),
                    },
                    source: format!("https://files.test/{handle}"),
                }
            })
            .collect();
        Ok(Some(MediaMessage {
            chat: SafeToken::from(raw["chat"].as_i64().expect("a chat")),
            sender: raw["from"].as_u64().map(PlatformUserId::from),
            files,
        }))
    }
}

/// A message from `from` in `chat` carrying `files`, each a handle and a size.
fn message(chat: i64, from: i64, files: &[(&str, u32)]) -> Vec<u8> {
    let files: Vec<_> = files
        .iter()
        .map(|(handle, size)| serde_json::json!({ "ref": handle, "size": size }))
        .collect();
    serde_json::to_vec(&serde_json::json!({ "chat": chat, "from": from, "files": files })).expect("serialize")
}

fn document(chat: i64, file_id: &str, size: u32) -> Vec<u8> {
    message(chat, chat, &[(file_id, size)])
}

/// A file `from` sent in [`GROUP`], which no principal owns.
fn group_document(from: i64, file_id: &str) -> Vec<u8> {
    message(GROUP, from, &[(file_id, 3)])
}

fn text(chat: i64) -> Vec<u8> {
    message(chat, chat, &[])
}

/// One file's outcome recorded now.
fn recorded(record: MediaRecord) -> Handled {
    Handled::Settled(vec![Settled::Recorded(record)])
}

fn already_recorded() -> Handled {
    Handled::Settled(vec![Settled::AlreadyRecorded])
}

fn is_ready(handled: &Handled) -> bool {
    matches!(handled, Handled::Settled(files) if matches!(files.as_slice(), [Settled::Recorded(MediaRecord::Ready { .. })]))
}

fn is_failed(handled: &Handled) -> bool {
    matches!(handled, Handled::Settled(files) if matches!(files.as_slice(), [Settled::Recorded(MediaRecord::Failed { .. })]))
}

struct World {
    _server: JetStreamTestServer,
    js: async_nats::jetstream::Context,
    store: ChannelStore,
    consumer: PullConsumer,
    claims: ClaimResolver<MockObjectStore>,
    objects: MockObjectStore,
    account: ChannelAccount,
}

/// A stream the downloader reads, a durable allowing two deliveries, and a
/// store where only [`LINKED_CHAT`] belongs to a principal.
async fn world() -> World {
    world_with(Duration::from_secs(30)).await
}

async fn world_with(ack_wait: Duration) -> World {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let stream = js
        .create_stream(async_nats::jetstream::stream::Config {
            name: "PLATFORM".to_string(),
            subjects: vec!["platform.>".to_string()],
            ..Default::default()
        })
        .await
        .expect("create stream");
    let consumer = stream
        .create_consumer(pull::Config {
            durable_name: Some("downloader".to_string()),
            max_deliver: 2,
            ack_wait,
            ..Default::default()
        })
        .await
        .expect("create consumer");
    let store = ChannelStore::ensure(&js, "test").await.expect("ensure store");
    store
        .link_endpoint(
            &PrincipalId::new("telegram-42").expect("valid principal"),
            &PrincipalRecord {
                display_name: None,
                adopted_by: None,
            },
            &endpoint(LINKED_CHAT),
        )
        .await
        .expect("link");
    World {
        _server: server,
        js,
        store,
        consumer,
        claims: ClaimResolver::new(ClaimBucketBinding::for_test(
            MockObjectStore::new(),
            ClaimBucket::default(),
        )),
        objects: MockObjectStore::new(),
        account: account(),
    }
}

impl World {
    async fn publish(&self, body: Vec<u8>) {
        self.js
            .publish("platform.message", body.into())
            .await
            .expect("publish")
            .await
            .expect("stored");
    }

    async fn next(&self) -> async_nats::jetstream::Message {
        let mut batch = self
            .consumer
            .fetch()
            .max_messages(1)
            .expires(Duration::from_secs(5))
            .messages()
            .await
            .expect("fetch");
        batch.next().await.expect("a message").expect("received")
    }

    /// Whether the consumer has nothing left to deliver or settle.
    async fn settled(&self) -> bool {
        for _ in 0..40 {
            let info = self.consumer.clone().info().await.expect("info").clone();
            if info.num_ack_pending == 0 && info.num_pending == 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }
}

impl World {
    fn downloader<'a>(&'a self, files: &'a Files) -> Downloader<'a, Media, Files, MockObjectStore, MockObjectStore> {
        Downloader {
            store: &self.store,
            claims: &self.claims,
            objects: &self.objects,
            media: &Media,
            files,
            account: &self.account,
            group_admission: GroupAdmission::Manual,
            max_bytes: MAX_BYTES,
            limit: DeliveryLimit::from_max_deliver(2),
            retry_pause: RETRY_PAUSE,
            progress_every: Duration::from_millis(200),
            slots: Semaphore::new(1),
        }
    }
}

/// A file in a linked chat is fetched once, stored under its attachment key
/// and recorded ready, which is what a reader sees; delivering the same update
/// again finds the record and fetches nothing.
#[tokio::test]
async fn a_linked_chats_file_is_fetched_once_stored_and_recorded_ready() {
    let world = world().await;
    let files = Files::answering([Answer::Bytes(b"%PDF-1.7")]);
    let downloader = world.downloader(&files);
    world.publish(document(LINKED_CHAT, "doc-1", 8)).await;
    world.publish(document(LINKED_CHAT, "doc-1", 8)).await;
    let first = downloader.handle(&world.next().await).await.expect("handled");
    let again = downloader.handle(&world.next().await).await.expect("handled");

    let doc = key(LINKED_CHAT, "doc-1");
    let ready = MediaRecord::Ready {
        object_ref: doc.to_string(),
        mime: MimeType::new("application/pdf").expect("mime"),
        size: 8,
    };
    assert_eq!(first, recorded(ready.clone()));
    assert_eq!(again, already_recorded());
    assert_eq!(files.asked.get(), 1, "a recorded file is not fetched again");
    assert_eq!(
        world.objects.stored_objects(),
        [(doc.to_string(), bytes::Bytes::from_static(b"%PDF-1.7"))]
    );
    let read = world
        .store
        .media_reader()
        .await_media(&doc, Duration::from_secs(1))
        .await
        .expect("awaited");
    assert_eq!(read, MediaOutcome::Recorded(ready));
    assert!(world.settled().await, "both deliveries are acked");
}

/// No principal owns the chat, so the bot token is never spent on it and
/// nothing is recorded; a message without a file is no work at all.
#[tokio::test]
async fn an_unlinked_chats_file_and_a_plain_message_are_acked_without_a_fetch() {
    let world = world().await;
    let files = Files::default();
    let downloader = world.downloader(&files);

    world.publish(document(UNLINKED_CHAT, "doc-1", 8)).await;
    world.publish(text(LINKED_CHAT)).await;
    assert_eq!(
        downloader.handle(&world.next().await).await.expect("handled"),
        Handled::Unlinked
    );
    assert_eq!(
        downloader.handle(&world.next().await).await.expect("handled"),
        Handled::NoMedia
    );

    assert_eq!(files.asked.get(), 0);
    assert!(
        !world
            .store
            .media_recorded(&key(UNLINKED_CHAT, "doc-1"))
            .await
            .expect("read")
    );
    assert!(world.settled().await);
}

/// The message that opens a room reaches the downloader before the bridge has
/// linked it: the file waits for the link and is fetched once it is there.
#[tokio::test]
async fn a_file_in_a_room_the_bridge_is_about_to_open_waits_for_the_link() {
    let world = world().await;
    let files = Files::answering([Answer::Bytes(b"one")]);
    let mut downloader = world.downloader(&files);
    downloader.group_admission = GroupAdmission::LinkedSender;

    world.publish(group_document(LINKED_CHAT, "doc-1")).await;
    let first = downloader.handle(&world.next().await).await.expect("handled");
    assert_eq!(first, Handled::Retry { after: RETRY_PAUSE });
    assert_eq!(files.asked.get(), 0, "nothing is fetched before the room is linked");

    let adopter = PrincipalId::new("telegram-42").expect("valid principal");
    world
        .store
        .adopt_room(&adopter, &endpoint(GROUP))
        .await
        .expect("adopted");
    let second = downloader.handle(&world.next().await).await.expect("handled");
    assert!(is_ready(&second), "{second:?}");
    assert!(world.settled().await);
}

/// A room nobody opens is waited for only as long as deliveries remain.
#[tokio::test]
async fn a_file_in_a_room_that_is_never_opened_is_dropped_on_the_last_delivery() {
    let world = world().await;
    let files = Files::default();
    let mut downloader = world.downloader(&files);
    downloader.group_admission = GroupAdmission::LinkedSender;

    world.publish(group_document(LINKED_CHAT, "doc-1")).await;
    let first = downloader.handle(&world.next().await).await.expect("handled");
    let last = downloader.handle(&world.next().await).await.expect("handled");
    assert_eq!(first, Handled::Retry { after: RETRY_PAUSE });
    assert_eq!(last, Handled::Unlinked);
    assert_eq!(files.asked.get(), 0);
    assert!(world.settled().await);
}

/// Where the bridge opens nothing, an unlinked file is dropped at once: a
/// stranger's direct message, and any room under manual admission.
#[tokio::test]
async fn a_file_in_a_chat_the_bridge_will_not_open_is_dropped_at_once() {
    let world = world().await;
    let files = Files::default();
    let mut downloader = world.downloader(&files);

    world.publish(group_document(LINKED_CHAT, "doc-1")).await;
    let room = downloader.handle(&world.next().await).await.expect("handled");
    downloader.group_admission = GroupAdmission::LinkedSender;
    world.publish(document(UNLINKED_CHAT, "doc-2", 8)).await;
    let direct = downloader.handle(&world.next().await).await.expect("handled");

    assert_eq!(room, Handled::Unlinked);
    assert_eq!(direct, Handled::Unlinked);
    assert_eq!(files.asked.get(), 0);
    assert!(world.settled().await);
}

/// A file the platform says is over the limit is failed without being fetched, and
/// one the platform refuses is failed at once: neither gets better with time.
#[tokio::test]
async fn an_oversized_or_refused_file_is_recorded_failed() {
    let world = world().await;
    let files = Files::answering([Answer::Refused]);
    let downloader = world.downloader(&files);

    world.publish(document(LINKED_CHAT, "big", 1_001)).await;
    world.publish(document(LINKED_CHAT, "gone", 8)).await;
    let big = downloader.handle(&world.next().await).await.expect("handled");
    let gone = downloader.handle(&world.next().await).await.expect("handled");

    assert!(is_failed(&big), "{big:?}");
    assert!(is_failed(&gone), "{gone:?}");
    assert_eq!(files.asked.get(), 1, "only the file within the limit is asked for");
    let outcome = world
        .store
        .media_reader()
        .await_media(&key(LINKED_CHAT, "big"), Duration::from_secs(1))
        .await
        .expect("awaited");
    assert!(
        matches!(outcome, MediaOutcome::Recorded(MediaRecord::Failed { .. })),
        "{outcome:?}"
    );
    assert!(world.objects.stored_objects().is_empty());
    assert!(world.settled().await);
}

/// A fetch that fails for now is tried again on redelivery; on the last
/// delivery the failure is recorded before the ack rather than left as
/// silence for a reader to time out on.
#[tokio::test]
async fn a_transient_failure_is_retried_and_recorded_failed_on_the_last_delivery() {
    let world = world().await;
    let files = Files::answering([Answer::Transient, Answer::Transient]);
    let downloader = world.downloader(&files);

    world.publish(document(LINKED_CHAT, "flaky", 8)).await;
    let first = downloader.handle(&world.next().await).await.expect("handled");
    assert_eq!(first, Handled::Retry { after: RETRY_PAUSE });
    assert!(
        !world
            .store
            .media_recorded(&key(LINKED_CHAT, "flaky"))
            .await
            .expect("read"),
        "a try that may yet succeed is not an outcome"
    );

    let last = downloader.handle(&world.next().await).await.expect("handled");
    let given_up = MediaRecord::Failed {
        error: "the file could not be fetched this time: scripted failure, on the last of 2 tries".to_string(),
    };
    assert_eq!(last, recorded(given_up), "the cause is kept");
    assert_eq!(files.asked.get(), 2);
    assert!(world.settled().await);
}

/// A file that cannot be stored is not recorded ready: the message comes back
/// for it, and the redelivery fetches and stores it.
#[tokio::test]
async fn a_file_that_cannot_be_stored_is_tried_again() {
    let world = world().await;
    let files = Files::answering([Answer::Bytes(b"one"), Answer::Bytes(b"one")]);
    let downloader = world.downloader(&files);
    world.objects.fail_next_put();

    world.publish(document(LINKED_CHAT, "doc-1", 3)).await;
    let first = downloader.handle(&world.next().await).await.expect("handled");
    assert_eq!(first, Handled::Retry { after: RETRY_PAUSE });
    assert!(
        !world
            .store
            .media_recorded(&key(LINKED_CHAT, "doc-1"))
            .await
            .expect("read")
    );

    let second = downloader.handle(&world.next().await).await.expect("handled");
    assert!(is_ready(&second), "{second:?}");
    assert!(world.settled().await);
}

/// Downloads slower than the ack wait, and an update waiting behind one for
/// the only slot, are marked in progress: neither is delivered a second time.
#[tokio::test]
async fn updates_unsettled_past_the_ack_wait_are_not_redelivered() {
    let world = world_with(Duration::from_secs(1)).await;
    let slow = Duration::from_millis(1_500);
    let files = Files::answering([Answer::Slow(slow, b"one"), Answer::Slow(slow, b"two")]);
    let downloader = world.downloader(&files);

    world.publish(document(LINKED_CHAT, "doc-1", 3)).await;
    world.publish(document(LINKED_CHAT, "doc-2", 3)).await;
    let (first, second) = (world.next().await, world.next().await);
    // A pull outstanding throughout, which a redelivery would go to.
    let mut competing = world
        .consumer
        .fetch()
        .max_messages(1)
        .expires(slow * 2 + Duration::from_secs(1))
        .messages()
        .await
        .expect("fetch");
    let (first, second, redelivered) =
        tokio::join!(downloader.handle(&first), downloader.handle(&second), competing.next());
    assert!(redelivered.is_none(), "{redelivered:?}");

    for handled in [first, second] {
        let handled = handled.expect("handled");
        assert!(is_ready(&handled), "{handled:?}");
    }
    let info = world.consumer.clone().info().await.expect("info").clone();
    assert_eq!(info.delivered.consumer_sequence, 2, "each was delivered once");
    assert!(world.settled().await);
}

/// The last delivery gives up on a file another attempt stored meanwhile: the
/// file stays the outcome.
#[tokio::test]
async fn a_failure_does_not_replace_a_file_stored_meanwhile() {
    let world = world().await;
    let ready = MediaRecord::Ready {
        object_ref: "o-1".to_string(),
        mime: MimeType::new("application/pdf").expect("mime"),
        size: 3,
    };
    let other = ChannelStore::ensure(&world.js, "test").await.expect("open store");
    let files = Files::answering([Answer::Transient, Answer::OvertakenBy(Box::new(other), ready.clone())]);
    let downloader = world.downloader(&files);

    world.publish(document(LINKED_CHAT, "doc-1", 3)).await;
    let first = downloader.handle(&world.next().await).await.expect("handled");
    assert_eq!(first, Handled::Retry { after: RETRY_PAUSE });
    let last = downloader.handle(&world.next().await).await.expect("handled");

    assert_eq!(last, already_recorded());
    let read = world
        .store
        .media_reader()
        .await_media(&key(LINKED_CHAT, "doc-1"), Duration::from_secs(1))
        .await
        .expect("awaited");
    assert_eq!(read, MediaOutcome::Recorded(ready));
    assert!(world.settled().await);
}

/// A platform that says how long to wait is asked again no sooner, rather than
/// until the deliveries run out.
#[tokio::test]
async fn a_rate_limited_fetch_waits_as_long_as_it_was_told() {
    let world = world().await;
    let wait = Duration::from_secs(1);
    let files = Files::answering([Answer::RateLimited(wait), Answer::Bytes(b"one")]);
    let downloader = world.downloader(&files);

    world.publish(document(LINKED_CHAT, "doc-1", 3)).await;
    let first = world.next().await;
    let handed_back = tokio::time::Instant::now();
    let first = downloader.handle(&first).await.expect("handled");
    assert_eq!(first, Handled::Retry { after: wait });
    let again = world.next().await;
    assert!(handed_back.elapsed() >= wait, "{:?}", handed_back.elapsed());
    let last = downloader.handle(&again).await.expect("handled");
    assert!(is_ready(&last), "{last:?}");
    assert!(world.settled().await);
}

/// A message's files are settled one by one. One that fails for now hands the
/// message back once the others are tried; the redelivery finds those recorded
/// and fetches only what is left.
#[tokio::test]
async fn a_message_with_several_files_retries_only_the_ones_not_yet_recorded() {
    let world = world().await;
    let files = Files::answering([Answer::Bytes(b"one"), Answer::Transient, Answer::Bytes(b"two")]);
    let downloader = world.downloader(&files);

    world
        .publish(message(LINKED_CHAT, LINKED_CHAT, &[("doc-1", 3), ("doc-2", 3)]))
        .await;
    let first = downloader.handle(&world.next().await).await.expect("handled");
    assert_eq!(first, Handled::Retry { after: RETRY_PAUSE });
    assert!(
        world
            .store
            .media_recorded(&key(LINKED_CHAT, "doc-1"))
            .await
            .expect("read"),
        "the file that was fetched is recorded before the retry"
    );

    let second = downloader.handle(&world.next().await).await.expect("handled");
    let Handled::Settled(outcomes) = &second else {
        panic!("{second:?}");
    };
    assert!(
        matches!(
            outcomes.as_slice(),
            [Settled::AlreadyRecorded, Settled::Recorded(MediaRecord::Ready { .. })]
        ),
        "{second:?}"
    );
    assert_eq!(files.asked.get(), 3, "the recorded file is not fetched again");
    assert!(world.settled().await);
}

/// A message the platform cannot read this time is tried again like a failed
/// fetch, and dropped on its last delivery: no file in it is known by name, so
/// there is nothing to record.
#[tokio::test]
async fn a_message_the_platform_cannot_read_is_retried_then_dropped() {
    let world = world().await;
    let files = Files::default();
    let downloader = world.downloader(&files);

    world.publish(UNREADABLE.to_vec()).await;
    let first = downloader.handle(&world.next().await).await.expect("handled");
    let last = downloader.handle(&world.next().await).await.expect("handled");
    assert_eq!(first, Handled::Retry { after: RETRY_PAUSE });
    assert_eq!(last, Handled::Unreadable);
    assert_eq!(files.asked.get(), 0);
    assert!(world.settled().await);
}
