//! Protobuf wire codec for the registration stream's event envelope.

use buffa::{Message as _, MessageName as _};
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType};
use trogon_decider_runtime::EventIdentity;
use trogonai_proto::platform::key_custody::v1alpha1 as pb;

/// The event type persisted for every registration stream event.
pub const KEY_BACKEND_EVENT_TYPE: &str = pb::KeyBackendEvent::FULL_NAME;

/// Owned wrapper that lets the crate implement the decider codec traits for
/// the generated protobuf envelope.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyBackendEvent(pub pb::KeyBackendEvent);

impl KeyBackendEvent {
    pub fn from_event(event: pb::key_backend_event::Event) -> Self {
        Self(pb::KeyBackendEvent { event: Some(event) })
    }

    pub fn as_proto(&self) -> &pb::KeyBackendEvent {
        &self.0
    }

    pub fn into_proto(self) -> pb::KeyBackendEvent {
        self.0
    }
}

impl From<pb::KeyBackendEvent> for KeyBackendEvent {
    fn from(value: pb::KeyBackendEvent) -> Self {
        Self(value)
    }
}

impl EventIdentity for KeyBackendEvent {}

impl EventType for KeyBackendEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        if self.0.event.is_none() {
            return Err(EventPayloadError::MissingEvent);
        }
        Ok(KEY_BACKEND_EVENT_TYPE)
    }
}

impl EventEncode for KeyBackendEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        if self.0.event.is_none() {
            return Err(EventPayloadError::MissingEvent);
        }
        Ok(self.0.encode_to_vec())
    }
}

impl EventDecode for KeyBackendEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if event.event_type != KEY_BACKEND_EVENT_TYPE {
            return Ok(EventDecodeOutcome::Skipped);
        }
        let decoded = pb::KeyBackendEvent::decode_from_slice(event.payload).map_err(EventPayloadError::Decode)?;
        if decoded.event.is_none() {
            return Err(EventPayloadError::MissingEvent);
        }
        Ok(EventDecodeOutcome::Decoded(Self(decoded)))
    }
}
