use buffa::Message as _;
use trogon_decider_codec::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{UploadEventCase, state_v1, v1};
use trogon_decider_codec::protobuf::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UploadStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type UploadEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::UploadEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", upload_event_kind)
    }
}

pub const fn upload_event_kind(event: &UploadEventCase) -> &'static str {
    match event {
        UploadEventCase::Started(_) => "upload.started",
        UploadEventCase::Selected(_) => "upload.payload_selected",
        UploadEventCase::Finished(_) => "upload.finished",
    }
}

impl EventEncode for v1::UploadEvent {
    type Error = UploadEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_case)
            .ok_or(UploadEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::UploadEvent {
    type Error = UploadEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::UploadStarted, UploadEventCase>(&event)
            .or_else(|| decode_event_case::<v1::PayloadSelected, UploadEventCase>(&event))
            .or_else(|| decode_event_case::<v1::UploadFinished, UploadEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::UploadEvent { event: Some(event) }))
            .map_err(UploadEventPayloadError::Decode)
    }
}

impl EventType for v1::UploadEvent {
    type Error = UploadEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(case_type)
            .ok_or(UploadEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::UploadEvent {}

impl StateSnapshot for state_v1::UploadStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::UploadStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::UploadStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::UploadStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::UploadStateSnapshot {
    type Error = UploadStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(UploadStateSnapshotPayloadError)
    }
}

fn encode_case(event: &UploadEventCase) -> Vec<u8> {
    match event {
        UploadEventCase::Started(inner) => inner.encode_to_vec(),
        UploadEventCase::Selected(inner) => inner.encode_to_vec(),
        UploadEventCase::Finished(inner) => inner.encode_to_vec(),
    }
}

fn case_type(event: &UploadEventCase) -> &'static str {
    match event {
        UploadEventCase::Started(_) => event_type::<v1::UploadStarted>(),
        UploadEventCase::Selected(_) => event_type::<v1::PayloadSelected>(),
        UploadEventCase::Finished(_) => event_type::<v1::UploadFinished>(),
    }
}

#[cfg(test)]
mod tests;
