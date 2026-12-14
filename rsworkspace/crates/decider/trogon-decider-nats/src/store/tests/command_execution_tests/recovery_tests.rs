use std::{
    future::{IntoFuture, Ready, ready},
    time::Duration,
};

use async_nats::jetstream::{
    self, Context,
    context::{PublishError, PublishErrorKind},
    message::{OutboundMessage, PublishMessage},
    publish::PublishAck,
};
use trogon_decider_runtime::{
    AppendStreamRequest, CommandId, Event, Headers, ReadFrom, ReadStreamRequest, StreamAppend, StreamPosition,
    StreamRead, StreamWritePrecondition, stream::recover_append,
};
use trogon_nats::{jetstream::JetStreamPublishMessage, test_support::RestartableTestServer};
use uuid::Uuid;

use super::TestSubjectResolver;
use crate::{
    JetStreamStore, JetStreamStoreError, StreamStoreError, StreamSubject,
    constants::NATS_BATCH_COMMIT,
    stream_store::{PublishStreamError, append_stream},
};

const WINDOW: Duration = Duration::from_secs(2);
const STREAM: &str = "APPEND_RECOVERY";
const SNAPSHOTS: &str = "APPEND_RECOVERY_SNAPSHOTS";
const ID: &str = "payment";

#[derive(Clone)]
enum Fault {
    BeforeSend,
    LoseCommitAck(Box<Context>),
}

impl JetStreamPublishMessage for Fault {
    type PublishError = PublishError;
    type AckFuture = Ready<Result<PublishAck, PublishError>>;

    async fn publish_message(&self, message: OutboundMessage) -> Result<Self::AckFuture, PublishError> {
        let Self::LoseCommitAck(js) = self else {
            return Err(PublishError::new(PublishErrorKind::TimedOut));
        };
        let commit = message
            .headers
            .as_ref()
            .is_some_and(|headers| headers.get(NATS_BATCH_COMMIT).is_some());
        let result = js.publish_message(message).await?.into_future().await;
        if commit {
            let ack = result.expect("JetStream must commit before the acknowledgement is lost");
            assert!(!ack.duplicate);
            Ok(ready(Err(PublishError::new(PublishErrorKind::TimedOut))))
        } else {
            Ok(ready(result))
        }
    }
}

async fn connect(server: &RestartableTestServer) -> Context {
    jetstream::new(async_nats::connect(server.address()).await.unwrap())
}

async fn open(js: Context) -> JetStreamStore<TestSubjectResolver> {
    let events = js.get_stream(STREAM).await.unwrap();
    assert_eq!(events.cached_info().config.duplicate_window, WINDOW);
    let snapshots = js.get_key_value(SNAPSHOTS).await.unwrap();
    JetStreamStore::builder(js, events, snapshots).with_subject_resolver(TestSubjectResolver)
}

async fn setup() -> (RestartableTestServer, JetStreamStore<TestSubjectResolver>) {
    let server = RestartableTestServer::start_with_jetstream().await;
    let js = connect(&server).await;
    js.create_stream(jetstream::stream::Config {
        name: STREAM.into(),
        subjects: vec!["decider.commands.>".into()],
        allow_atomic_publish: true,
        duplicate_window: WINDOW,
        ..Default::default()
    })
    .await
    .unwrap();
    js.create_key_value(jetstream::kv::Config {
        bucket: SNAPSHOTS.into(),
        ..Default::default()
    })
    .await
    .unwrap();
    (server, open(js).await)
}

fn request(guard: StreamWritePrecondition, command: u128, labels: &[u8]) -> AppendStreamRequest<'static, str> {
    let command_id = CommandId::new(Uuid::from_u128(command));
    AppendStreamRequest {
        stream_id: ID,
        stream_write_precondition: guard,
        events: labels
            .iter()
            .enumerate()
            .map(|(index, label)| Event {
                id: command_id.event_id(index),
                r#type: "test.recovery.v1.Recorded".into(),
                content: vec![*label],
                headers: Headers::from_entries([("origin", "recovery")]).unwrap(),
            })
            .collect(),
    }
}

async fn history(store: &JetStreamStore<TestSubjectResolver>) -> Vec<(StreamPosition, Event)> {
    store
        .read_stream(ReadStreamRequest {
            stream_id: ID,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap()
        .events
        .into_iter()
        .map(|e| (e.stream_position, e.event))
        .collect()
}

async fn probe(js: &Context) -> PublishAck {
    js.send_publish(
        "decider.commands.probe",
        PublishMessage::build().message_id("window-probe"),
    )
    .await
    .unwrap()
    .await
    .unwrap()
}

async fn wait_for_expiry(js: &Context) {
    // The probe is newer than the uncertain batch and shares its deduplication window.
    let first = probe(js).await;
    assert!(!first.duplicate);
    assert!(probe(js).await.duplicate);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let next = probe(js).await;
            if !next.duplicate {
                assert!(next.sequence > first.sequence);
                break;
            }
        }
    })
    .await
    .expect("the broker must demonstrably accept the same message ID again");
}

#[tokio::test]
async fn store_contract_recovers_lost_ack_after_expiry_and_restart() {
    let (server, store) = setup().await;
    let seed = store
        .append_stream(request(StreamWritePrecondition::NoStream, 1, &[0]))
        .await
        .unwrap();
    let original = request(StreamWritePrecondition::At(seed.stream_position), 2, &[1, 2]);
    let error = append_stream(
        &Fault::LoseCommitAck(Box::new(store.as_jetstream().clone())),
        StreamSubject::new(format!("decider.commands.{ID}")).unwrap(),
        Some(seed.stream_position.as_u64()),
        &original.events,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, StreamStoreError::Publish(PublishStreamError::AcknowledgeBatchCommit {source})
        if source.kind() == PublishErrorKind::TimedOut)
    );
    let before = history(&store).await;
    assert_eq!(before.len(), 3);
    assert_eq!(before[1].1, original.events[0]);
    assert_eq!(before[2].1, original.events[1]);

    wait_for_expiry(store.as_jetstream()).await;
    drop(store);
    server.stop().await;
    server.restart().await;
    let reopened = open(connect(&server).await).await;
    assert_eq!(history(&reopened).await, before);
    let recovered = recover_append(&reopened, &original).await.unwrap();
    assert_eq!(recovered.stream_position, before[2].0);
    assert_eq!(history(&reopened).await, before);
}

#[tokio::test]
async fn store_contract_recovers_loss_before_send_and_fences_late_original() {
    let (_server, store) = setup().await;
    let original = request(StreamWritePrecondition::NoStream, 3, &[4, 5]);
    let error = append_stream(
        &Fault::BeforeSend,
        StreamSubject::new(format!("decider.commands.{ID}")).unwrap(),
        Some(0),
        &original.events,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, StreamStoreError::Publish(PublishStreamError::PublishEvent {source})
        if source.kind() == PublishErrorKind::TimedOut)
    );
    assert!(history(&store).await.is_empty());
    let recovered = recover_append(&store, &original).await.unwrap();
    let before = history(&store).await;
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].1, original.events[0]);
    assert_eq!(before[1], (recovered.stream_position, original.events[1].clone()));
    assert_eq!(recover_append(&store, &original).await.unwrap(), recovered);
    wait_for_expiry(store.as_jetstream()).await;
    assert!(matches!(
        store.append_stream(original).await,
        Err(JetStreamStoreError::OptimisticConcurrencyConflict(_))
    ));
    assert_eq!(history(&store).await, before);
}
