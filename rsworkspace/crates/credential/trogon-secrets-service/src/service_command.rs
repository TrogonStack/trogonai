use clap::Subcommand;

use super::ConfigCommand;
use crate::broker::executor_authority::provisioning::ExecutorRegistrationCommand;
use crate::sealing_streams::SealingStreamsCommand;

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
}
