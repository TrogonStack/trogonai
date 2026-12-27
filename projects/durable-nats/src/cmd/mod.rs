//! CLI surface: subcommands for server control, promises, tasks, schedules, invoke, and versions.

pub mod client;
pub mod connect_serve;
pub mod dev;
pub mod invoke;
pub mod journal;
pub mod pending;
pub mod promises;
pub mod repair;
pub mod retention;
pub mod schedules;
pub mod serve;
pub(crate) mod shutdown;
pub mod status;
pub mod tasks;
pub mod versions;
pub mod wasm_capture;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(name = "durable-nats", about = "durable-nats server on NATS")]
struct Cli {
    /// Log level (debug, info, warn, error)
    #[arg(long, global = true, default_value = "info")]
    log_level: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    ConnectServe(connect_serve::Args),
    Dev(dev::Args),
    Serve(serve::Args),
    Pending(pending::Args),
    Promises(promises::Args),
    Repair(repair::Args),
    Tasks(tasks::Args),
    Schedules(schedules::Args),
    Invoke(invoke::Args),
    Versions(versions::Args),
    Status(status::Args),
    WasmCapture(wasm_capture::Args),
}

pub async fn execute() -> anyhow::Result<()> {
    let cli = Cli::parse();
    init_logging(&cli.log_level)?;

    match cli.command {
        Command::ConnectServe(args) => connect_serve::run(args).await,
        Command::Dev(args) => dev::run(args).await,
        Command::Serve(args) => serve::run(args).await,
        Command::Pending(args) => pending::run(args).await,
        Command::Promises(args) => promises::run(args).await,
        Command::Repair(args) => repair::run(args).await,
        Command::Tasks(args) => tasks::run(args).await,
        Command::Schedules(args) => schedules::run(args).await,
        Command::Invoke(args) => invoke::run(args).await,
        Command::Versions(args) => versions::run(args).await,
        Command::Status(args) => status::run(args).await,
        Command::WasmCapture(args) => wasm_capture::run(args).await,
    }
}

fn init_logging(level: &str) -> anyhow::Result<()> {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_new(level)
        .map_err(|e| anyhow::anyhow!("invalid log level {level:?}: {e}"))?;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
    Ok(())
}
