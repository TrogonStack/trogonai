//! Reexports production monitored Session writer composition from model-access.

pub use trogon_model_access::provider_connection::monitored_session_writer::{
    MonitoredSessionWriter, MonitoredSessionWriterError,
};

#[cfg(feature = "trusted-acp-peer")]
pub use trogon_model_access::provider_connection::monitored_session_writer::{
    HandoffRole, MonitoredHandoff, MonitoredOwnedHandoff, OwnedHandoffRole,
};

#[cfg(feature = "trusted-acp-peer")]
mod preissued_prepare;
#[cfg(feature = "trusted-acp-peer")]
pub use preissued_prepare::{ManagedHandoffWorker, RegistryHandoffError, run_registry_handoff_pair};
#[cfg(feature = "trusted-acp-peer")]
pub use trogon_model_access::provider_connection::session_rpc::ManagedRelease;

#[cfg(test)]
mod tests;
