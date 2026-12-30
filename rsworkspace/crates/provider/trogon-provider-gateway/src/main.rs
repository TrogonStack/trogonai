#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

#[cfg(test)]
use trogon_model_access::test_registration;

mod activation;
mod claude;
mod cli;
mod config;
mod connection_approval;
mod connection_status;
mod console;
mod constants;
mod credential_directory;
mod error;
#[cfg(feature = "trusted-acp-peer")]
mod handoff_journal_check;
#[cfg(feature = "trusted-acp-peer")]
mod handoff_journal_export;
mod model_request;
mod provider_connection_cli;
mod registration;
mod revocation;
mod server;
mod session_approval;
mod session_approval_config;
mod settings_rpc;
mod telemetry;
#[cfg(test)]
mod test_gateway_history;
mod validation;

use clap::Parser;
use trogon_std::env::SystemEnv;
use trogon_std::fs::SystemFs;

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> Result<(), error::Error> {
    let cli = cli::Cli::parse();
    if let Some(command) = cli.command {
        let skip_telemetry = match &command {
            cli::Command::SessionApprovalConfig { .. }
            | cli::Command::SessionApproval(_)
            | cli::Command::SessionWorkerCheck(_)
            | cli::Command::SessionAssignmentCheck(_)
            | cli::Command::SessionHandoffCheck(_)
            | cli::Command::ServeClaude { .. }
            | cli::Command::ServeLlm { .. } => true,
            #[cfg(feature = "trusted-acp-peer")]
            cli::Command::HandoffJournalCheck(_) | cli::Command::HandoffJournalConfig(_) => true,
            _ => false,
        };
        if !skip_telemetry {
            init_runtime();
        }
        let result: Result<(), error::Error> = match command {
            #[cfg(feature = "trusted-acp-peer")]
            cli::Command::HandoffJournalConfig(args) => return handoff_journal_export::run(args).map_err(Into::into),
            #[cfg(feature = "trusted-acp-peer")]
            cli::Command::HandoffJournalCheck(args) => {
                trogon_std::tls::install_default_crypto_provider();
                return handoff_journal_check::run(args).await.map_err(Into::into);
            }
            cli::Command::SessionHandoffCheck(connection) => {
                trogon_std::tls::install_default_crypto_provider();
                return session_approval::check_handoff(connection).await.map_err(Into::into);
            }
            cli::Command::SessionAssignmentCheck(connection) => {
                trogon_std::tls::install_default_crypto_provider();
                return session_approval::check_assignment(connection).await.map_err(Into::into);
            }
            cli::Command::SessionWorkerCheck(connection) => {
                trogon_std::tls::install_default_crypto_provider();
                return session_approval::check_worker(connection).await.map_err(Into::into);
            }
            cli::Command::SessionApproval(args) => {
                trogon_std::tls::install_default_crypto_provider();
                return session_approval::run(args).await.map_err(Into::into);
            }
            cli::Command::SessionApprovalConfig { tenant, output } => {
                return session_approval_config::run(&tenant, output).map_err(Into::into);
            }
            cli::Command::ServeLlm { settings } => {
                return trogon_provider_gateway::llm::serve(&settings).await.map_err(Into::into);
            }
            cli::Command::ServeClaude { port } => return claude::run(port).await.map_err(Into::into),
            cli::Command::ServeProviderConsole {
                origin,
                auth,
                tenant,
                port,
                provider_oauth,
            } => {
                let (auth, requirements) = auth.config(&origin)?;
                console::run(&origin, auth, requirements, &tenant, port, provider_oauth.as_deref())
                    .await
                    .map_err(Into::into)
            }
            cli::Command::ServeProviderCredentials { access } => settings_rpc::run(access, credential_directory::serve)
                .await
                .map_err(Into::into),
            cli::Command::ServeProviderConnectionStatus { access } => {
                settings_rpc::run(access, connection_status::serve)
                    .await
                    .map_err(Into::into)
            }
            cli::Command::ServeProviderRegistrations { access } => {
                settings_rpc::run(access, registration::serve).await.map_err(Into::into)
            }
            cli::Command::ServeProviderValidations { access } => {
                settings_rpc::run(access, validation::serve).await.map_err(Into::into)
            }
            cli::Command::ServeProviderActivations { access } => {
                settings_rpc::run(access, activation::serve).await.map_err(Into::into)
            }
            cli::Command::ServeProviderRevocations { access } => {
                settings_rpc::run(access, revocation::serve).await.map_err(Into::into)
            }
            cli::Command::ModelRequest { settings } => model_request::run(&settings).await.map_err(Into::into),
            cli::Command::PublishProviderCredential { entry } => provider_connection_cli::publish_credential(&entry)
                .await
                .map_err(Into::into),
            cli::Command::ExportProviderCredential { tenant, secret_ref } => {
                provider_connection_cli::export_credential(&tenant, &secret_ref)
                    .await
                    .map_err(Into::into)
            }
            cli::Command::ProviderConnection { settings, operation } => {
                provider_connection_cli::run(&settings, operation)
                    .await
                    .map_err(Into::into)
            }
        };
        let shutdown = shutdown_telemetry();
        result?;
        shutdown?;
        return Ok(());
    }
    let config = config::load(&cli, &SystemEnv)?;
    init_runtime();

    let health = trogon_provider_gateway::Health::default();
    let result = match server::bind(config.bind_addr()).await {
        Ok(listener) => {
            server::serve(
                listener,
                trogon_provider_gateway::router(health.clone()),
                health,
                trogon_std::signal::shutdown_signal(),
            )
            .await
        }
        Err(error) => Err(error),
    };
    let shutdown = shutdown_telemetry();
    result?;
    shutdown?;
    Ok(())
}

fn init_runtime() {
    trogon_std::tls::install_default_crypto_provider();
    trogon_telemetry::init_logger(
        trogon_telemetry::ServiceName::TrogonProviderGateway,
        [],
        &SystemEnv,
        &SystemFs,
    );
}

fn shutdown_telemetry() -> Result<(), trogon_telemetry::TelemetryShutdownError> {
    let shutdown = trogon_telemetry::shutdown_otel();
    if let Err(error) = &shutdown {
        tracing::error!(%error, "OpenTelemetry shutdown failed");
    }

    shutdown
}
