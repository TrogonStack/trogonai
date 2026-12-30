//! Production operator configuration and connection boot for
//! [`HandoffJournalConnections`](trogon_model_access::provider_connection::monitored_journal::HandoffJournalConnections).
//!
//! Operators supply nine dedicated authenticated TLS identities (monitor,
//! lease and protected storage for sender, recipient and recovery). The host
//! supplies the approved workers and two issuer public keys. Tenant and
//! runtime services are derived from each worker's Session scope, Session
//! lease tenant and outcome writer. Store and writer permission are derived
//! from the holder role. This module never loads business state from files and
//! never prints secret material.

mod bind;
mod boot;
mod config;
mod constants;
mod error;
mod identity;
mod nats;
mod pins;
mod run;
mod wire;

#[cfg(test)]
mod tests;

pub use boot::HandoffJournalBoot;
pub use config::HandoffJournalConfig;
pub use error::HandoffJournalConfigError;
pub use pins::{HandoffJournalHolder, HandoffJournalPins, JournalIssuers};
pub use run::{ConfiguredJournalHandoffError, run_configured_handoff, run_deployed_handoff};
