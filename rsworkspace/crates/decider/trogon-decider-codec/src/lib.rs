#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Codec contracts between domain types and the bytes a store keeps for them.
//!
//! These traits live apart from `trogon-decider` and `trogon-decider-runtime`,
//! which re-export them, so a crate of generated protobuf types can implement
//! them without being rebuilt when decision or execution logic changes.

mod event_decode;
mod event_encode;
#[cfg(feature = "persistence")]
mod event_id;
#[cfg(feature = "persistence")]
mod event_identity;
mod event_payload_error;
mod event_type;
#[cfg(feature = "protobuf")]
pub mod protobuf;
mod snapshot_payload_decode;
mod snapshot_payload_encode;
#[cfg(feature = "persistence")]
mod snapshot_type;
mod state_snapshot;

pub use event_decode::{EventData, EventDecode};
pub use event_encode::EventEncode;
#[cfg(feature = "persistence")]
pub use event_id::EventId;
#[cfg(feature = "persistence")]
pub use event_identity::EventIdentity;
pub use event_payload_error::EventPayloadError;
pub use event_type::EventType;
pub use snapshot_payload_decode::{SnapshotPayloadData, SnapshotPayloadDecode};
pub use snapshot_payload_encode::SnapshotPayloadEncode;
#[cfg(feature = "persistence")]
pub use snapshot_type::{InvalidSnapshotTypeNameError, SnapshotType, SnapshotTypeName};
pub use state_snapshot::{SnapshotRestoreError, StateSnapshot};
