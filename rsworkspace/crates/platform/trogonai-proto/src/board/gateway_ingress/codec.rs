use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{GatewayBindingEventCase, GatewayIngressEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct GatewayBindingStateSnapshotPayloadError(#[source] buffa::DecodeError);

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct GatewayIngressStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type GatewayBindingEventPayloadError = EventPayloadError<buffa::DecodeError>;
pub type GatewayIngressEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::GatewayBindingEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", gateway_binding_event_kind)
    }
}

impl v1::GatewayIngressEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", gateway_ingress_event_kind)
    }
}

pub const fn gateway_binding_event_kind(event: &GatewayBindingEventCase) -> &'static str {
    match event {
        GatewayBindingEventCase::LocationBound(_) => "gateway.location_bound",
        GatewayBindingEventCase::LocationUnbound(_) => "gateway.location_unbound",
    }
}

pub const fn gateway_ingress_event_kind(event: &GatewayIngressEventCase) -> &'static str {
    match event {
        GatewayIngressEventCase::PoisonRecorded(_) => "gateway.poison_recorded",
        GatewayIngressEventCase::PoisonDismissed(_) => "gateway.poison_dismissed",
        GatewayIngressEventCase::PoisonReplayed(_) => "gateway.poison_replayed",
        GatewayIngressEventCase::PoisonReplayFailed(_) => "gateway.poison_replay_failed",
        GatewayIngressEventCase::PoisonExpired(_) => "gateway.poison_expired",
        GatewayIngressEventCase::PoisonLocated(_) => "gateway.poison_located",
    }
}

impl EventEncode for v1::GatewayBindingEvent {
    type Error = GatewayBindingEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.event.as_ref() {
            Some(GatewayBindingEventCase::LocationBound(inner)) => Ok(inner.encode_to_vec()),
            Some(GatewayBindingEventCase::LocationUnbound(inner)) => Ok(inner.encode_to_vec()),
            None => Err(GatewayBindingEventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for v1::GatewayBindingEvent {
    type Error = GatewayBindingEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::GatewayLocationBound, GatewayBindingEventCase>(&event)
            .or_else(|| decode_event_case::<v1::GatewayLocationUnbound, GatewayBindingEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::GatewayBindingEvent { event: Some(event) }))
            .map_err(GatewayBindingEventPayloadError::Decode)
    }
}

impl EventType for v1::GatewayBindingEvent {
    type Error = GatewayBindingEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.event.as_ref() {
            Some(GatewayBindingEventCase::LocationBound(_)) => Ok(event_type::<v1::GatewayLocationBound>()),
            Some(GatewayBindingEventCase::LocationUnbound(_)) => Ok(event_type::<v1::GatewayLocationUnbound>()),
            None => Err(GatewayBindingEventPayloadError::MissingEvent),
        }
    }
}

impl EventIdentity for v1::GatewayBindingEvent {}

impl EventEncode for v1::GatewayIngressEvent {
    type Error = GatewayIngressEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.event.as_ref() {
            Some(GatewayIngressEventCase::PoisonRecorded(inner)) => Ok(inner.encode_to_vec()),
            Some(GatewayIngressEventCase::PoisonDismissed(inner)) => Ok(inner.encode_to_vec()),
            Some(GatewayIngressEventCase::PoisonReplayed(inner)) => Ok(inner.encode_to_vec()),
            Some(GatewayIngressEventCase::PoisonReplayFailed(inner)) => Ok(inner.encode_to_vec()),
            Some(GatewayIngressEventCase::PoisonExpired(inner)) => Ok(inner.encode_to_vec()),
            Some(GatewayIngressEventCase::PoisonLocated(inner)) => Ok(inner.encode_to_vec()),
            None => Err(GatewayIngressEventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for v1::GatewayIngressEvent {
    type Error = GatewayIngressEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::GatewayPoisonRecorded, GatewayIngressEventCase>(&event)
            .or_else(|| decode_event_case::<v1::GatewayPoisonDismissed, GatewayIngressEventCase>(&event))
            .or_else(|| decode_event_case::<v1::GatewayPoisonReplayed, GatewayIngressEventCase>(&event))
            .or_else(|| decode_event_case::<v1::GatewayPoisonReplayFailed, GatewayIngressEventCase>(&event))
            .or_else(|| decode_event_case::<v1::GatewayPoisonExpired, GatewayIngressEventCase>(&event))
            .or_else(|| decode_event_case::<v1::GatewayPoisonLocated, GatewayIngressEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::GatewayIngressEvent { event: Some(event) }))
            .map_err(GatewayIngressEventPayloadError::Decode)
    }
}

impl EventType for v1::GatewayIngressEvent {
    type Error = GatewayIngressEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.event.as_ref() {
            Some(GatewayIngressEventCase::PoisonRecorded(_)) => Ok(event_type::<v1::GatewayPoisonRecorded>()),
            Some(GatewayIngressEventCase::PoisonDismissed(_)) => Ok(event_type::<v1::GatewayPoisonDismissed>()),
            Some(GatewayIngressEventCase::PoisonReplayed(_)) => Ok(event_type::<v1::GatewayPoisonReplayed>()),
            Some(GatewayIngressEventCase::PoisonReplayFailed(_)) => Ok(event_type::<v1::GatewayPoisonReplayFailed>()),
            Some(GatewayIngressEventCase::PoisonExpired(_)) => Ok(event_type::<v1::GatewayPoisonExpired>()),
            Some(GatewayIngressEventCase::PoisonLocated(_)) => Ok(event_type::<v1::GatewayPoisonLocated>()),
            None => Err(GatewayIngressEventPayloadError::MissingEvent),
        }
    }
}

impl EventIdentity for v1::GatewayIngressEvent {}

impl StateSnapshot for state_v1::GatewayBindingStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::GatewayBindingStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::GatewayBindingStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::GatewayBindingStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::GatewayBindingStateSnapshot {
    type Error = GatewayBindingStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(GatewayBindingStateSnapshotPayloadError)
    }
}

impl StateSnapshot for state_v1::GatewayIngressStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::GatewayIngressStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::GatewayIngressStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::GatewayIngressStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::GatewayIngressStateSnapshot {
    type Error = GatewayIngressStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(GatewayIngressStateSnapshotPayloadError)
    }
}

#[cfg(test)]
mod tests;
