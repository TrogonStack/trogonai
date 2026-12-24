use std::time::Duration;

use async_nats::header::NATS_MESSAGE_ID;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_nats::jetstream::mocks::MockJetStreamPublisher;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_proto::rex::v1::{BlockCreated, EventEnvelope, SessionCreated};

use super::*;
use crate::event_sink::EventSinkError;
use crate::subjects::{EventKind, EventSubject, EventTarget, HostAlias, SessionKey};

fn event() -> NormalizedEvent {
    let subject = EventSubject::new(
        HostAlias::new("host-a").expect("host"),
        EventTarget::Session(SessionKey::new("8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01").expect("session")),
        EventKind::SessionCreated,
    )
    .expect("subject");
    let envelope = EventEnvelope {
        event_id: Some("evt-1".to_owned()),
        event_type: Some("created".to_owned()),
        state_epoch: Some("epoch-1".to_owned()),
        data: Some(SessionCreated::default().into()),
        ..EventEnvelope::default()
    };
    NormalizedEvent::new(subject, envelope).expect("event")
}

fn single_node_config() -> async_nats::jetstream::stream::Config {
    let mut config = crate::event_sink::expected_stream_config();
    config.num_replicas = 1;
    config
}

#[tokio::test]
async fn publishes_with_message_id_and_returns_the_acknowledged_sequence() {
    let server = JetStreamTestServer::start().await;
    let jetstream = server.jetstream().await;
    let stream = jetstream
        .create_stream(single_node_config())
        .await
        .expect("create stream");
    let sink = JetStreamEventSink::new(NatsJetStreamClient::new(jetstream), Duration::from_secs(5));
    let event = event();

    let receipt = sink.publish(event.clone()).await.expect("publish");

    assert_eq!(receipt.stream_sequence, 1);
    assert!(!receipt.duplicate);
    let stored = stream.get_raw_message(receipt.stream_sequence).await.expect("stored");
    assert_eq!(stored.subject.to_string(), event.subject.to_string());
    assert_eq!(
        stored.headers.get(NATS_MESSAGE_ID).map(|value| value.as_str()),
        Some("evt-1")
    );
    assert_eq!(
        stored.headers.get("Content-Type").map(|value| value.as_str()),
        Some(CONTENT_TYPE_PROTOBUF)
    );
    assert!(stored.headers.get("Trogon-Origin-Stream-Sequence").is_none());
}

#[tokio::test]
async fn a_repeated_message_id_is_acknowledged_as_a_duplicate() {
    let server = JetStreamTestServer::start().await;
    let jetstream = server.jetstream().await;
    jetstream
        .create_stream(single_node_config())
        .await
        .expect("create stream");
    let sink = JetStreamEventSink::new(NatsJetStreamClient::new(jetstream), Duration::from_secs(5));
    let event = event();

    let first = sink.publish(event.clone()).await.expect("first");
    let second = sink.publish(event).await.expect("second");

    assert_eq!(second.stream_sequence, first.stream_sequence);
    assert!(second.duplicate);
}

#[tokio::test]
async fn review_stream_contract_rejects_a_receipt_from_another_stream() {
    let publisher = MockJetStreamPublisher::new();
    let sink = JetStreamEventSink::new(publisher.clone(), Duration::from_secs(1));

    assert!(matches!(sink.publish(event()).await, Err(EventSinkError::Ack(_))));
    let messages = publisher.published_messages();
    assert_eq!(
        messages[0]
            .headers
            .get(async_nats::header::NATS_EXPECTED_STREAM)
            .map(|value| value.as_str()),
        Some(crate::constants::EVENT_STREAM_NAME)
    );
}

#[tokio::test]
async fn publisher_failures_are_reported() {
    let publisher = MockJetStreamPublisher::new();
    publisher.fail_next_js_publish();
    let sink = JetStreamEventSink::new(publisher, Duration::from_secs(1));

    assert!(matches!(sink.publish(event()).await, Err(EventSinkError::Publish(_))));
}

#[tokio::test]
async fn rex_contract_event_revalidates_data_before_publication() {
    let publisher = MockJetStreamPublisher::new();
    let sink = JetStreamEventSink::new(publisher.clone(), Duration::from_secs(1));
    let mut invalid = event();
    invalid.envelope.data = Some(BlockCreated::default().into());

    assert!(sink.publish(invalid).await.is_err());
    assert!(publisher.published_messages().is_empty());
}
