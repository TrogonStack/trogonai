use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{ScheduleEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ScheduleStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type ScheduleEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::ScheduleEvent {
    /// Stable public kind string used by feeds and API projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", schedule_event_kind)
    }
}

pub const fn schedule_event_kind(event: &ScheduleEventCase) -> &'static str {
    match event {
        ScheduleEventCase::Created(_) => "schedule.created",
        ScheduleEventCase::Started(_) => "schedule.started",
        ScheduleEventCase::Delivered(_) => "schedule.delivered",
        ScheduleEventCase::Canceled(_) | ScheduleEventCase::VercelCanceled(_) => "schedule.canceled",
        ScheduleEventCase::AccessRevoked(_) => "schedule.access_revoked",
    }
}

impl EventEncode for v1::ScheduleEvent {
    type Error = ScheduleEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_schedule_event_case)
            .ok_or(ScheduleEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::ScheduleEvent {
    type Error = ScheduleEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        match decode_schedule_event_case(event)? {
            Some(event) => Ok(EventDecodeOutcome::Decoded(v1::ScheduleEvent { event: Some(event) })),
            None => Ok(EventDecodeOutcome::Skipped),
        }
    }
}

impl EventType for v1::ScheduleEvent {
    type Error = ScheduleEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(schedule_event_case_type)
            .ok_or(ScheduleEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::ScheduleEvent {}

impl StateSnapshot for state_v1::ScheduleStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::ScheduleStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::ScheduleStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::ScheduleStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::ScheduleStateSnapshot {
    type Error = ScheduleStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(ScheduleStateSnapshotPayloadError)
    }
}

fn encode_schedule_event_case(event: &ScheduleEventCase) -> Vec<u8> {
    match event {
        ScheduleEventCase::Created(inner) => inner.encode_to_vec(),
        ScheduleEventCase::Started(inner) => inner.encode_to_vec(),
        ScheduleEventCase::Delivered(inner) => inner.encode_to_vec(),
        ScheduleEventCase::Canceled(inner) => inner.encode_to_vec(),
        ScheduleEventCase::VercelCanceled(inner) => inner.encode_to_vec(),
        ScheduleEventCase::AccessRevoked(inner) => inner.encode_to_vec(),
    }
}

fn decode_schedule_event_case(event: EventData<'_>) -> Result<Option<ScheduleEventCase>, ScheduleEventPayloadError> {
    let Some(event) = decode_event_case::<v1::Created, ScheduleEventCase>(&event)
        .or_else(|| decode_event_case::<v1::Started, ScheduleEventCase>(&event))
        .or_else(|| decode_event_case::<v1::Delivered, ScheduleEventCase>(&event))
        .or_else(|| decode_event_case::<v1::Canceled, ScheduleEventCase>(&event))
        .or_else(|| decode_event_case::<v1::VercelCanceled, ScheduleEventCase>(&event))
        .or_else(|| decode_event_case::<v1::AccessRevoked, ScheduleEventCase>(&event))
    else {
        return Ok(None);
    };

    event.map(Some).map_err(ScheduleEventPayloadError::Decode)
}

fn schedule_event_case_type(event: &ScheduleEventCase) -> &'static str {
    match event {
        ScheduleEventCase::Created(_) => event_type::<v1::Created>(),
        ScheduleEventCase::Started(_) => event_type::<v1::Started>(),
        ScheduleEventCase::Delivered(_) => event_type::<v1::Delivered>(),
        ScheduleEventCase::Canceled(_) => event_type::<v1::Canceled>(),
        ScheduleEventCase::VercelCanceled(_) => event_type::<v1::VercelCanceled>(),
        ScheduleEventCase::AccessRevoked(_) => event_type::<v1::AccessRevoked>(),
    }
}

#[cfg(test)]
mod tests;
