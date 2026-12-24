//! Durable publication of normalized events.
//!
//! The production implementation publishes the event envelope to the
//! `REX_EVENTS` JetStream stream and waits for the PubAck before the event is
//! visible in the projection. The acknowledged stream sequence is the host
//! revision used for snapshot stitching.

use async_trait::async_trait;
use trogonai_proto::rex::v1::{EventEnvelope, event_envelope::Data};

use crate::subjects::{EventKind, EventSubject};

mod jetstream;
mod validation;

pub use crate::constants::{
    CONTENT_TYPE_PROTOBUF, STREAM_DUPLICATE_WINDOW, STREAM_MAX_AGE, STREAM_MAX_BYTES, STREAM_MAX_MSG_SIZE,
};
pub use jetstream::JetStreamEventSink;
pub use validation::{StreamValidationError, expected_stream_config, validate_event_stream};

/// A normalized event ready for durable publication.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedEvent {
    pub subject: EventSubject,
    pub envelope: EventEnvelope,
}

impl NormalizedEvent {
    /// Validates the envelope against the subject before it can be published.
    /// A consumer must be able to dispatch on the subject while auditing the
    /// same event type in the envelope.
    pub fn new(subject: EventSubject, envelope: EventEnvelope) -> Result<Self, EventSinkError> {
        let event = Self { subject, envelope };
        event.validate()?;
        Ok(event)
    }

    fn validate(&self) -> Result<(), EventSinkError> {
        let event_id = self.envelope.event_id.as_deref().unwrap_or("");
        if event_id.is_empty() {
            return Err(EventSinkError::MissingEventId);
        }
        let expected = self.subject.event().as_terminal();
        let actual = self.envelope.event_type.as_deref().unwrap_or("");
        if actual != expected {
            return Err(EventSinkError::EventTypeMismatch {
                subject: expected.to_owned(),
                envelope: actual.to_owned(),
            });
        }
        // Session, window and block events can share the same terminal.
        let actual = self.envelope.data.as_ref().map(data_kind);
        if actual != Some(self.subject.event()) {
            return Err(EventSinkError::EventDataMismatch {
                expected: self.subject.event(),
                actual,
            });
        }
        Ok(())
    }

    pub fn event_id(&self) -> &str {
        self.envelope.event_id.as_deref().unwrap_or("")
    }
}

fn data_kind(data: &Data) -> EventKind {
    match data {
        Data::AdapterStarted(_) => EventKind::AdapterStarted,
        Data::AdapterStateReset(_) => EventKind::AdapterStateReset,
        Data::AdapterStopping(_) => EventKind::AdapterStopping,
        Data::SessionCreated(_) => EventKind::SessionCreated,
        Data::SessionDestroyed(_) => EventKind::SessionDestroyed,
        Data::SessionRenamed(_) => EventKind::SessionRenamed,
        Data::SessionViewChanged(_) => EventKind::SessionViewChanged,
        Data::SessionResyncRequired(_) => EventKind::SessionResyncRequired,
        Data::WindowCreated(_) => EventKind::WindowCreated,
        Data::WindowClosed(_) => EventKind::WindowClosed,
        Data::WindowRenamed(_) => EventKind::WindowRenamed,
        Data::WindowActiveChanged(_) => EventKind::WindowActiveChanged,
        Data::BlockCreated(_) => EventKind::BlockCreated,
        Data::BlockClosed(_) => EventKind::BlockClosed,
        Data::BlockRenamed(_) => EventKind::BlockRenamed,
        Data::BlockCwdChanged(_) => EventKind::BlockCwdChanged,
        Data::ChildExited(_) => EventKind::ChildExited,
        Data::ProgramStatusChanged(_) => EventKind::ProgramStatusChanged,
        Data::ProgramStatusRemoved(_) => EventKind::ProgramStatusRemoved,
    }
}

/// The JetStream acknowledgement for one published event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublishReceipt {
    pub stream_sequence: u64,
    pub duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventSinkError {
    #[error("event sink is not implemented: {0}")]
    NotImplemented(&'static str),
    #[error("event envelope is missing its event_id")]
    MissingEventId,
    #[error("subject event type {subject:?} does not match envelope event type {envelope:?}")]
    EventTypeMismatch { subject: String, envelope: String },
    #[error("expected {expected:?} event data, received {actual:?}")]
    EventDataMismatch {
        expected: EventKind,
        actual: Option<EventKind>,
    },
    #[error("event publish failed: {0}")]
    Publish(String),
    #[error("event publish was not acknowledged: {0}")]
    Ack(String),
    #[error("event publish acknowledgement timed out")]
    AckTimeout,
}

/// Publishes a normalized event and resolves only after JetStream stores it.
///
/// Implementations must set `Nats-Msg-Id` to the envelope's `event_id`, inject
/// trace context, and return the acknowledged stream sequence. They must not
/// return success before the PubAck: the projection applies the event at that
/// sequence, and a snapshot must never claim an event the stream did not
/// store.
#[async_trait]
pub trait EventSink: Send + Sync {
    async fn publish(&self, event: NormalizedEvent) -> Result<PublishReceipt, EventSinkError>;
}

#[cfg(test)]
mod tests;
