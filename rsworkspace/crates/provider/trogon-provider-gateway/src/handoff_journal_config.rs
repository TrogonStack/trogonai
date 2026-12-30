//! Production operator configuration and connection boot for
//! [`HandoffJournalConnections`](trogon_model_access::provider_connection::monitored_journal::HandoffJournalConnections).
//!
//! Operators supply nine dedicated authenticated TLS identities (monitor,
//! lease and protected storage for sender, recipient and recovery). The host
//! supplies the tenant and runtime principals. Store and writer permission are
//! derived from the holder role. This module never loads business state from
//! files and never prints secret material.

mod boot;
mod config;
mod constants;
mod error;
mod identity;
mod nats;
mod pins;
mod wire;

#[cfg(test)]
mod tests;

pub use boot::HandoffJournalBoot;
pub use config::HandoffJournalConfig;
pub use error::HandoffJournalConfigError;
pub use pins::{HandoffJournalHolder, HandoffJournalPins};
