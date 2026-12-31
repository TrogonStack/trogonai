use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::{BoardSchemaEventCase, SchemaEventCase, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type};

pub type SchemaEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl EventEncode for v1::SchemaEvent {
    type Error = SchemaEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.event.as_ref() {
            Some(SchemaEventCase::VersionRegistered(inner)) => Ok(inner.encode_to_vec()),
            None => Err(SchemaEventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for v1::SchemaEvent {
    type Error = SchemaEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match decode_event_case::<v1::SchemaVersionRegistered, SchemaEventCase>(&event) {
            Some(event) => Ok(EventDecodeOutcome::Decoded(v1::SchemaEvent {
                event: Some(event.map_err(SchemaEventPayloadError::Decode)?),
            })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1::SchemaEvent {
    type Error = SchemaEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.event.as_ref() {
            Some(SchemaEventCase::VersionRegistered(_)) => Ok(event_type::<v1::SchemaVersionRegistered>()),
            None => Err(SchemaEventPayloadError::MissingEvent),
        }
    }
}

impl EventIdentity for v1::SchemaEvent {}

impl EventEncode for v1::BoardSchemaEvent {
    type Error = SchemaEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.event.as_ref() {
            Some(BoardSchemaEventCase::Registered(inner)) => Ok(inner.encode_to_vec()),
            None => Err(SchemaEventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for v1::BoardSchemaEvent {
    type Error = SchemaEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match decode_event_case::<v1::BoardSchemaRegistered, BoardSchemaEventCase>(&event) {
            Some(event) => Ok(EventDecodeOutcome::Decoded(v1::BoardSchemaEvent {
                event: Some(event.map_err(SchemaEventPayloadError::Decode)?),
            })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1::BoardSchemaEvent {
    type Error = SchemaEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.event.as_ref() {
            Some(BoardSchemaEventCase::Registered(_)) => Ok(event_type::<v1::BoardSchemaRegistered>()),
            None => Err(SchemaEventPayloadError::MissingEvent),
        }
    }
}

impl EventIdentity for v1::BoardSchemaEvent {}
