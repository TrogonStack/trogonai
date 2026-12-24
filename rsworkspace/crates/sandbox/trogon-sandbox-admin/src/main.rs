mod cli;
mod run;

use clap::Parser;
use trogon_sandbox_admin::Console;

use crate::cli::Cli;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let nats = trogon_sandbox_protocol::nats_connect::connect_persistent(&cli.nats_url, cli.nats_creds_file.as_deref())
        .await
        .map_err(|source| {
            anyhow::anyhow!(
                "connect to NATS at {}: {source}",
                trogon_sandbox_protocol::nats_connect::redact_server_userinfo(&cli.nats_url)
            )
        })?;
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let mut console = Console::new(&mut stdout, &mut stderr);
    run::run(cli, nats, &mut console).await
}
