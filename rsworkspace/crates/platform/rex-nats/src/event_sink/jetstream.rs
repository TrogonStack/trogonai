//! JetStream implementation of the durable event sink.

use std::time::Duration;

use async_trait::async_trait;
use buffa::Message;
use bytes::Bytes;
use trogon_nats::jetstream::{JetStreamPublisher, PublishOutcome, publish_event};

use super::{EventSink, EventSinkError, NormalizedEvent, PublishReceipt};
use crate::constants::{CONTENT_TYPE_PROTOBUF, EVENT_STREAM_NAME};

#[derive(Clone, Debug)]
pub struct JetStreamEventSink<P> {
    publisher: P,
    ack_timeout: Duration,
}

impl<P> JetStreamEventSink<P> {
    pub const fn new(publisher: P, ack_timeout: Duration) -> Self {
        Self { publisher, ack_timeout }
    }

    pub const fn ack_timeout(&self) -> Duration {
        self.ack_timeout
    }
}

#[async_trait]
impl<P> EventSink for JetStreamEventSink<P>
where
    P: JetStreamPublisher,
{
    async fn publish(&self, event: NormalizedEvent) -> Result<PublishReceipt, EventSinkError> {
        event.validate()?;
        let subject = event.subject.to_string();
        let mut headers = trogon_nats::headers_with_trace_context();
        headers.insert(async_nats::header::NATS_MESSAGE_ID, event.event_id());
        headers.insert(async_nats::header::NATS_EXPECTED_STREAM, EVENT_STREAM_NAME);
        headers.insert("Content-Type", CONTENT_TYPE_PROTOBUF);
        // ADR 0013's Trogon-Origin-Stream-Sequence is deliberately absent:
        // ordinary appends must not claim an origin sequence. Restore or
        // migration tooling sets it when it backfills an event.
        let body = Bytes::from(event.envelope.encode_to_vec());
        match publish_event(&self.publisher, subject, headers, body, self.ack_timeout).await {
            PublishOutcome::Published(ack) if ack.stream != EVENT_STREAM_NAME => Err(EventSinkError::Ack(format!(
                "expected stream {EVENT_STREAM_NAME}, received {}",
                ack.stream
            ))),
            PublishOutcome::Published(ack) => Ok(PublishReceipt {
                stream_sequence: ack.sequence,
                duplicate: ack.duplicate,
            }),
            PublishOutcome::PublishFailed(error) => Err(EventSinkError::Publish(error.to_string())),
            PublishOutcome::AckFailed(error) => Err(EventSinkError::Ack(error.to_string())),
            PublishOutcome::AckTimedOut(_) => Err(EventSinkError::AckTimeout),
            PublishOutcome::StoreFailed(error) => Err(EventSinkError::Publish(error.to_string())),
        }
    }
}

#[cfg(test)]
mod tests;
