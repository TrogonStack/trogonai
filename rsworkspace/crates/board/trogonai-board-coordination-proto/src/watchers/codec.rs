use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::{DeadLetterEventCase, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type};

pub type DeadLetterEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl EventEncode for v1::DeadLetterEvent {
    type Error = DeadLetterEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.event.as_ref() {
            Some(DeadLetterEventCase::DeliveryDeadLettered(inner)) => Ok(inner.encode_to_vec()),
            None => Err(DeadLetterEventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for v1::DeadLetterEvent {
    type Error = DeadLetterEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match decode_event_case::<v1::DeliveryDeadLettered, DeadLetterEventCase>(&event) {
            Some(event) => Ok(EventDecodeOutcome::Decoded(v1::DeadLetterEvent {
                event: Some(event.map_err(DeadLetterEventPayloadError::Decode)?),
            })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1::DeadLetterEvent {
    type Error = DeadLetterEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.event.as_ref() {
            Some(DeadLetterEventCase::DeliveryDeadLettered(_)) => Ok(event_type::<v1::DeliveryDeadLettered>()),
            None => Err(DeadLetterEventPayloadError::MissingEvent),
        }
    }
}

impl EventIdentity for v1::DeadLetterEvent {}
