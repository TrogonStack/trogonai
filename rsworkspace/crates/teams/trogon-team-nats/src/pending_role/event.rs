use serde::{Deserialize, Serialize};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};

use super::constants::{ACCEPTED, ATTEMPTED, ENQUEUED, EXPIRED};
use super::types::PendingRoleRequest;

/// Ordered history of one pending private-role request.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum PendingRoleEvent {
    Enqueued(PendingRoleEnqueued),
    Attempted(PendingRoleAttempted),
    Accepted(PendingRoleAccepted),
    Expired(PendingRoleExpired),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingRoleEnqueued {
    pub revision: u64,
    pub request: PendingRoleRequestWire,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingRoleAttempted {
    pub revision: u64,
    pub attempts: u32,
    pub next_attempt_ms: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingRoleAccepted {
    pub revision: u64,
    pub message_id: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingRoleExpired {
    pub revision: u64,
}

/// Wire form of [`super::types::PendingRoleRequest`]. Digests are hex-encoded.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingRoleRequestWire {
    pub agent_id: String,
    pub agent_revision: u64,
    pub collaboration_ref: String,
    pub role_id: String,
    pub budget: u64,
    pub required_capabilities: Vec<String>,
    pub sealed_ref: String,
    pub integrity_digest: String,
    pub semantic_fingerprint: String,
    pub size: u32,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

impl PendingRoleRequestWire {
    pub(crate) fn from_request(request: &PendingRoleRequest) -> Self {
        Self {
            agent_id: request.agent_id.clone(),
            agent_revision: request.agent_revision,
            collaboration_ref: request.collaboration_ref.clone(),
            role_id: request.role_id.clone(),
            budget: request.budget,
            required_capabilities: request.required_capabilities.clone(),
            sealed_ref: request.sealed_ref.clone(),
            integrity_digest: hex::encode(&request.integrity_digest),
            semantic_fingerprint: hex::encode(&request.semantic_fingerprint),
            size: request.size,
            created_at_ms: request.created_at_ms,
            expires_at_ms: request.expires_at_ms,
        }
    }

    pub(crate) fn into_request(self) -> Result<PendingRoleRequest, ()> {
        let integrity_digest = hex::decode(self.integrity_digest).map_err(|_| ())?;
        let semantic_fingerprint = hex::decode(self.semantic_fingerprint).map_err(|_| ())?;
        Ok(PendingRoleRequest {
            agent_id: self.agent_id,
            agent_revision: self.agent_revision,
            collaboration_ref: self.collaboration_ref,
            role_id: self.role_id,
            budget: self.budget,
            required_capabilities: self.required_capabilities,
            sealed_ref: self.sealed_ref,
            integrity_digest,
            semantic_fingerprint,
            size: self.size,
            created_at_ms: self.created_at_ms,
            expires_at_ms: self.expires_at_ms,
        })
    }
}

type WireError = EventPayloadError<serde_json::Error>;

impl EventIdentity for PendingRoleEvent {}

impl EventType for PendingRoleEvent {
    type Error = WireError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Enqueued(_) => ENQUEUED,
            Self::Attempted(_) => ATTEMPTED,
            Self::Accepted(_) => ACCEPTED,
            Self::Expired(_) => EXPIRED,
        })
    }
}

impl EventEncode for PendingRoleEvent {
    type Error = WireError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self {
            Self::Enqueued(event) => serde_json::to_vec(event),
            Self::Attempted(event) => serde_json::to_vec(event),
            Self::Accepted(event) => serde_json::to_vec(event),
            Self::Expired(event) => serde_json::to_vec(event),
        }
        .map_err(EventPayloadError::Decode)
    }
}

impl EventDecode for PendingRoleEvent {
    type Error = WireError;

    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let event = match data.event_type {
            ENQUEUED => PendingRoleEvent::Enqueued(decode(data.payload)?),
            ATTEMPTED => PendingRoleEvent::Attempted(decode(data.payload)?),
            ACCEPTED => PendingRoleEvent::Accepted(decode(data.payload)?),
            EXPIRED => PendingRoleEvent::Expired(decode(data.payload)?),
            other => return Err(EventPayloadError::unknown_event_type(other)),
        };
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

fn decode<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, WireError> {
    serde_json::from_slice(payload).map_err(EventPayloadError::Decode)
}
