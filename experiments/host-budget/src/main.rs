use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};

mod attachment;
mod client;
mod gc;
mod host;
mod jobserver;
mod ledger;
mod lifecycle;
mod protocol;
mod server;

#[derive(Parser)]
#[command(about = "One CPU and memory budget for every agent run on this host")]
struct Cli {
    /// Daemon socket.
    #[arg(long, env = "HOSTBUDGET_SOCKET", default_value_os_t = default_socket(), global = true)]
    socket: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon that holds the budget.
    Serve {
        /// CPU slots to hand out (default: all cores).
        #[arg(long)]
        cpu: Option<u32>,
        /// Declared memory to hand out, in MB (default: 80% of RAM).
        #[arg(long)]
        mem_mb: Option<u64>,
        /// Keep this much memory free according to the OS before admitting more work.
        #[arg(long, default_value_t = 2048)]
        reserve_mb: u64,
        /// Read free memory (MB) from this file instead of the OS. For tests.
        #[arg(long)]
        available_from: Option<PathBuf>,
        /// Hold the queue while PSI memory `some avg10` is above this percentage (Linux).
        #[arg(long, default_value_t = 10.0)]
        max_memory_pressure: f64,
        /// Read the PSI percentage from this file instead of /proc/pressure/memory. For tests.
        #[arg(long)]
        pressure_from: Option<PathBuf>,
        /// How many times later work may start ahead of a queue head that does not fit.
        #[arg(long, default_value_t = 0)]
        max_bypass: u32,
        /// Share CPU through one host jobserver (--cpu tokens) instead of reserving slots.
        #[arg(long)]
        jobserver: bool,
        /// At most this many large leases (see --large-cpu) run at once; smaller work
        /// is not held behind them.
        #[arg(long)]
        max_large: Option<u32>,
        /// Leases smaller than --large-cpu share a jobserver of this many tokens on top
        /// of --cpu; larger leases reserve slots. Small work never waits for big builds.
        #[arg(long, conflicts_with = "jobserver")]
        small_pool: Option<u32>,
        /// A lease asking for at least this many CPUs counts as large.
        #[arg(long, default_value_t = 4)]
        large_cpu: u32,
        #[arg(long, value_enum, default_value_t = lifecycle::Isolation::Auto)]
        isolation: lifecycle::Isolation,
        /// Linux cgroup leases: throttle each lease at its declared memory (memory.high).
        /// Off by default: an underestimate would slow the build instead of being noticed.
        #[arg(long)]
        memory_high: bool,
        /// Append one JSON line per finished lease.
        #[arg(long)]
        log: Option<PathBuf>,
        #[arg(long, default_value_t = 500)]
        tick_ms: u64,
    },
    /// Free a lease the daemon retained because it could not confirm cleanup.
    Release {
        lease: u64,
        /// Required: the command may still be running.
        #[arg(long, required = true)]
        force: bool,
    },
    /// Wait for budget, then run a command with it.
    Run {
        #[arg(long, default_value_t = 1)]
        cpu: u32,
        #[arg(long, default_value_t = 0)]
        mem_mb: u64,
        /// Work key: refuse to start while another run holds it.
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(trailing_var_arg = true, required = true)]
        argv: Vec<String>,
    },
    /// Show leases and the queue as JSON.
    Status,
    /// Delete the least recently built Cargo target dirs, skipping checkouts with a live lease.
    Gc {
        #[arg(long, required = true)]
        root: Vec<PathBuf>,
        #[arg(long)]
        max_total_gb: Option<f64>,
        /// Free space to reach on the filesystem of the first --root.
        #[arg(long)]
        min_free_gb: Option<f64>,
        #[arg(long, default_value_t = 4)]
        depth: usize,
        /// Delete for real; without it, only print the plan.
        #[arg(long)]
        apply: bool,
        /// Plan without asking the daemon which checkouts are busy (apply still honors checkout locks).
        #[arg(long)]
        ignore_leases: bool,
    },
}

fn default_socket() -> PathBuf {
    std::env::temp_dir().join(format!("host-budget-{}.sock", unsafe { libc::getuid() }))
}

fn gb(v: f64) -> u64 {
    (v * (1u64 << 30) as f64) as u64
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(|arg| arg.to_str()) {
        #[cfg(target_os = "linux")]
        Some("--execution-id") => std::process::exit(sandbox_command_supervisor::run()),
        Some("--attach-stdio") => {
            return attachment::exec(&PathBuf::from(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("missing endpoint"))?,
            ));
        }
        _ => {}
    }
    // Read and restore the mask before starting any runtime threads.
    let mask = unsafe { libc::umask(0o077) };
    unsafe { libc::umask(mask) };
    cli(mask)
}

#[tokio::main]
async fn cli(mask: libc::mode_t) -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Serve {
            cpu,
            mem_mb,
            reserve_mb,
            available_from,
            max_memory_pressure,
            pressure_from,
            max_bypass,
            jobserver,
            max_large,
            small_pool,
            large_cpu,
            isolation,
            memory_high,
            log,
            tick_ms,
        } => {
            let cpu = cpu.unwrap_or_else(host::cpu_count);
            server::serve(server::Config {
                socket: cli.socket,
                cpu,
                mem_mb: mem_mb.unwrap_or_else(|| host::total_mb() * 8 / 10),
                reserve_mb,
                memory: available_from.map_or(host::MemorySource::Os, host::MemorySource::File),
                pressure: pressure_from
                    .map_or(host::PressureSource::Os, host::PressureSource::File),
                max_memory_pressure,
                max_bypass,
                max_large: max_large.map(|n| (n, large_cpu)),
                small_pool: if jobserver {
                    Some((cpu, u32::MAX))
                } else {
                    small_pool.map(|n| (n, large_cpu))
                },
                isolation: isolation.resolve()?,
                memory_high,
                log,
                tick: Duration::from_millis(tick_ms),
            })
            .await
        }
        Cmd::Run {
            cpu,
            mem_mb,
            key,
            label,
            argv,
        } => {
            let cwd = std::env::current_dir()?;
            let label = label.unwrap_or_else(|| argv.join(" "));
            let req = ledger::Request {
                cpu,
                mem_mb,
                key,
                cwd,
                label,
            };
            let code = client::run(&cli.socket, req, &argv, mask).await?;
            std::process::exit(code);
        }
        Cmd::Release { lease, force: _ } => client::force_release(&cli.socket, lease).await,
        Cmd::Status => {
            println!(
                "{}",
                serde_json::to_string_pretty(&client::status(&cli.socket).await?)?
            );
            Ok(())
        }
        Cmd::Gc {
            root,
            max_total_gb,
            min_free_gb,
            depth,
            apply,
            ignore_leases,
        } => {
            let busy: Vec<PathBuf> = if ignore_leases {
                Vec::new()
            } else {
                let s = client::status(&cli.socket).await?;
                s.leases
                    .into_iter()
                    .chain(s.queued)
                    .map(|l| l.request.cwd)
                    .collect()
            };
            let targets: Vec<_> = root
                .iter()
                .flat_map(|r| gc::find_targets(r, depth))
                .map(gc::measure)
                .collect();
            let limits = gc::Limits {
                max_total_bytes: max_total_gb.map(gb),
                min_free_bytes: min_free_gb.map(gb),
            };
            let plan = gc::plan(
                targets,
                &busy,
                host::free_bytes(&root[0]).unwrap_or(u64::MAX),
                &limits,
            );
            let show = |verb: &str, t: &gc::TargetDir| {
                println!(
                    "{verb:9} {:8.2} GB  {}",
                    t.bytes as f64 / (1u64 << 30) as f64,
                    t.path.display()
                )
            };
            plan.protected.iter().for_each(|t| show("protected", t));
            plan.kept.iter().for_each(|t| show("keep", t));
            for t in &plan.delete {
                let action = if !apply {
                    "would-del"
                } else if gc::delete_if_idle(&t.path)? {
                    "deleted"
                } else {
                    "skipped"
                };
                show(action, t);
            }
            Ok(())
        }
    }
}
