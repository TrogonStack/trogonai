use super::*;
use crate::client::test_support::{stored_notification, stored_update};
use agent_client_protocol::v1::schema::{ContentBlock, ContentChunk, SessionNotification, SessionUpdate};
use futures::channel::mpsc::UnboundedSender;
use std::sync::Mutex;
use std::time::Duration;
use trogon_nats::jetstream::mocks::mock_stream_info;
use trogon_nats::jetstream::{MockJetStreamClient, MockJetStreamConsumer, MockJsMessage};
use trogon_nats::mocks::MockError;

type Deliveries = UnboundedSender<Result<MockJsMessage, MockError>>;

/// Records the text of each streamed chunk, in the order it arrived.
#[derive(Default)]
struct Transcript {
    chunks: Mutex<Vec<String>>,
    arrived: tokio::sync::Notify,
}

impl Transcript {
    async fn wait_for(&self, count: usize) -> Vec<String> {
        let wait = async {
            loop {
                let arrived = self.arrived.notified();
                {
                    let chunks = self.chunks.lock().unwrap();
                    if chunks.len() >= count {
                        return chunks.clone();
                    }
                }
                arrived.await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .expect("the chunks reach the client")
    }
}

#[async_trait::async_trait]
impl ClientHandler for Transcript {
    async fn session_notification(&self, n: SessionNotification) -> agent_client_protocol::Result<()> {
        if let SessionUpdate::AgentMessageChunk(ContentChunk {
            content: ContentBlock::Text(text),
            ..
        }) = n.update
        {
            self.chunks.lock().unwrap().push(text.text);
            self.arrived.notify_waiters();
        }
        Ok(())
    }

    async fn elicitation_complete(
        &self,
        n: agent_client_protocol::v1::schema::CompleteElicitationNotification,
    ) -> agent_client_protocol::Result<()> {
        self.chunks
            .lock()
            .unwrap()
            .push(format!("elicitation {}", n.elicitation_id));
        self.arrived.notify_waiters();
        Ok(())
    }

    async fn request_permission(
        &self,
        _: agent_client_protocol::v1::schema::RequestPermissionRequest,
    ) -> agent_client_protocol::Result<agent_client_protocol::v1::schema::RequestPermissionResponse> {
        Err(agent_client_protocol::Error::method_not_found())
    }
}

fn add_consumer(js: &MockJetStreamClient) -> Deliveries {
    let (consumer, deliveries) = MockJetStreamConsumer::new();
    js.consumer_factory.add_consumer(consumer);
    deliveries
}

fn start_positions(js: &MockJetStreamClient) -> Vec<u64> {
    js.consumer_factory
        .consumer_configs()
        .into_iter()
        .map(|config| match config.deliver_policy {
            DeliverPolicy::ByStartSequence { start_sequence } => start_sequence,
            other => panic!("the feed always names where it starts, not {other:?}"),
        })
        .collect()
}

fn spawn_feed(js: &MockJetStreamClient) -> (UpdateFeedHandle, Arc<Transcript>, tokio::task::JoinHandle<()>) {
    let client = Arc::new(Transcript::default());
    let (handle, run) = start(
        js.clone(),
        AcpPrefix::new("acp").unwrap(),
        client.clone(),
        Metrics::new(&opentelemetry::global::meter("update-feed-test")),
    );
    (handle, client, tokio::spawn(run))
}

#[tokio::test]
async fn the_feed_starts_after_what_the_stream_held_and_delivers_in_stored_order() {
    let js = MockJetStreamClient::new();
    js.consumer_factory.set_info(mock_stream_info(10, 10));
    let deliveries = add_consumer(&js);
    for (delivered, sequence) in (11..=13).enumerate() {
        deliveries
            .unbounded_send(stored_update(
                "s1",
                sequence,
                delivered as u64 + 1,
                &sequence.to_string(),
            ))
            .unwrap();
    }

    let (handle, client, feed) = spawn_feed(&js);

    assert_eq!(client.wait_for(3).await, ["11", "12", "13"]);
    assert_eq!(start_positions(&js), [11]);
    assert_eq!(*handle.delivered.borrow(), 13);
    feed.abort();
}

#[tokio::test(start_paused = true)]
async fn a_skipped_delivery_restarts_the_feed_after_the_last_update_it_delivered() {
    let js = MockJetStreamClient::new();
    js.consumer_factory.set_info(mock_stream_info(0, 0));
    let first = add_consumer(&js);
    first.unbounded_send(stored_update("s1", 1, 1, "1")).unwrap();
    let second = add_consumer(&js);
    second.unbounded_send(stored_update("s1", 2, 1, "2")).unwrap();
    second.unbounded_send(stored_update("s1", 3, 2, "3")).unwrap();

    let (_handle, client, feed) = spawn_feed(&js);
    client.wait_for(1).await;
    js.consumer_factory.set_info(mock_stream_info(3, 3));
    // Delivery 2 (stream sequence 2) was lost on the way.
    first.unbounded_send(stored_update("s1", 3, 3, "3")).unwrap();

    assert_eq!(client.wait_for(3).await, ["1", "2", "3"]);
    assert_eq!(start_positions(&js), [1, 2]);
    feed.abort();
}

#[tokio::test(start_paused = true)]
async fn a_stream_whose_sequences_restarted_is_read_from_its_first_update() {
    let js = MockJetStreamClient::new();
    js.consumer_factory.set_info(mock_stream_info(10, 10));
    let first = add_consumer(&js);
    first.unbounded_send(stored_update("s1", 11, 1, "before")).unwrap();
    let second = add_consumer(&js);
    second.unbounded_send(stored_update("s1", 1, 1, "after")).unwrap();

    let (_handle, client, feed) = spawn_feed(&js);
    client.wait_for(1).await;
    // The server lost its storage: the stream now holds sequences 1 to 3.
    js.consumer_factory.set_info(mock_stream_info(3, 3));
    drop(first);

    assert_eq!(client.wait_for(2).await, ["before", "after"]);
    assert_eq!(start_positions(&js), [11, 1]);
    feed.abort();
}

fn handle_with_last_stored(last: Option<u64>) -> (UpdateFeedHandle, watch::Sender<u64>) {
    let (delivered, watching) = watch::channel(0);
    let handle = UpdateFeedHandle {
        delivered: watching,
        last_stored: Arc::new(move |_| Box::pin(async move { last })),
    };
    (handle, delivered)
}

#[tokio::test]
async fn caught_up_waits_until_the_sessions_last_stored_update_was_delivered() {
    let (handle, delivered) = handle_with_last_stored(Some(5));
    let session = AcpSessionId::new("s1").unwrap();
    let waiting = tokio::spawn(async move { handle.caught_up(&session).await });

    delivered.send_replace(4);
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished(), "update 5 has not reached the client yet");

    delivered.send_replace(5);
    tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .expect("delivering update 5 ends the wait")
        .unwrap();
}

#[tokio::test]
async fn caught_up_does_not_wait_for_a_session_with_no_stored_update() {
    let (handle, _delivered) = handle_with_last_stored(None);

    tokio::time::timeout(
        Duration::from_secs(1),
        handle.caught_up(&AcpSessionId::new("s1").unwrap()),
    )
    .await
    .expect("nothing to wait for");
}

#[tokio::test(start_paused = true)]
async fn caught_up_gives_up_on_a_feed_that_stopped_delivering() {
    let (handle, _delivered) = handle_with_last_stored(Some(5));
    let started = tokio::time::Instant::now();

    handle.caught_up(&AcpSessionId::new("s1").unwrap()).await;

    assert_eq!(started.elapsed(), UPDATE_CATCH_UP_TIMEOUT);
}

#[tokio::test]
async fn an_elicitation_completion_reaches_the_client_in_its_stored_place() {
    let js = MockJetStreamClient::new();
    js.consumer_factory.set_info(mock_stream_info(0, 0));
    let deliveries = add_consumer(&js);
    deliveries.unbounded_send(stored_update("s1", 1, 1, "before")).unwrap();
    let completion = agent_client_protocol::v1::schema::CompleteElicitationNotification::new("e1");
    deliveries
        .unbounded_send(stored_notification(
            "s1",
            "elicitation.complete",
            "elicitation/complete",
            &completion,
            2,
            2,
        ))
        .unwrap();
    deliveries.unbounded_send(stored_update("s1", 3, 3, "after")).unwrap();

    let (_handle, client, feed) = spawn_feed(&js);

    assert_eq!(client.wait_for(3).await, ["before", "elicitation e1", "after"]);
    feed.abort();
}

fn stored_at(sequence: u64) -> async_nats::jetstream::message::StreamMessage {
    async_nats::jetstream::message::StreamMessage {
        subject: "stored".into(),
        sequence,
        headers: async_nats::HeaderMap::new(),
        payload: bytes::Bytes::new(),
        time: time::OffsetDateTime::UNIX_EPOCH,
    }
}

#[tokio::test]
async fn caught_up_waits_for_the_last_notification_of_any_stored_kind() {
    let js = MockJetStreamClient::new();
    js.consumer_factory.set_info(mock_stream_info(0, 0));
    // The session's last update is at 4, and an elicitation completion came after, at 7.
    js.consumer_factory.add_last_raw_message(stored_at(4));
    js.consumer_factory.add_last_raw_message(stored_at(7));
    let (handle, _client, feed) = spawn_feed(&js);
    let session = AcpSessionId::new("s1").unwrap();

    let delivered = handle.delivered.clone();
    let waiting = tokio::spawn(async move { handle.caught_up(&session).await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(
        js.consumer_factory.last_raw_message_subjects(),
        [
            "acp.v1.session.s1.client.session.update",
            "acp.v1.session.s1.client.elicitation.complete",
        ]
    );
    assert!(
        !waiting.is_finished(),
        "nothing past 0 has been delivered; got {}",
        *delivered.borrow()
    );
    feed.abort();
    waiting.abort();
}
