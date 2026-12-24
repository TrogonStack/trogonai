use clap::Parser;
use std::path::PathBuf;

mod constants;
mod http_relay;
mod nats_administration;
mod operator;
mod settings_rpc;

#[derive(Parser, Debug)]
#[command(
    name = "trogon-console-nats-backend",
    about = "Console-owned NATS administration backend"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Serve the scoped, read-only NATS environment inventory for the Console.
    ServeNatsAdministration {
        /// Canonical public HTTPS origin, without a trailing slash.
        #[arg(long)]
        origin: String,
        /// Tenant pinned by this Console deployment.
        #[arg(long)]
        tenant: String,
        /// Loopback port of the provider Console relay.
        #[arg(long)]
        relay_port: u16,
        /// Loopback port for this Console-owned backend.
        #[arg(long)]
        port: u16,
        /// Operator-managed environment access and monitoring configuration.
        #[arg(long)]
        access: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    trogon_std::tls::install_default_crypto_provider();
    let cli = Cli::parse();
    match cli.command {
        Command::ServeNatsAdministration {
            origin,
            tenant,
            relay_port,
            port,
            access,
        } => {
            http_relay::run(&origin, &tenant, relay_port, port, access).await?;
        }
    }
    Ok(())
}
