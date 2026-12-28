use serde::{Deserialize, Serialize};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

pub(crate) const EVENT_TYPE: &str = "trogon.teams.handoff_control.v1.Decision";

/// Durable operator decision for one handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ControlEvent {
    pub revision: u64,
    pub status: String,
    pub action: String,
    pub actor: String,
    pub reason: String,
    pub request_id: String,
    pub at_unix_ms: u64,
}

type WireError = EventPayloadError<serde_json::Error>;

impl EventIdentity for ControlEvent {}

impl EventType for ControlEvent {
    type Error = WireError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(EVENT_TYPE)
    }
}

impl EventEncode for ControlEvent {
    type Error = WireError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self).map_err(EventPayloadError::Decode)
    }
}

impl EventDecode for ControlEvent {
    type Error = WireError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if data.event_type != EVENT_TYPE {
            return Err(EventPayloadError::unknown_event_type(data.event_type));
        }
        serde_json::from_slice(data.payload)
            .map(EventDecodeOutcome::Decoded)
            .map_err(EventPayloadError::Decode)
    }
}
