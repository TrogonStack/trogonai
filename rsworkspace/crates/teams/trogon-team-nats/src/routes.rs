//! Durable Decider-backed per-Team direct-message routing policy.
//!
//! Reads always replay protected JetStream history. Snapshot buckets are provisioned with the
//! stream so the store matches repository Decider conventions, but they are never consulted as
//! authority for route state. This module stores decisions only; the parent applies lead↔worker
//! pair policy under a supervisor and verifies authorization.

mod aggregate;
mod config;
mod constants;
mod decider;
mod error;
mod event;
mod store;
mod stream_id;
mod subjects;
mod team_routes;
mod types;

pub use error::RouteError;
pub use team_routes::TeamRoutes;
pub use types::{RouteCommand, RouteState};

#[cfg(test)]
mod tests;
