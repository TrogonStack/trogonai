use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType};
use trogon_decider_runtime::EventIdentity;

use super::InputEvent;
use super::constants::{ANSWERED, REQUESTED, WITHDRAWN};
use super::events::{InputAnswered, InputRequested, InputWithdrawn};

pub type InputEventPayloadError = EventPayloadError<serde_json::Error>;

impl EventIdentity for InputEvent {}

impl EventType for InputEvent {
    type Error = InputEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Requested(_) => REQUESTED,
            Self::Answered(_) => ANSWERED,
            Self::Withdrawn(_) => WITHDRAWN,
        })
    }
}

impl EventEncode for InputEvent {
    type Error = InputEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self {
            Self::Requested(event) => serde_json::to_vec(event),
            Self::Answered(event) => serde_json::to_vec(event),
            Self::Withdrawn(event) => serde_json::to_vec(event),
        }
        .map_err(InputEventPayloadError::Decode)
    }
}

impl EventDecode for InputEvent {
    type Error = InputEventPayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let event = match data.event_type {
            REQUESTED => InputEvent::Requested(decode::<InputRequested>(data.payload)?),
            ANSWERED => InputEvent::Answered(decode::<InputAnswered>(data.payload)?),
            WITHDRAWN => InputEvent::Withdrawn(decode::<InputWithdrawn>(data.payload)?),
            other => return Err(InputEventPayloadError::unknown_event_type(other)),
        };
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

fn decode<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, InputEventPayloadError> {
    serde_json::from_slice(payload).map_err(InputEventPayloadError::Decode)
}
