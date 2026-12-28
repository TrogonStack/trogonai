use super::constants::{CANCELLED, CLAIMED, COMPLETED, OFFERED, PRIVATE_OFFERED, RENEWED};
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType};
use trogon_decider_runtime::EventIdentity;

use super::WorkEvent;
use super::events::{WorkCancelled, WorkClaimed, WorkCompleted, WorkOffered, WorkPrivateOffered, WorkRenewed};

pub type WorkEventPayloadError = EventPayloadError<serde_json::Error>;

impl EventIdentity for WorkEvent {}

impl EventType for WorkEvent {
    type Error = WorkEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Offered(_) => OFFERED,
            Self::PrivateOffered(_) => PRIVATE_OFFERED,
            Self::Claimed(_) => CLAIMED,
            Self::Renewed(_) => RENEWED,
            Self::Completed(_) => COMPLETED,
            Self::Cancelled(_) => CANCELLED,
        })
    }
}

impl EventEncode for WorkEvent {
    type Error = WorkEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self {
            Self::Offered(event) => serde_json::to_vec(event),
            Self::PrivateOffered(event) => serde_json::to_vec(event),
            Self::Claimed(event) => serde_json::to_vec(event),
            Self::Renewed(event) => serde_json::to_vec(event),
            Self::Completed(event) => serde_json::to_vec(event),
            Self::Cancelled(event) => serde_json::to_vec(event),
        }
        .map_err(WorkEventPayloadError::Decode)
    }
}

impl EventDecode for WorkEvent {
    type Error = WorkEventPayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let event = match data.event_type {
            OFFERED => WorkEvent::Offered(decode::<WorkOffered>(data.payload)?),
            PRIVATE_OFFERED => WorkEvent::PrivateOffered(decode::<WorkPrivateOffered>(data.payload)?),
            CLAIMED => WorkEvent::Claimed(decode::<WorkClaimed>(data.payload)?),
            RENEWED => WorkEvent::Renewed(decode::<WorkRenewed>(data.payload)?),
            COMPLETED => WorkEvent::Completed(decode::<WorkCompleted>(data.payload)?),
            CANCELLED => WorkEvent::Cancelled(decode::<WorkCancelled>(data.payload)?),
            other => return Err(WorkEventPayloadError::unknown_event_type(other)),
        };
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

fn decode<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, WorkEventPayloadError> {
    serde_json::from_slice(payload).map_err(WorkEventPayloadError::Decode)
}
