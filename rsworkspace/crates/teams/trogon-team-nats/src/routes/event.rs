use serde::{Deserialize, Serialize};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::constants::EVENT_TYPE;

/// Durable direct-message routing decision for one Team.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RouteEvent {
    pub revision: u64,
    pub project: String,
    pub team: String,
    // An explicit null selects mesh. A missing field must never widen access.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub supervisor: Option<String>,
    pub actor: String,
    pub request_id: String,
    pub at_unix_ms: u64,
}

type WireError = EventPayloadError<serde_json::Error>;

impl EventIdentity for RouteEvent {}

impl EventType for RouteEvent {
    type Error = WireError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(EVENT_TYPE)
    }
}

impl EventEncode for RouteEvent {
    type Error = WireError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self).map_err(EventPayloadError::Decode)
    }
}

impl EventDecode for RouteEvent {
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
