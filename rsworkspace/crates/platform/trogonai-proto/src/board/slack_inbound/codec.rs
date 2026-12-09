use buffa::Message as _;
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{SlackInboundEventCase, state_v1, v1};
use crate::codec::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SlackInboundStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type SlackInboundEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::SlackInboundEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", slack_inbound_event_kind)
    }
}

pub const fn slack_inbound_event_kind(event: &SlackInboundEventCase) -> &'static str {
    match event {
        SlackInboundEventCase::ReplyReceived(_) => "slack_inbound.reply_received",
        SlackInboundEventCase::ReplySettled(_) => "slack_inbound.reply_settled",
    }
}

impl EventEncode for v1::SlackInboundEvent {
    type Error = SlackInboundEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_slack_inbound_event_case)
            .ok_or(SlackInboundEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::SlackInboundEvent {
    type Error = SlackInboundEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::ReplyReceived, SlackInboundEventCase>(&event)
            .or_else(|| decode_event_case::<v1::ReplySettled, SlackInboundEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::SlackInboundEvent { event: Some(event) }))
            .map_err(SlackInboundEventPayloadError::Decode)
    }
}

impl EventType for v1::SlackInboundEvent {
    type Error = SlackInboundEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(slack_inbound_event_case_type)
            .ok_or(SlackInboundEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::SlackInboundEvent {}

impl StateSnapshot for state_v1::SlackInboundStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::SlackInboundStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::SlackInboundStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::SlackInboundStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::SlackInboundStateSnapshot {
    type Error = SlackInboundStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(SlackInboundStateSnapshotPayloadError)
    }
}

fn encode_slack_inbound_event_case(event: &SlackInboundEventCase) -> Vec<u8> {
    match event {
        SlackInboundEventCase::ReplyReceived(inner) => inner.encode_to_vec(),
        SlackInboundEventCase::ReplySettled(inner) => inner.encode_to_vec(),
    }
}

fn slack_inbound_event_case_type(event: &SlackInboundEventCase) -> &'static str {
    match event {
        SlackInboundEventCase::ReplyReceived(_) => event_type::<v1::ReplyReceived>(),
        SlackInboundEventCase::ReplySettled(_) => event_type::<v1::ReplySettled>(),
    }
}

#[cfg(test)]
mod tests;
