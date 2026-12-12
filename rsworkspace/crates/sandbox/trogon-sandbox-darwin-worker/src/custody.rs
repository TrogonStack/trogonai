use anyhow::Result;
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use std::path::PathBuf;
use trogon_sandbox_contract::{TenantId, WorkerId};

#[derive(Parser)]
#[command(
    name = "custody",
    about = "Inspect existing snapshot ownership without starting worker services"
)]
struct Custody {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// List validated receipts owned by the exact tenant and worker.
    Inspect(Inspect),
}

#[derive(Args)]
struct Inspect {
    #[arg(long)]
    state_dir: PathBuf,
    #[arg(long)]
    tenant: TenantId,
    #[arg(long)]
    worker_id: WorkerId,
}

pub fn command() -> clap::Command {
    Custody::command()
}

pub fn run(matches: &clap::ArgMatches) -> Result<()> {
    let options = Custody::from_arg_matches(matches)?;
    match options.action {
        Action::Inspect(options) => trogon_sandbox_darwin_runtime::inspect_owned_custody(
            &options.state_dir,
            &options.tenant,
            &options.worker_id,
            std::io::stdout().lock(),
        ),
    }
}
