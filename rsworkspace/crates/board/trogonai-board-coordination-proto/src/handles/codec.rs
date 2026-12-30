use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{HandleEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct HandleStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type HandleEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::HandleEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", handle_event_kind)
    }
}

pub const fn handle_event_kind(event: &HandleEventCase) -> &'static str {
    match event {
        HandleEventCase::Reserved(_) => "handle.reserved",
        HandleEventCase::Released(_) => "handle.released",
    }
}

impl EventEncode for v1::HandleEvent {
    type Error = HandleEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_handle_event_case)
            .ok_or(HandleEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::HandleEvent {
    type Error = HandleEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::HandleReserved, HandleEventCase>(&event)
            .or_else(|| decode_event_case::<v1::HandleReleased, HandleEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::HandleEvent { event: Some(event) }))
            .map_err(HandleEventPayloadError::Decode)
    }
}

impl EventType for v1::HandleEvent {
    type Error = HandleEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(handle_event_case_type)
            .ok_or(HandleEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::HandleEvent {}

impl StateSnapshot for state_v1::HandleStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::HandleStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::HandleStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::HandleStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::HandleStateSnapshot {
    type Error = HandleStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(HandleStateSnapshotPayloadError)
    }
}

fn encode_handle_event_case(event: &HandleEventCase) -> Vec<u8> {
    match event {
        HandleEventCase::Reserved(inner) => inner.encode_to_vec(),
        HandleEventCase::Released(inner) => inner.encode_to_vec(),
    }
}

fn handle_event_case_type(event: &HandleEventCase) -> &'static str {
    match event {
        HandleEventCase::Reserved(_) => event_type::<v1::HandleReserved>(),
        HandleEventCase::Released(_) => event_type::<v1::HandleReleased>(),
    }
}

#[cfg(test)]
mod tests;
