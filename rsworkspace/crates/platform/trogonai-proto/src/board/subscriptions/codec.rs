use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{SubscriptionEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SubscriptionStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type SubscriptionEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::SubscriptionEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", subscription_event_kind)
    }
}

pub const fn subscription_event_kind(event: &SubscriptionEventCase) -> &'static str {
    match event {
        SubscriptionEventCase::Subscribed(_) => "subscription.subscribed",
        SubscriptionEventCase::Unsubscribed(_) => "subscription.unsubscribed",
    }
}

impl EventEncode for v1::SubscriptionEvent {
    type Error = SubscriptionEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_case)
            .ok_or(SubscriptionEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::SubscriptionEvent {
    type Error = SubscriptionEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::ThreadSubscribed, SubscriptionEventCase>(&event)
            .or_else(|| decode_event_case::<v1::ThreadUnsubscribed, SubscriptionEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::SubscriptionEvent { event: Some(event) }))
            .map_err(SubscriptionEventPayloadError::Decode)
    }
}

impl EventType for v1::SubscriptionEvent {
    type Error = SubscriptionEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(case_type)
            .ok_or(SubscriptionEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::SubscriptionEvent {}

impl StateSnapshot for state_v1::SubscriptionStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::SubscriptionStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::SubscriptionStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::SubscriptionStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::SubscriptionStateSnapshot {
    type Error = SubscriptionStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(SubscriptionStateSnapshotPayloadError)
    }
}

fn encode_case(event: &SubscriptionEventCase) -> Vec<u8> {
    match event {
        SubscriptionEventCase::Subscribed(inner) => inner.encode_to_vec(),
        SubscriptionEventCase::Unsubscribed(inner) => inner.encode_to_vec(),
    }
}

fn case_type(event: &SubscriptionEventCase) -> &'static str {
    match event {
        SubscriptionEventCase::Subscribed(_) => event_type::<v1::ThreadSubscribed>(),
        SubscriptionEventCase::Unsubscribed(_) => event_type::<v1::ThreadUnsubscribed>(),
    }
}

#[cfg(test)]
mod tests;
