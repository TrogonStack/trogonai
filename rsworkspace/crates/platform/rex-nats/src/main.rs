use clap::Parser;
use rex_nats::{Adapter, AdapterError, Settings};
use trogon_service_config::RuntimeConfigArgs;
use trogon_std::env::SystemEnv;
use trogon_std::fs::SystemFs;
use trogon_telemetry::ServiceName;

#[derive(Debug, Parser)]
#[command(name = "rex-nats", about = "Expose one Rex terminal server over NATS")]
struct Cli {
    #[command(flatten)]
    runtime: RuntimeConfigArgs,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let settings =
        Settings::load(&cli.runtime, &SystemEnv).map_err(|error| anyhow::anyhow!("configuration error: {error}"))?;

    trogon_telemetry::init_logger(ServiceName::RexNats, [], &SystemEnv, &SystemFs);
    tracing::info!(
        host_alias = %settings.host_alias,
        rex_socket = %settings.rex_socket.display(),
        "Rex NATS adapter starting"
    );

    let result = Adapter::start_until(settings, trogon_std::signal::shutdown_signal()).await;

    if let Err(AdapterError::Stream(error)) = &result {
        tracing::error!(%error, "Rex NATS event stream validation failed");
    }
    if let Err(error) = trogon_telemetry::shutdown_otel() {
        tracing::warn!(%error, "OpenTelemetry shutdown failed");
    }
    result?;
    Ok(())
}
