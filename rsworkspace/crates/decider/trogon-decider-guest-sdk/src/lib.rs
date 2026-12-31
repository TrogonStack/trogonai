//! Bridges [`Decider`](trogon_decider::Decider) implementations to the Trogon WIT guest contract.

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![doc = "\n\
Guest deciders must use [`std::collections::BTreeMap`] (not `HashMap`) for any map fields: \
proto `map<>` decoded via buffa seeds a hasher that pulls `wasi:random` on wasip2.\n\
"]

mod bridge;
mod error_details;
mod replay_error;
mod snapshot;
mod snapshot_decode_error;
mod snapshot_restore_error;

pub use bridge::{
    AnyEnvelopeParts, AnyEnvelopeView, CommandBridgeError, CommandDiagnosticParts, CommandEnvelopeView,
    DecideErrorView, SnapshotPolicyTag, WritePreconditionTag, decide_command, decode_command, evolve_one,
    map_snapshot_cadence, map_write_precondition,
};
pub use error_details::ErrorDetails;
pub use replay_error::ReplayError;
pub use snapshot::{decode_snapshot, encode_current, encode_current_state, encode_snapshot, load_or_initial};
pub use snapshot_decode_error::SnapshotDecodeError;
pub use snapshot_restore_error::SnapshotRestoreError;
pub use trogon_decider_guest_macros::export_decider;
