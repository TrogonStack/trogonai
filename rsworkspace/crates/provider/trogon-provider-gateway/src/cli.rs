use std::net::IpAddr;
use std::path::PathBuf;

#[derive(clap::Parser, Debug)]
#[command(
    name = "trogon-provider-gateway",
    version,
    about = "Provider gateway",
    args_conflicts_with_subcommands = true
)]
pub(crate) struct Cli {
    #[arg(long)]
    pub(crate) config: Option<PathBuf>,

    #[arg(long)]
    pub(crate) host: Option<IpAddr>,

    #[arg(long)]
    pub(crate) port: Option<u16>,

    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
pub(crate) enum Command {
    /// Run one pinned OpenAI Responses request from standard input.
    ModelRequest {
        /// Operator-provisioned model route and custody mapping.
        #[arg(long)]
        settings: PathBuf,
    },
}

#[cfg(test)]
mod tests;
