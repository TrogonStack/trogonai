//! JetStream persistence and host API for durable Team Session input.
//!
//! Reads always replay protected JetStream history. Snapshot buckets are
//! provisioned with the stream so the store matches repository Decider
//! conventions, but they are never consulted as authority for input state.

mod api;
mod config;
mod store;
mod subjects;

pub use api::SessionInputs;

#[cfg(test)]
mod tests;
