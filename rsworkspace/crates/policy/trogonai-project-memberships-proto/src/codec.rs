//! Event and snapshot codecs for the project membership stream.

use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType, StateSnapshot,
};
use trogon_decider_codec::{
    EventIdentity, InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode,
    SnapshotType, SnapshotTypeName,
};

use super::{ProjectMembershipEventCase, state_v1alpha1, v1alpha1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type};

/// Why a project membership event payload could not be encoded or decoded.
pub type ProjectMembershipEventPayloadError = EventPayloadError<buffa::DecodeError>;

/// Why a project membership state snapshot payload could not be decoded.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ProjectMembershipStateSnapshotPayloadError(#[source] buffa::DecodeError);

macro_rules! variants {
    ($($variant:ident),+ $(,)?) => {
        impl EventEncode for v1alpha1::ProjectMembershipEvent {
            type Error = ProjectMembershipEventPayloadError;

            fn encode(&self) -> Result<Vec<u8>, Self::Error> {
                match self.event.as_ref().ok_or(ProjectMembershipEventPayloadError::MissingEvent)? {
                    $(ProjectMembershipEventCase::$variant(inner) => Ok(inner.encode_to_vec()),)+
                }
            }
        }

        impl EventDecode for v1alpha1::ProjectMembershipEvent {
            type Error = ProjectMembershipEventPayloadError;

            fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
                let mut decoded: Option<Result<ProjectMembershipEventCase, buffa::DecodeError>> = None;
                $(
                    if decoded.is_none() {
                        decoded = decode_event_case::<v1alpha1::$variant, ProjectMembershipEventCase>(&event);
                    }
                )+
                let Some(decoded) = decoded else {
                    return Ok(EventDecodeOutcome::Skipped);
                };
                let case = decoded.map_err(ProjectMembershipEventPayloadError::Decode)?;
                Ok(EventDecodeOutcome::Decoded(v1alpha1::ProjectMembershipEvent { event: Some(case) }))
            }
        }

        impl EventType for v1alpha1::ProjectMembershipEvent {
            type Error = ProjectMembershipEventPayloadError;

            fn event_type(&self) -> Result<&'static str, Self::Error> {
                match self.event.as_ref().ok_or(ProjectMembershipEventPayloadError::MissingEvent)? {
                    $(ProjectMembershipEventCase::$variant(_) => Ok(event_type::<v1alpha1::$variant>()),)+
                }
            }
        }

        impl EventIdentity for v1alpha1::ProjectMembershipEvent {}
    };
}

variants!(ProjectMembershipEstablished, ProjectRoleGranted, ProjectRoleRevoked);

impl StateSnapshot for state_v1alpha1::ProjectMembershipState {
    type Payload = Self;
}

impl AsRef<Self> for state_v1alpha1::ProjectMembershipState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1alpha1::ProjectMembershipState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1alpha1::ProjectMembershipState {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1alpha1::ProjectMembershipState {
    type Error = ProjectMembershipStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(ProjectMembershipStateSnapshotPayloadError)
    }
}

#[cfg(test)]
mod tests;
