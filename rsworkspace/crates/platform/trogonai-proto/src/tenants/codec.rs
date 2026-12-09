use buffa::Message as _;
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{TenantDefinitionsEventCase, state_v1, v1};
use crate::codec::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TenantDefinitionsStateSnapshotPayloadError(#[source] buffa::DecodeError);

#[derive(Debug, thiserror::Error)]
pub enum TenantDefinitionsDecodeError {
    #[error(transparent)]
    Protobuf(#[from] buffa::DecodeError),
    #[error(transparent)]
    LegacyJson(#[from] serde_json::Error),
}

pub type TenantDefinitionsEventPayloadError = EventPayloadError<TenantDefinitionsDecodeError>;

impl v1::TenantDefinitionsEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", tenant_definition_event_kind)
    }
}

pub const fn tenant_definition_event_kind(event: &TenantDefinitionsEventCase) -> &'static str {
    match event {
        TenantDefinitionsEventCase::DefinitionChanged(_) => "tenant.issue_definition_changed",
        TenantDefinitionsEventCase::StarterInitialized(_) => "tenant.issue_defaults_initialized",
    }
}

impl EventEncode for v1::TenantDefinitionsEvent {
    type Error = TenantDefinitionsEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_tenant_definitions_event_case)
            .ok_or(TenantDefinitionsEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::TenantDefinitionsEvent {
    type Error = TenantDefinitionsEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if let Some(legacy) = super::legacy_json::decode(event.event_type, event.payload)
            .map_err(|error| TenantDefinitionsEventPayloadError::Decode(error.into()))?
        {
            return Ok(EventDecodeOutcome::Decoded(legacy));
        }
        let Some(event) = decode_event_case::<v1::DefinitionChanged, TenantDefinitionsEventCase>(&event)
            .or_else(|| decode_event_case::<v1::StarterInitialized, TenantDefinitionsEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::TenantDefinitionsEvent { event: Some(event) }))
            .map_err(|error| TenantDefinitionsEventPayloadError::Decode(error.into()))
    }
}

impl EventType for v1::TenantDefinitionsEvent {
    type Error = TenantDefinitionsEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(tenant_definitions_event_case_type)
            .ok_or(TenantDefinitionsEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::TenantDefinitionsEvent {}

impl StateSnapshot for state_v1::TenantDefinitionsStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::TenantDefinitionsStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::TenantDefinitionsStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::TenantDefinitionsStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::TenantDefinitionsStateSnapshot {
    type Error = TenantDefinitionsStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(TenantDefinitionsStateSnapshotPayloadError)
    }
}

fn encode_tenant_definitions_event_case(event: &TenantDefinitionsEventCase) -> Vec<u8> {
    match event {
        TenantDefinitionsEventCase::DefinitionChanged(inner) => inner.encode_to_vec(),
        TenantDefinitionsEventCase::StarterInitialized(inner) => inner.encode_to_vec(),
    }
}

fn tenant_definitions_event_case_type(event: &TenantDefinitionsEventCase) -> &'static str {
    match event {
        TenantDefinitionsEventCase::DefinitionChanged(_) => event_type::<v1::DefinitionChanged>(),
        TenantDefinitionsEventCase::StarterInitialized(_) => event_type::<v1::StarterInitialized>(),
    }
}

#[cfg(test)]
mod tests;
