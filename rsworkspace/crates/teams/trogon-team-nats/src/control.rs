//! Durable Decider-backed operator controls for peer handoffs.
//!
//! Reads always replay protected JetStream history. Snapshot buckets are provisioned with the
//! stream so the store matches repository Decider conventions, but they are never consulted as
//! authority for control state.

mod action;
mod aggregate;
mod config;
mod constants;
mod controls;
mod decider;
mod error;
mod event;
mod store;
mod stream_id;
mod subjects;
mod types;

#[cfg(test)]
mod tests;

pub use controls::HandoffControls;
pub use error::ControlError;
pub use types::{ControlCommand, ControlDecision, ControlHistoryPage, ControlState};
