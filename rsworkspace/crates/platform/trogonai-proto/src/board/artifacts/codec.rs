use buffa::Message as _;
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::legacy_json::LegacyArtifactEventError;
use super::{ArtifactOutcomeCase, state_v1, v1};
use crate::codec::{event_type, snapshot_type as proto_snapshot_type};

pub type ArtifactEventPayloadError = EventPayloadError<ArtifactEventDecodeError>;

/// A stored artifact event payload could not be read in either supported encoding.
#[derive(Debug, thiserror::Error)]
pub enum ArtifactEventDecodeError {
    #[error("{0}")]
    Protobuf(#[source] buffa::DecodeError),
    #[error("{0}")]
    LegacyJson(#[source] LegacyArtifactEventError),
}

#[derive(Debug, thiserror::Error)]
pub enum ArtifactsStateSnapshotPayloadError {
    #[error("{0}")]
    Decode(#[source] buffa::DecodeError),
}

impl v1::ArtifactEvent {
    /// Stable public kind string used by feeds and API projections.
    pub fn kind(&self) -> Result<&'static str, ArtifactEventPayloadError> {
        self.outcome
            .as_option()
            .ok_or(ArtifactEventPayloadError::MissingEvent)?
            .kind()
    }

    /// An outcome wrapper without a concrete transition is as empty as no wrapper at all.
    fn has_transition(&self) -> bool {
        self.outcome
            .as_option()
            .is_some_and(|outcome| outcome.outcome.is_some())
    }
}

impl v1::ArtifactOutcome {
    /// Stable public kind string for the concrete artifact transition.
    pub fn kind(&self) -> Result<&'static str, ArtifactEventPayloadError> {
        self.outcome
            .as_ref()
            .map(artifact_event_kind)
            .ok_or(ArtifactEventPayloadError::MissingEvent)
    }

    /// Artifact number and revision accepted by this transition.
    pub fn version(&self) -> Result<(u64, u64), ArtifactEventPayloadError> {
        match self.outcome.as_ref() {
            Some(ArtifactOutcomeCase::Saved(artifact)) => Ok((artifact.number, artifact.revision)),
            Some(ArtifactOutcomeCase::Deleted(deleted)) => Ok((deleted.number, deleted.revision)),
            Some(ArtifactOutcomeCase::Moved(moved)) => Ok((moved.number, moved.revision)),
            Some(ArtifactOutcomeCase::TransferFenced(_) | ArtifactOutcomeCase::TransferReleased(_)) | None => {
                Err(ArtifactEventPayloadError::MissingEvent)
            }
        }
    }
}

impl EventEncode for v1::ArtifactEvent {
    type Error = ArtifactEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        if !self.has_transition() {
            return Err(ArtifactEventPayloadError::MissingEvent);
        }
        Ok(self.encode_to_vec())
    }
}

impl EventDecode for v1::ArtifactEvent {
    type Error = ArtifactEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if let Some(legacy) = super::legacy_json::decode_event(event.event_type, event.payload) {
            return legacy
                .map(EventDecodeOutcome::Decoded)
                .map_err(|error| ArtifactEventPayloadError::Decode(ArtifactEventDecodeError::LegacyJson(error)));
        }
        if ![
            event_type::<Self>(),
            event_type::<v1::ArtifactTransferFenced>(),
            event_type::<v1::ArtifactTransferReleased>(),
        ]
        .contains(&event.event_type)
        {
            return Ok(EventDecodeOutcome::Skipped);
        }
        let decoded = Self::decode_from_slice(event.payload)
            .map_err(|error| ArtifactEventPayloadError::Decode(ArtifactEventDecodeError::Protobuf(error)))?;
        if !decoded.has_transition() {
            return Err(ArtifactEventPayloadError::MissingEvent);
        }
        if decoded.event_type()? != event.event_type {
            return Err(ArtifactEventPayloadError::unknown_event_type(event.event_type));
        }
        Ok(EventDecodeOutcome::Decoded(decoded))
    }
}

impl EventType for v1::ArtifactEvent {
    type Error = ArtifactEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        if !self.has_transition() {
            return Err(ArtifactEventPayloadError::MissingEvent);
        }
        Ok(match self.outcome.outcome.as_ref() {
            Some(ArtifactOutcomeCase::TransferFenced(_)) => event_type::<v1::ArtifactTransferFenced>(),
            Some(ArtifactOutcomeCase::TransferReleased(_)) => event_type::<v1::ArtifactTransferReleased>(),
            _ => event_type::<Self>(),
        })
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

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(ArtifactsStateSnapshotPayloadError::Decode)
    }
}

pub const fn artifact_event_kind(event: &ArtifactOutcomeCase) -> &'static str {
    match event {
        ArtifactOutcomeCase::Saved(artifact) if artifact.revision == 1 => "issue.artifact_created",
        ArtifactOutcomeCase::Saved(_) => "issue.artifact_updated",
        ArtifactOutcomeCase::Deleted(_) => "issue.artifact_deleted",
        ArtifactOutcomeCase::TransferFenced(_) => "issue.artifacts_transfer_fenced",
        ArtifactOutcomeCase::TransferReleased(_) => "issue.artifacts_transfer_released",
        ArtifactOutcomeCase::Moved(_) => "issue.artifact_moved",
    }
}

#[cfg(test)]
mod tests;
