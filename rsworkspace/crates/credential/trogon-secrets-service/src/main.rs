#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! `trogon-secrets-service` binary.

use std::error::Error;
use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use tokio_util::sync::CancellationToken;
use trogon_secrets_service::{
    ConfigCommand, ConfigDump, ReleaseSources, SecretsService, ServiceArgs, ServiceCommand, ServiceConfig, broker,
    error_chain,
};
use trogon_std::env::SystemEnv;
use trogon_std::fs::SystemFs;

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = ServiceArgs::parse();
    let outcome = match args.command {
        #[cfg(feature = "connector-authority")]
        Some(ServiceCommand::ServeStoredOauth) => serve(args)
            .await
            .map(|()| tracing::info!("trogon-secrets-service stopped")),
        None => serve(args)
            .await
            .map(|()| tracing::info!("trogon-secrets-service stopped")),
        Some(ServiceCommand::Config {
            command: ConfigCommand::Dump { resolved: _ },
        }) => dump(&args),
        Some(ServiceCommand::ProviderKey { ref command }) => {
            async {
                let output = command.run(&args).await?;
                writeln!(std::io::stdout().lock(), "{output}")?;
                Ok(())
            }
            .await
        }
        Some(ServiceCommand::ExecutorRegistration { command }) => {
            async {
                let position = command.run().await?;
                writeln!(
                    std::io::stdout().lock(),
                    "Executor registration recorded at history sequence {}",
                    position.as_u64()
                )?;
                Ok(())
            }
            .await
        }
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = %error_chain(error.as_ref()), "trogon-secrets-service stopped on an error");
            ExitCode::FAILURE
        }
    }
}

/// Resolves the configuration, loads what it points at, and runs the service
/// until a shutdown signal.
#[cfg_attr(coverage_nightly, coverage(off))]
async fn serve(args: ServiceArgs) -> Result<(), Box<dyn Error>> {
    let config = ServiceConfig::resolve(&args, &SystemEnv, &SystemFs)?;
    let sources = ReleaseSources::load(&config, &SystemEnv, &Arc::new(SystemFs))?;

    let shutdown = CancellationToken::new();
    let on_signal = shutdown.clone();
    tokio::spawn(async move {
        trogon_std::signal::shutdown_signal().await;
        on_signal.cancel();
    });
    let service = SecretsService::new(config.clone(), sources.clone());
    #[cfg(feature = "connector-authority")]
    if matches!(args.command, Some(ServiceCommand::ServeStoredOauth)) {
        service.run_with_configured_workload_oauth(shutdown).await?;
        return Ok(());
    }
    if config.broker.enabled {
        let broker = broker::prepare(&config, &sources).await?;
        service.run_with_native_broker(broker, shutdown).await?;
    } else {
        service.run(shutdown).await?;
    }
    Ok(())
}

/// Prints every setting with its effective value and its source, refusing the
/// configuration the way startup does.
#[cfg_attr(coverage_nightly, coverage(off))]
fn dump(args: &ServiceArgs) -> Result<(), Box<dyn Error>> {
    let dump = ConfigDump::resolve(args, &SystemEnv, &SystemFs)?;
    let mut stdout = std::io::stdout().lock();
    write!(stdout, "{dump}")?;
    stdout.flush()?;
    Ok(())
}
