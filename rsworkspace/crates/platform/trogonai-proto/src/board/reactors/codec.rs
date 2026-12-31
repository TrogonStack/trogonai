use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{ReactorEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ReactorStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type ReactorEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl EventEncode for v1::ReactorEvent {
    type Error = ReactorEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_case)
            .ok_or(ReactorEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::ReactorEvent {
    type Error = ReactorEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::CommandIssued, ReactorEventCase>(&event)
            .or_else(|| decode_event_case::<v1::StepSettled, ReactorEventCase>(&event))
            .or_else(|| decode_event_case::<v1::StepFailed, ReactorEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::ReactorEvent { event: Some(event) }))
            .map_err(ReactorEventPayloadError::Decode)
    }
}

impl EventType for v1::ReactorEvent {
    type Error = ReactorEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(case_type)
            .ok_or(ReactorEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::ReactorEvent {}

impl StateSnapshot for state_v1::ReactorStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::ReactorStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::ReactorStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::ReactorStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::ReactorStateSnapshot {
    type Error = ReactorStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(ReactorStateSnapshotPayloadError)
    }
}

fn encode_case(event: &ReactorEventCase) -> Vec<u8> {
    match event {
        ReactorEventCase::Issued(inner) => inner.encode_to_vec(),
        ReactorEventCase::Settled(inner) => inner.encode_to_vec(),
        ReactorEventCase::Failed(inner) => inner.encode_to_vec(),
    }
}

fn case_type(event: &ReactorEventCase) -> &'static str {
    match event {
        ReactorEventCase::Issued(_) => event_type::<v1::CommandIssued>(),
        ReactorEventCase::Settled(_) => event_type::<v1::StepSettled>(),
        ReactorEventCase::Failed(_) => event_type::<v1::StepFailed>(),
    }
}

#[cfg(test)]
mod tests;
