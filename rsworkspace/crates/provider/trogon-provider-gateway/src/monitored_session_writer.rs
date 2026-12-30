//! Reexports production monitored Session writer composition from model-access.

pub use trogon_model_access::provider_connection::monitored_session_writer::{
    MonitoredSessionWriter, MonitoredSessionWriterError,
};

#[cfg(feature = "trusted-acp-peer")]
pub use trogon_model_access::provider_connection::monitored_session_writer::{
    HandoffRole, HandoffWorkerDeployment, JournaledHandoffWorker, ManagedHandoffHost, ManagedHandoffWorker,
    MonitoredHandoff, MonitoredOwnedHandoff, OwnedHandoffRole, RegistryHandoffError, open_handoff_workers,
    run_journaled_registry_handoff_pair, run_registry_handoff_pair,
};

#[cfg(feature = "trusted-acp-peer")]
pub use trogon_model_access::provider_connection::monitored_journal::{HandoffJournalConnections, JournalConnections};
#[cfg(feature = "trusted-acp-peer")]
pub use trogon_model_access::provider_connection::session_rpc::{
    ManagedRelease, RegistryHandoffRecipient, RegistryHandoffSender,
};

#[cfg(test)]
mod tests;
