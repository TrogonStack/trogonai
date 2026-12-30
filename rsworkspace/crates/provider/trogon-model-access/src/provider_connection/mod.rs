//! Provider Connection domain and its native credential release adapter.
//!
//! Dispatch authenticates and authorizes the caller, resolves and verifies the
//! trusted validation receipt, and enforces the positive expected revision on
//! every command after registration. The decider only sees the resulting typed
//! facts; it performs no provider I/O, secret resolution, or clock reads.

pub mod anthropic;
mod authentication;
pub mod bedrock;
pub mod chat_completions;
pub mod commands;
mod constants;
pub mod credential_release;
pub mod custody_inventory;
pub mod google;
pub mod google_vertex;
pub mod history;
mod managed_route;
pub mod management;
mod messages;
mod model_date;
#[cfg(any(test, feature = "session-monitor"))]
pub mod monitored_journal;
#[cfg(any(test, feature = "session-monitor"))]
pub mod monitored_session_writer;
pub mod session_rpc;
pub mod session_writer;
pub mod settings_rpc;
pub mod transport;
pub mod validation;

pub use authentication::{RefusedAuthenticationError, executable_authentication};
pub use managed_route::configuration_supports_scheme;
pub use validation::issuer as validator;

#[cfg(test)]
mod tests;
