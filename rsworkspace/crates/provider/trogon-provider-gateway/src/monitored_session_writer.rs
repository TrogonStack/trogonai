//! Reexports production monitored Session writer composition from model-access.

pub use trogon_model_access::provider_connection::monitored_session_writer::{
    MonitoredSessionWriter, MonitoredSessionWriterError,
};

#[cfg(feature = "trusted-acp-peer")]
pub use trogon_model_access::provider_connection::monitored_session_writer::{
    HandoffRole, MonitoredHandoff, MonitoredOwnedHandoff, OwnedHandoffRole,
};

#[cfg(feature = "trusted-acp-peer")]
mod journaled_pair;
#[cfg(feature = "trusted-acp-peer")]
mod preissued_prepare;
#[cfg(feature = "trusted-acp-peer")]
pub use journaled_pair::{JournaledHandoffWorker, ManagedHandoffHost, run_journaled_registry_handoff_pair};
#[cfg(feature = "trusted-acp-peer")]
pub use preissued_prepare::{ManagedHandoffWorker, RegistryHandoffError, run_registry_handoff_pair};
#[cfg(feature = "trusted-acp-peer")]
pub use trogon_model_access::provider_connection::monitored_journal::{HandoffJournalConnections, JournalConnections};
#[cfg(feature = "trusted-acp-peer")]
pub use trogon_model_access::provider_connection::session_rpc::{
    ManagedRelease, RegistryHandoffRecipient, RegistryHandoffSender,
};

#[cfg(test)]
mod tests;
