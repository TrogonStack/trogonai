//! Codec building blocks for protobuf messages, which name themselves.

use crate::EventData;
#[cfg(feature = "persistence")]
use crate::{InvalidSnapshotTypeNameError, SnapshotTypeName};

/// Decodes `event` as `Case` when its type names `Payload`, or returns `None`.
pub fn decode_event_case<Payload, Case>(event: &EventData<'_>) -> Option<Result<Case, buffa::DecodeError>>
where
    Payload: buffa::Message + buffa::MessageName,
    Case: From<Payload>,
{
    (event.event_type == Payload::FULL_NAME).then(|| Payload::decode_from_slice(event.payload).map(Case::from))
}

/// Returns the full protobuf name an event of type `Payload` is stored under.
pub const fn event_type<Payload>() -> &'static str
where
    Payload: buffa::MessageName,
{
    Payload::FULL_NAME
}

/// Returns the full protobuf name a snapshot of type `Payload` is stored under.
#[cfg(feature = "persistence")]
pub fn snapshot_type<Payload>() -> Result<SnapshotTypeName, InvalidSnapshotTypeNameError>
where
    Payload: buffa::MessageName,
{
    SnapshotTypeName::new(Payload::FULL_NAME)
}
