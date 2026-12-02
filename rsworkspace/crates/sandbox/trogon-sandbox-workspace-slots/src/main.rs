#[cfg(unix)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    cli::run()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("Workspace slots require a Unix host");
    std::process::ExitCode::FAILURE
}

#[cfg(unix)]
mod cli {
    use std::{
        fs::File,
        io::{self, Write},
        path::PathBuf,
    };

    use clap::{Parser, Subcommand};
    use serde::Serialize;
    use trogon_sandbox_contract::TenantId;
    use trogon_sandbox_workspace_slots::{BranchName, PoolConfig, RepositoryId, ReservationId, Revision, SlotPool};

    #[derive(Parser)]
    #[command(about)]
    struct Arguments {
        #[arg(long, env = "TROGON_SANDBOX_WORKSPACE_POOL_CONFIG")]
        config: PathBuf,
        #[command(subcommand)]
        command: Action,
    }

    #[derive(Subcommand)]
    enum Action {
        /// Initialize the pool and print Darwin's workspace share grants as JSON.
        Init {
            #[arg(long)]
            tenant: TenantId,
        },
        /// Reserve and materialize a repository workspace.
        Acquire {
            #[arg(long)]
            repository: RepositoryId,
            #[arg(long)]
            revision: Revision,
            #[arg(long)]
            branch: Option<BranchName>,
            #[arg(long)]
            reservation_id: Option<ReservationId>,
        },
        /// Clear a reservation and return its directory to the pool.
        Release {
            #[arg(long)]
            reservation_id: ReservationId,
        },
        /// Print the current slot state as JSON.
        Status,
    }

    #[derive(Serialize)]
    struct WorkspaceGrant<'a> {
        tenant: &'a TenantId,
        directory: PathBuf,
        writable: bool,
    }

    pub(super) fn run() -> Result<(), Box<dyn std::error::Error>> {
        let Arguments { config, command } = Arguments::parse();
        let config: PoolConfig = serde_json::from_reader(File::open(config)?)?;
        match command {
            Action::Init { tenant } => {
                let grants = SlotPool::initialize(config)?
                    .granted_directories()
                    .into_iter()
                    .map(|directory| WorkspaceGrant {
                        tenant: &tenant,
                        directory,
                        writable: true,
                    })
                    .collect::<Vec<_>>();
                print_json(&grants)?;
            }
            Action::Acquire {
                repository,
                revision,
                branch,
                reservation_id,
            } => {
                let pool = SlotPool::open(config)?;
                let reservation = match reservation_id {
                    Some(id) => pool.acquire_with_id(id, &repository, &revision, branch.as_ref())?,
                    None => pool.acquire(&repository, &revision, branch.as_ref())?,
                };
                print_json(&reservation)?;
            }
            Action::Release { reservation_id } => SlotPool::open(config)?.release(reservation_id)?,
            Action::Status => print_json(&SlotPool::open(config)?.status()?)?,
        }
        Ok(())
    }

    fn print_json(value: &impl Serialize) -> Result<(), Box<dyn std::error::Error>> {
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, value)?;
        writeln!(stdout)?;
        Ok(())
    }
}
