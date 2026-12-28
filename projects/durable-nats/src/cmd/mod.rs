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

/// Retention of settled runs, shared by every subcommand that serves requests.
#[derive(clap::Args, Debug, Clone)]
pub struct RetentionArgs {
    /// How long a settled root run stays in origin state before it is evicted
    /// (0s keeps settled runs forever)
    #[arg(long, default_value = "5m")]
    pub settled_run_retention: String,

    /// How long after eviction a receipt answers repeated requests
    /// (0s keeps receipts until the count limit drops them)
    #[arg(long, default_value = "24h")]
    pub receipt_ttl: String,

    /// Most receipts one origin keeps
    #[arg(long, default_value_t = durable_nats::retention::DEFAULT_MAX_RECEIPTS)]
    pub max_receipts: usize,
}

impl RetentionArgs {
    pub fn install(&self) -> anyhow::Result<()> {
        let millis = |flag: &str, value: &str| -> anyhow::Result<i64> {
            let parsed =
                humantime::parse_duration(value).map_err(|e| anyhow::anyhow!("--{flag}: {e}"))?;
            // Zero turns the limit off, so a shorter duration must not round to it.
            if !parsed.is_zero() && parsed.as_millis() == 0 {
                anyhow::bail!("--{flag}: must be 0 or at least 1ms");
            }
            i64::try_from(parsed.as_millis()).map_err(|_| anyhow::anyhow!("--{flag}: too large"))
        };
        let installed =
            durable_nats::retention::configure(durable_nats::retention::RetentionPolicy {
                window_ms: millis("settled-run-retention", &self.settled_run_retention)?,
                receipt_ttl_ms: millis("receipt-ttl", &self.receipt_ttl)?,
                max_receipts: self.max_receipts,
                ..Default::default()
            });
        if !installed {
            anyhow::bail!("the settled run retention policy was already installed");
        }
        Ok(())
    }
}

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

#[cfg(test)]
mod retention_args_tests {
    use super::RetentionArgs;

    #[test]
    fn a_duration_that_rounds_to_zero_is_refused() {
        for (window, ttl, flag) in [
            ("500us", "24h", "--settled-run-retention"),
            ("5m", "1ns", "--receipt-ttl"),
        ] {
            let args = RetentionArgs {
                settled_run_retention: window.to_owned(),
                receipt_ttl: ttl.to_owned(),
                max_receipts: 1,
            };
            let error = args.install().expect_err("sub-millisecond duration");
            assert!(error.to_string().starts_with(flag), "{error}");
        }
    }
}
