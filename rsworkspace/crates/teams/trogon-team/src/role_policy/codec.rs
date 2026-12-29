use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType};
use trogon_decider_runtime::EventIdentity;

use super::RolePolicyEvent;
use super::constants::{CEILING_PUBLISHED, CEILING_REVOKED, ROLE_GRANTED, ROLE_REDUCED, ROLE_REVOKED};
use super::events::{
    OperatorRoleGranted, OperatorRoleReduced, OperatorRoleRevoked, RoleCeilingPublished, RoleCeilingRevoked,
};

pub type RolePolicyEventPayloadError = EventPayloadError<serde_json::Error>;

impl EventIdentity for RolePolicyEvent {}

impl EventType for RolePolicyEvent {
    type Error = RolePolicyEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::CeilingPublished(_) => CEILING_PUBLISHED,
            Self::RoleGranted(_) => ROLE_GRANTED,
            Self::RoleReduced(_) => ROLE_REDUCED,
            Self::RoleRevoked(_) => ROLE_REVOKED,
            Self::CeilingRevoked(_) => CEILING_REVOKED,
        })
    }
}

impl EventEncode for RolePolicyEvent {
    type Error = RolePolicyEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self {
            Self::CeilingPublished(event) => serde_json::to_vec(event),
            Self::RoleGranted(event) => serde_json::to_vec(event),
            Self::RoleReduced(event) => serde_json::to_vec(event),
            Self::RoleRevoked(event) => serde_json::to_vec(event),
            Self::CeilingRevoked(event) => serde_json::to_vec(event),
        }
        .map_err(RolePolicyEventPayloadError::Decode)
    }
}

impl EventDecode for RolePolicyEvent {
    type Error = RolePolicyEventPayloadError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let event = match data.event_type {
            CEILING_PUBLISHED => RolePolicyEvent::CeilingPublished(decode::<RoleCeilingPublished>(data.payload)?),
            ROLE_GRANTED => RolePolicyEvent::RoleGranted(decode::<OperatorRoleGranted>(data.payload)?),
            ROLE_REDUCED => RolePolicyEvent::RoleReduced(decode::<OperatorRoleReduced>(data.payload)?),
            ROLE_REVOKED => RolePolicyEvent::RoleRevoked(decode::<OperatorRoleRevoked>(data.payload)?),
            CEILING_REVOKED => RolePolicyEvent::CeilingRevoked(decode::<RoleCeilingRevoked>(data.payload)?),
            other => return Err(RolePolicyEventPayloadError::unknown_event_type(other)),
        };
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

fn decode<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, RolePolicyEventPayloadError> {
    serde_json::from_slice(payload).map_err(RolePolicyEventPayloadError::Decode)
}
