use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType};
use trogon_decider_runtime::EventIdentity;

use super::ToolPermissionEvent;
use super::constants::{CONSUMED, DECIDED, REQUESTED, WITHDRAWN};
use super::events::{ToolPermissionConsumed, ToolPermissionDecided, ToolPermissionRequested, ToolPermissionWithdrawn};

pub type ToolPermissionEventPayloadError = EventPayloadError<serde_json::Error>;

impl EventIdentity for ToolPermissionEvent {}

impl EventType for ToolPermissionEvent {
    type Error = ToolPermissionEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Requested(_) => REQUESTED,
            Self::Decided(_) => DECIDED,
            Self::Withdrawn(_) => WITHDRAWN,
            Self::Consumed(_) => CONSUMED,
        })
    }
}

impl EventEncode for ToolPermissionEvent {
    type Error = ToolPermissionEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self {
            Self::Requested(event) => serde_json::to_vec(event),
            Self::Decided(event) => serde_json::to_vec(event),
            Self::Withdrawn(event) => serde_json::to_vec(event),
            Self::Consumed(event) => serde_json::to_vec(event),
        }
        .map_err(ToolPermissionEventPayloadError::Decode)
    }
}

impl EventDecode for ToolPermissionEvent {
    type Error = ToolPermissionEventPayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let event = match data.event_type {
            REQUESTED => ToolPermissionEvent::Requested(decode::<ToolPermissionRequested>(data.payload)?),
            DECIDED => ToolPermissionEvent::Decided(decode::<ToolPermissionDecided>(data.payload)?),
            WITHDRAWN => ToolPermissionEvent::Withdrawn(decode::<ToolPermissionWithdrawn>(data.payload)?),
            CONSUMED => ToolPermissionEvent::Consumed(decode::<ToolPermissionConsumed>(data.payload)?),
            other => return Err(ToolPermissionEventPayloadError::unknown_event_type(other)),
        };
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

fn decode<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, ToolPermissionEventPayloadError> {
    serde_json::from_slice(payload).map_err(ToolPermissionEventPayloadError::Decode)
}
