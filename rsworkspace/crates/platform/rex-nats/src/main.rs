use clap::Parser;
use rex_nats::{Adapter, Settings};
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

    let adapter = Adapter::connect(settings)
        .await
        .map_err(|error| anyhow::anyhow!("adapter wiring failed: {error}"))?;
    let result = adapter.run().await;

    if let Err(error) = trogon_telemetry::shutdown_otel() {
        tracing::warn!(%error, "OpenTelemetry shutdown failed");
    }
    result?;
    Ok(())
}
