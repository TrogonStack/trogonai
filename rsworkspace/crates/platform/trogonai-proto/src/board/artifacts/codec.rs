use buffa::Message as _;
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{state_v1, v1};
use crate::codec::snapshot_type as proto_snapshot_type;

pub type ArtifactEventPayloadError = EventPayloadError<buffa::DecodeError>;

#[derive(Debug, thiserror::Error)]
pub enum ArtifactsStateSnapshotPayloadError {
    #[error("artifact state snapshot codec is not implemented")]
    NotImplemented,
    #[error("{0}")]
    Decode(#[source] buffa::DecodeError),
}

impl v1::ArtifactEvent {
    pub fn kind(&self) -> &'static str {
        ""
    }
}

impl v1::ArtifactOutcome {
    pub fn kind(&self) -> &'static str {
        ""
    }

    pub fn version(&self) -> (u64, u64) {
        (0, 0)
    }
}

impl EventEncode for v1::ArtifactEvent {
    type Error = ArtifactEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Err(ArtifactEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::ArtifactEvent {
    type Error = ArtifactEventPayloadError;

    fn decode(_event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        Err(ArtifactEventPayloadError::MissingEvent)
    }
}

impl EventType for v1::ArtifactEvent {
    type Error = ArtifactEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Err(ArtifactEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::ArtifactEvent {}

impl StateSnapshot for state_v1::ArtifactsStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::ArtifactsStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::ArtifactsStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::ArtifactsStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::ArtifactsStateSnapshot {
    type Error = ArtifactsStateSnapshotPayloadError;

    fn decode(_payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Err(ArtifactsStateSnapshotPayloadError::NotImplemented)
    }
}

pub const fn artifact_event_kind(_event: &super::ArtifactOutcomeCase) -> &'static str {
    ""
}

#[cfg(test)]
mod tests;
