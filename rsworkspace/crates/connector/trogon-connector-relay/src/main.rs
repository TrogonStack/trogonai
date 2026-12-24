#![cfg_attr(test, allow(clippy::unwrap_used))]

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use tokio_util::sync::CancellationToken;
use trogon_std::signal::shutdown_signal;

mod process_config;

use process_config::RelayProcessConfig;

#[derive(Parser)]
#[command(about = "Serve the trusted Connector HTTPS relay")]
struct Args {
    /// Deployment JSON file. Referenced files are relative to this file.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let shutdown = CancellationToken::new();
    let mut serve = Box::pin(RelayProcessConfig::serve(&args.config, shutdown.clone()));
    let result = tokio::select! {
        result = &mut serve => result,
        () = shutdown_signal() => {
            shutdown.cancel();
            serve.await
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "Connector relay stopped");
            ExitCode::FAILURE
        }
    }
}
