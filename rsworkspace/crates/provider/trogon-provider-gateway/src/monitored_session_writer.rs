//! Reexports production monitored Session writer composition from model-access.

pub use trogon_model_access::provider_connection::monitored_session_writer::{
    MonitoredSessionWriter, MonitoredSessionWriterError,
};

#[cfg(feature = "trusted-acp-peer")]
pub use trogon_model_access::provider_connection::monitored_session_writer::{
    HandoffRole, MonitoredHandoff, MonitoredOwnedHandoff, OwnedHandoffRole,
};

#[cfg(test)]
mod tests;
