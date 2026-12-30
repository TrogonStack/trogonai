use clap::Subcommand;

use super::ConfigCommand;
use crate::broker::executor_authority::provisioning::ExecutorRegistrationCommand;
#[cfg(feature = "connector-authority")]
use crate::journal_series::JournalSeriesCommand;
use crate::sealing_streams::SealingStreamsCommand;
#[cfg(feature = "connector-authority")]
use crate::session_series::SessionSeriesCommand;

/// What the secrets service does other than serve releases, which it does
/// when no command is given.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum ServiceCommand {
    /// Inspects the configuration the service runs with.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Plans and enrolls one project-scoped model provider credential.
    ProviderKey {
        #[command(subcommand)]
        command: crate::provider_key::ProviderKeyCommand,
    },
    /// Issues and withdraws executor registrations with the operator's NATS identity.
    ExecutorRegistration {
        #[command(subcommand)]
        command: ExecutorRegistrationCommand,
    },
    /// Provisions the protected sealing JetStream streams with an operator NATS identity.
    SealingStreams {
        #[command(subcommand)]
        command: SealingStreamsCommand,
    },
    /// Initializes the first Session sealing generation with an operator NATS identity.
    #[cfg(feature = "connector-authority")]
    SessionSeries {
        #[command(subcommand)]
        command: SessionSeriesCommand,
    },
    /// Initializes the first provider-journal sealing generation with operator and history NATS identities.
    #[cfg(feature = "connector-authority")]
    JournalSeries {
        #[command(subcommand)]
        command: JournalSeriesCommand,
    },
}
