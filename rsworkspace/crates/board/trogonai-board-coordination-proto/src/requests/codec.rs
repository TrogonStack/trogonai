use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{RequestEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RequestStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type RequestEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::RequestEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", request_event_kind)
    }
}

pub const fn request_event_kind(event: &RequestEventCase) -> &'static str {
    match event {
        RequestEventCase::Bound(_) => "request.bound",
    }
}

impl EventEncode for v1::RequestEvent {
    type Error = RequestEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_case)
            .ok_or(RequestEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::RequestEvent {
    type Error = RequestEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::RequestBound, RequestEventCase>(&event) else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::RequestEvent { event: Some(event) }))
            .map_err(RequestEventPayloadError::Decode)
    }
}

impl EventType for v1::RequestEvent {
    type Error = RequestEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(case_type)
            .ok_or(RequestEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::RequestEvent {}

impl StateSnapshot for state_v1::RequestStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::RequestStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::RequestStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::RequestStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::RequestStateSnapshot {
    type Error = RequestStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(RequestStateSnapshotPayloadError)
    }
}

fn encode_case(event: &RequestEventCase) -> Vec<u8> {
    match event {
        RequestEventCase::Bound(inner) => inner.encode_to_vec(),
    }
}

fn case_type(event: &RequestEventCase) -> &'static str {
    match event {
        RequestEventCase::Bound(_) => event_type::<v1::RequestBound>(),
    }
}

#[cfg(test)]
mod tests;
