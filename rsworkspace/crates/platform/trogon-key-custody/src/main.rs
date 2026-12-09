#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Standalone Key Custody process.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::{KeyCustodyProcess, KeyCustodyProcessConfig};
use trogon_std::signal::shutdown_signal;

#[derive(Debug, Parser)]
#[command(about = "Run the protected standalone Key Custody process")]
struct Args {
    /// Deployment JSON file. Referenced files are relative to this file.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,

    /// Writes a non-secret readiness receipt after protected startup.
    #[arg(long, value_name = "FILE")]
    ready_file: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let config = match KeyCustodyProcessConfig::from_path(&args.config) {
        Ok(config) => config,
        Err(error) => {
            tracing::error!(%error, "Key Custody configuration was refused");
            return ExitCode::FAILURE;
        }
    };
    let shutdown = CancellationToken::new();
    let mut serve = Box::pin(KeyCustodyProcess::run(config, args.ready_file, shutdown.clone()));
    let result = tokio::select! {
        result = &mut serve => result,
        () = shutdown_signal() => {
            shutdown.cancel();
            serve.await
        }
    };
    match result {
        Ok(()) => {
            tracing::info!("Key Custody process stopped");
            ExitCode::SUCCESS
        }
        Err(error) => {
            tracing::error!(%error, "Key Custody process stopped on an error");
            ExitCode::FAILURE
        }
    }
}
