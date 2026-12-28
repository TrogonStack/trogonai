//! Durable Decider-backed queue of pending private role requests.
//!
//! Reads always replay protected JetStream history. Snapshot buckets are provisioned with the
//! stream so the store matches repository Decider conventions, but they are never consulted as
//! authority for queue state.

mod aggregate;
mod api;
mod config;
mod constants;
mod decider;
mod error;
mod event;
mod store;
mod stream_id;
mod subjects;
mod types;

pub use api::PendingRoleRequests;
pub use error::PendingRoleError;
pub use types::{PendingRoleKey, PendingRoleRequest, PendingRoleStatus, PendingRoleView};
