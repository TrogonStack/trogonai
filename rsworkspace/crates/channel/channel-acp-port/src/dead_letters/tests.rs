use super::{
    DEAD_LETTER_RETENTION, DeadLetters, HEADER_DELIVERIES, HEADER_ERROR, HEADER_SOURCE_SEQUENCE, HEADER_SOURCE_STREAM,
    HEADER_SOURCE_SUBJECT, Settled, one_line,
};
use crate::delivery_limit::DeliveryLimit;
use futures::StreamExt as _;
use std::time::Duration;
use trogon_nats::test_support::JetStreamTestServer;

#[derive(Debug, thiserror::Error)]
#[error("prompt failed")]
struct OuterError(#[source] InnerError);

#[derive(Debug, thiserror::Error)]
#[error("agent said\nno")]
struct InnerError;

#[test]
fn an_error_is_one_header_safe_line_with_its_causes() {
    assert_eq!(one_line(&OuterError(InnerError)), "prompt failed: agent said no");
}

async fn source(
    js: &async_nats::jetstream::Context,
    max_deliver: i64,
) -> async_nats::jetstream::consumer::PullConsumer {
    js.create_stream(async_nats::jetstream::stream::Config {
        name: "SOURCE".to_string(),
        subjects: vec!["source.>".to_string()],
        ..Default::default()
    })
    .await
    .expect("source stream");
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(trogon_nats::jetstream::HEADER_CLAIM_CHECK, "v1");
    js.publish_with_headers("source.update", headers, "body".into())
        .await
        .expect("publish")
        .await
        .expect("ack");
    js.get_stream("SOURCE")
        .await
        .expect("stream")
        .create_consumer(async_nats::jetstream::consumer::pull::Config {
            durable_name: Some("bridge".to_string()),
            ack_wait: Duration::from_millis(500),
            max_deliver,
            ..Default::default()
        })
        .await
        .expect("consumer")
}

async fn next(messages: &mut async_nats::jetstream::consumer::pull::Stream) -> async_nats::jetstream::Message {
    tokio::time::timeout(Duration::from_secs(10), messages.next())
        .await
        .expect("a delivery")
        .expect("stream open")
        .expect("message")
}

/// Every delivery before the last is left alone; the last is copied, with its
/// headers, body and provenance, and terminated so JetStream stops trying.
#[tokio::test]
async fn only_the_last_delivery_becomes_a_dead_letter_and_it_keeps_everything() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let dead_letters = DeadLetters::ensure(&js, "dltest", DeliveryLimit::from_max_deliver(2))
        .await
        .expect("dead letters");
    let consumer = source(&js, 2).await;
    let mut messages = consumer.messages().await.expect("messages");

    let first = next(&mut messages).await;
    assert_eq!(
        dead_letters
            .settle(&first, &OuterError(InnerError))
            .await
            .expect("settled"),
        Settled::Retry { delivered: 1 }
    );
    let last = next(&mut messages).await;
    assert_eq!(
        dead_letters
            .settle(&last, &OuterError(InnerError))
            .await
            .expect("settled"),
        Settled::DeadLettered { delivered: 2 }
    );

    let mut stream = js
        .get_stream("CHANNEL_DEAD_LETTERS_dltest")
        .await
        .expect("dead-letter stream");
    let info = stream.info().await.expect("info");
    assert_eq!(info.config.max_age, DEAD_LETTER_RETENTION);
    assert_eq!(info.state.messages, 1);
    let stored = stream.get_raw_message(1).await.expect("dead letter");
    assert_eq!(stored.subject.as_str(), "channel.dead_letters.dltest.SOURCE");
    assert_eq!(stored.payload.as_ref(), b"body");
    let headers = stored.headers;
    let header = |name: &str| headers.get(name).map(|value| value.as_str().to_string());
    assert_eq!(
        header(trogon_nats::jetstream::HEADER_CLAIM_CHECK).as_deref(),
        Some("v1"),
        "the original headers travel with it"
    );
    assert_eq!(header(HEADER_SOURCE_STREAM).as_deref(), Some("SOURCE"));
    assert_eq!(header(HEADER_SOURCE_SUBJECT).as_deref(), Some("source.update"));
    assert_eq!(header(HEADER_SOURCE_SEQUENCE).as_deref(), Some("1"));
    assert_eq!(header(HEADER_DELIVERIES).as_deref(), Some("2"));
    assert_eq!(header(HEADER_ERROR).as_deref(), Some("prompt failed: agent said no"));

    let pending = consumer.clone().info().await.expect("consumer info").clone();
    assert_eq!(
        pending.num_ack_pending, 0,
        "the original is terminated, not left to time out"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(1), messages.next())
            .await
            .is_err(),
        "a terminated message is not delivered again"
    );
}

/// Storing a copy is idempotent: settling the same delivery again, as a retry
/// after a failed terminate would, keeps one dead letter.
#[tokio::test]
async fn settling_the_same_delivery_twice_stores_one_dead_letter() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let dead_letters = DeadLetters::ensure(&js, "dltwice", DeliveryLimit::from_max_deliver(1))
        .await
        .expect("dead letters");
    let consumer = source(&js, 1).await;
    let mut messages = consumer.messages().await.expect("messages");

    let only = next(&mut messages).await;
    for _ in 0..2 {
        assert_eq!(
            dead_letters
                .settle(&only, &OuterError(InnerError))
                .await
                .expect("settled"),
            Settled::DeadLettered { delivered: 1 }
        );
    }
    let mut stream = js.get_stream("CHANNEL_DEAD_LETTERS_dltwice").await.expect("stream");
    assert_eq!(stream.info().await.expect("info").state.messages, 1);
}

/// A consumer without a delivery limit never gives up, so nothing it delivers
/// is ever a last delivery.
#[tokio::test]
async fn without_a_delivery_limit_nothing_is_dead_lettered() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let dead_letters = DeadLetters::ensure(&js, "dlnever", DeliveryLimit::from_max_deliver(0))
        .await
        .expect("dead letters");
    let consumer = source(&js, -1).await;
    let mut messages = consumer.messages().await.expect("messages");

    for delivered in 1..=3 {
        let delivery = next(&mut messages).await;
        assert_eq!(
            dead_letters
                .settle(&delivery, &OuterError(InnerError))
                .await
                .expect("settled"),
            Settled::Retry { delivered }
        );
    }
    let mut stream = js.get_stream("CHANNEL_DEAD_LETTERS_dlnever").await.expect("stream");
    assert_eq!(stream.info().await.expect("info").state.messages, 0);
}
