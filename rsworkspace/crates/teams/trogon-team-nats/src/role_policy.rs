//! JetStream persistence and host API for independent role-delegation ceilings.
//!
//! Reads always replay protected JetStream history. Snapshot buckets are
//! provisioned with the stream so the store matches repository Decider
//! conventions, but they are never consulted as authority for policy state.
//! Only a trusted host owner should append through this API.

mod api;
mod config;
mod error;
mod profile;
mod store;
mod subjects;

pub use api::{RolePolicyApi, RolePolicyDispatchError, RolePolicyView};
pub use config::RolePolicyStoreConfig;
pub use error::RolePolicyStoreError;
pub use store::RolePolicyJetStreamStore;
pub use subjects::RolePolicySubjectError;
