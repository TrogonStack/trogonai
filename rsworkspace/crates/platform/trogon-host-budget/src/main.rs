#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the server hands each granted Lease to lifecycle, which runs its command and reports back through it"
    )
)]

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};
use trogon_std::env::{ReadEnv as _, SystemEnv};

mod attachment;
mod client;
mod constants;
mod gc;
mod host;
mod jobserver;
mod lane;
mod ledger;
mod lifecycle;
mod protocol;
mod server;
mod shim;
mod sizing;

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
        /// A CPU lane (repeatable): NAME=slots[:SIZE] or NAME=pool[:SIZE], then
        /// ,min-cpu=N (default 1) and ,max=N. A lane with no SIZE gets --cpu. A request
        /// goes to the lane with the highest min-cpu at or below what it asks for.
        /// Slots only: --lane all=slots
        #[arg(long = "lane", default_values_t = constants::DEFAULT_LANES.map(String::from))]
        lanes: Vec<String>,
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
        /// After a restart, how long the commands the previous daemon left running wait
        /// for their clients to reclaim them before they are stopped. No new work starts
        /// meanwhile.
        #[arg(long, default_value_t = 5000)]
        reclaim_grace_ms: u64,
    },
    /// Free a lease the daemon retained because it could not confirm cleanup.
    Release {
        lease: u64,
        /// Required: the command may still be running.
        #[arg(long, required = true)]
        force: bool,
    },
    /// Wait for budget, then run a command with it.
    ///
    /// With neither --cpu nor --mem-mb the command's kind picks both: a build or test
    /// with no Cargo target dir yet asks for 8 CPUs and 3000 MB, one over an existing
    /// target dir 2 CPUs and 1000 MB, anything else 1 CPU and 500 MB. Given one of
    /// them, the other is 1 CPU or 0 MB.
    Run {
        #[arg(long)]
        cpu: Option<u32>,
        #[arg(long)]
        mem_mb: Option<u64>,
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
        #[arg(long, value_parser = gb_limit)]
        max_total_gb: Option<f64>,
        /// Free space to reach on the filesystem of the first --root.
        #[arg(long, value_parser = gb_limit)]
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

/// One path per user, the same whatever a process's `TMPDIR` or session.
fn default_socket() -> PathBuf {
    PathBuf::from(format!("/tmp/host-budget-{}.sock", rustix::process::getuid().as_raw()))
}

/// A GC limit: a negative one would become 0 and delete every target dir.
fn gb_limit(s: &str) -> Result<f64, String> {
    s.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or_else(|| format!("{s:?} is not a finite, not negative number of GB"))
}

/// A command's result, written to stdout for the caller to read or pipe.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "status and gc print their results as the command's output")
)]
fn output(line: std::fmt::Arguments<'_>) {
    println!("{line}");
}

fn gb(v: f64) -> u64 {
    (v * (1u64 << 30) as f64) as u64
}

fn main() -> anyhow::Result<()> {
    // Read and restore the mask before starting any runtime threads.
    let mask = unsafe { libc::umask(0o077) };
    unsafe { libc::umask(mask) };
    // Before the internal flags: a shimmed tool's own arguments are not ours.
    if let Some(name) = shim::invoked_as() {
        let socket = SystemEnv
            .var_os("HOSTBUDGET_SOCKET")
            .map_or_else(default_socket, PathBuf::from);
        std::process::exit(shim::run(&name, &socket, mask)?);
    }
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(|arg| arg.to_str()) {
        #[cfg(target_os = "linux")]
        Some("--execution-id") => std::process::exit(sandbox_command_supervisor::run()),
        Some("--attach-stdio") => {
            let endpoint = PathBuf::from(args.next().ok_or_else(|| anyhow::anyhow!("missing endpoint"))?);
            let exit_file = match args.next() {
                Some(flag) if flag == "--exit-file" => Some(PathBuf::from(
                    args.next().ok_or_else(|| anyhow::anyhow!("missing exit file"))?,
                )),
                Some(other) => anyhow::bail!("unexpected argument {other:?}"),
                None => None,
            };
            return attachment::exec(&endpoint, exit_file.as_deref());
        }
        _ => {}
    }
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
            lanes,
            isolation,
            memory_high,
            log,
            tick_ms,
            reclaim_grace_ms,
        } => {
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
                )
                .init();
            let cpu = cpu.unwrap_or_else(host::cpu_count);
            let lanes = lanes
                .iter()
                .map(|s| s.parse::<lane::LaneSpec>().map(|spec| spec.resolve(cpu)))
                .collect::<Result<_, _>>()
                .map_err(anyhow::Error::msg)?;
            server::serve(server::Config {
                socket: cli.socket,
                lanes,
                mem_mb: mem_mb.unwrap_or_else(|| host::total_mb() * 8 / 10),
                reserve_mb,
                memory: available_from.map_or(host::MemorySource::Os, host::MemorySource::File),
                pressure: pressure_from.map_or(host::PressureSource::Os, host::PressureSource::File),
                max_memory_pressure,
                isolation: isolation.resolve()?,
                memory_high,
                log,
                tick: Duration::from_millis(tick_ms),
                reclaim_grace: Duration::from_millis(reclaim_grace_ms),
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
            // Sized either way: an explicit size still needs the build's target dir.
            let size = sizing::size(&argv, &cwd);
            let (cpu, mem_mb, fit, kind) = match (cpu, mem_mb) {
                (None, None) => (size.cpu, size.mem_mb, true, format!("{} ", size.kind.name())),
                (cpu, mem_mb) => (cpu.unwrap_or(1), mem_mb.unwrap_or(0), false, String::new()),
            };
            let req = ledger::Request {
                cpu,
                mem_mb,
                fit,
                key,
                label: label.unwrap_or_else(|| format!("{kind}{}", argv.join(" "))),
                cwd,
                target_dir: size.target_dir,
            };
            let code = client::run(&cli.socket, req, &argv, mask).await?;
            std::process::exit(code);
        }
        Cmd::Release { lease, force: _ } => client::force_release(&cli.socket, lease).await,
        Cmd::Status => {
            output(format_args!(
                "{}",
                serde_json::to_string_pretty(&client::status(&cli.socket).await?)?
            ));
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
                    .flat_map(|l| l.request.work_dirs())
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
            let plan = gc::plan(targets, &busy, host::free_bytes(&root[0]).unwrap_or(u64::MAX), &limits);
            let show = |verb: &str, t: &gc::TargetDir| {
                output(format_args!(
                    "{verb:9} {:8.2} GB  {}",
                    t.bytes as f64 / (1u64 << 30) as f64,
                    t.path.display()
                ))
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
