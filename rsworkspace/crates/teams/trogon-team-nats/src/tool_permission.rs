//! JetStream persistence and host API for durable Team tool-permission decisions.
//!
//! Reads always replay protected JetStream history. Snapshot buckets are
//! provisioned with the stream so the store matches repository Decider
//! conventions, but they are never consulted as authority for permission state.

mod actor;
mod api;
mod config;
mod store;
mod subjects;

pub use api::SessionToolPermissions;

#[cfg(test)]
mod tests;
