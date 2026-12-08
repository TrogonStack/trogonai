use buffa::Message as _;
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName, StateSnapshot,
};

use super::{ViewCatalogEventCase, state_v1, v1};
use crate::codec::{decode_event_case, event_type, snapshot_type as proto_snapshot_type};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ViewCatalogStateSnapshotPayloadError(#[source] buffa::DecodeError);

pub type ViewCatalogEventPayloadError = EventPayloadError<buffa::DecodeError>;

impl v1::ViewCatalogEvent {
    /// Stable public kind string used by projections.
    pub fn kind(&self) -> &'static str {
        self.event.as_ref().map_or("", view_catalog_event_kind)
    }
}

pub const fn view_catalog_event_kind(event: &ViewCatalogEventCase) -> &'static str {
    match event {
        ViewCatalogEventCase::Saved(_) => "view.saved",
        ViewCatalogEventCase::Removed(_) => "view.removed",
        ViewCatalogEventCase::PinsReplaced(_) => "view.pins_replaced",
        ViewCatalogEventCase::Imported(_) => "view.imported",
    }
}

impl EventEncode for v1::ViewCatalogEvent {
    type Error = ViewCatalogEventPayloadError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.event
            .as_ref()
            .map(encode_case)
            .ok_or(ViewCatalogEventPayloadError::MissingEvent)
    }
}

impl EventDecode for v1::ViewCatalogEvent {
    type Error = ViewCatalogEventPayloadError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(event) = decode_event_case::<v1::ViewSaved, ViewCatalogEventCase>(&event)
            .or_else(|| decode_event_case::<v1::ViewRemoved, ViewCatalogEventCase>(&event))
            .or_else(|| decode_event_case::<v1::ViewPinsReplaced, ViewCatalogEventCase>(&event))
            .or_else(|| decode_event_case::<v1::ViewCatalogImported, ViewCatalogEventCase>(&event))
        else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        event
            .map(|event| EventDecodeOutcome::Decoded(v1::ViewCatalogEvent { event: Some(event) }))
            .map_err(ViewCatalogEventPayloadError::Decode)
    }
}

impl EventType for v1::ViewCatalogEvent {
    type Error = ViewCatalogEventPayloadError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.event
            .as_ref()
            .map(case_type)
            .ok_or(ViewCatalogEventPayloadError::MissingEvent)
    }
}

impl EventIdentity for v1::ViewCatalogEvent {}

impl StateSnapshot for state_v1::ViewCatalogStateSnapshot {
    type Payload = Self;
}

impl AsRef<Self> for state_v1::ViewCatalogStateSnapshot {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for state_v1::ViewCatalogStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        proto_snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for state_v1::ViewCatalogStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for state_v1::ViewCatalogStateSnapshot {
    type Error = ViewCatalogStateSnapshotPayloadError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(payload.payload).map_err(ViewCatalogStateSnapshotPayloadError)
    }
}

fn encode_case(event: &ViewCatalogEventCase) -> Vec<u8> {
    match event {
        ViewCatalogEventCase::Saved(inner) => inner.encode_to_vec(),
        ViewCatalogEventCase::Removed(inner) => inner.encode_to_vec(),
        ViewCatalogEventCase::PinsReplaced(inner) => inner.encode_to_vec(),
        ViewCatalogEventCase::Imported(inner) => inner.encode_to_vec(),
    }
}

fn case_type(event: &ViewCatalogEventCase) -> &'static str {
    match event {
        ViewCatalogEventCase::Saved(_) => event_type::<v1::ViewSaved>(),
        ViewCatalogEventCase::Removed(_) => event_type::<v1::ViewRemoved>(),
        ViewCatalogEventCase::PinsReplaced(_) => event_type::<v1::ViewPinsReplaced>(),
        ViewCatalogEventCase::Imported(_) => event_type::<v1::ViewCatalogImported>(),
    }
}

#[cfg(test)]
mod tests;
