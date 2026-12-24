mod assignments;
mod command;
mod custody;
mod operations;
mod profile;
mod service;
mod terminals;
mod workspace_slots;

use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, ensure};
use clap::{CommandFactory, FromArgMatches, Parser};
use trogon_sandbox_contract::{ProviderKind, TenantId, WorkerDispatchProtocol, WorkerId};
use trogon_sandbox_darwin_runtime::DarwinRuntime;
use trogon_sandbox_protocol::{AttemptLedger, announced_dispatch_protocol, nats_connect, register_state_dir};

#[derive(Parser)]
#[command(after_help = "Run 'doctor --help' to check the Darwin manifest and host prerequisites.")]
struct Args {
    #[arg(long, env = "TROGON_SANDBOX_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "TROGON_SANDBOX_NATS_CREDS_FILE")]
    nats_creds_file: Option<std::path::PathBuf>,
    #[arg(long, env = "TROGON_SANDBOX_DARWIN_MANIFEST")]
    manifest: PathBuf,
    #[arg(long, env = "TROGON_SANDBOX_DARWIN_STATE_DIR")]
    state_dir: PathBuf,
    #[arg(long, env = "TROGON_SANDBOX_WORKER_ID")]
    worker_id: Option<WorkerId>,
    /// Operator-provisioned deployment name and worker-specific terminal receipt seed.
    #[arg(long, env = "TROGON_SANDBOX_TERMINAL_SIGNER_FILE")]
    terminal_signer_file: Option<PathBuf>,
    #[arg(long, default_value_t = NonZeroU16::MIN)]
    max_leases: NonZeroU16,
    /// Pool configuration shared with the local workspace slots service.
    #[arg(
        long,
        env = "TROGON_SANDBOX_DARWIN_WORKSPACE_SLOTS_CONFIG",
        requires = "workspace_slots_tenant"
    )]
    workspace_slots_config: Option<PathBuf>,
    /// Tenant that can mount slots from this pool.
    #[arg(
        long,
        env = "TROGON_SANDBOX_DARWIN_WORKSPACE_SLOTS_TENANT",
        requires = "workspace_slots_config"
    )]
    workspace_slots_tenant: Option<TenantId>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let command = Args::command()
        .subcommand_negates_reqs(true)
        .subcommand(custody::command());
    let diagnostics = command
        .clone()
        .after_help("Verifies the manifest's pinned artifacts and probes the configured host.");
    if let Some(options) = trogon_sandbox_observability::worker_doctor_options(diagnostics) {
        return doctor(&options).await;
    }
    let matches = command.get_matches();
    if let Some(("custody", options)) = matches.subcommand() {
        return custody::run(options);
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let args = Args::from_arg_matches(&matches)?;
    let runtime = DarwinRuntime::from_manifest(&args.manifest, &args.state_dir).await?;
    register_state_dir(&args.state_dir);
    let ledger = Arc::new(AttemptLedger::open(
        args.state_dir.join("dispatch.db"),
        ProviderKind::DarwinVm,
        args.worker_id,
    )?);
    ensure!(
        announced_dispatch_protocol(true) == WorkerDispatchProtocol::TargetedV1,
        "Darwin workers require broker dispatch signature verification"
    );
    runtime.recover().await?;
    runtime.preflight().await?;
    let signer = args
        .terminal_signer_file
        .as_deref()
        .map(trogon_sandbox_protocol::terminal_receipt::TerminalSigner::load)
        .transpose()?;
    let slots = match (args.workspace_slots_config, args.workspace_slots_tenant) {
        (Some(config), Some(tenant)) => Some(workspace_slots::WorkspaceSlots::open(&config, tenant, &runtime)?),
        (None, None) => None,
        _ => anyhow::bail!("workspace slots require both a pool configuration and a tenant"),
    };
    let state = assignments::Assignments::new(runtime, ledger, args.max_leases, signer, slots);
    state.cleanup_all().await?;
    let client = nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref()).await?;
    service::serve(client, state, shutdown_signal()).await
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "The doctor CLI reports actionable preflight failures to its caller on stderr."
    )
)]
async fn doctor(options: &clap::ArgMatches) -> Result<()> {
    let mut report = trogon_sandbox_observability::CheckReport::default();
    let name = "Darwin manifest and host";
    if let Some(manifest) = options.get_one::<PathBuf>("manifest") {
        let preflight = DarwinRuntime::preflight_manifest(manifest).await;
        if let Err(error) = &preflight {
            if let Some(parse) = error.downcast_ref::<serde_json::Error>() {
                eprintln!(
                    "Invalid diagnostic input at line {}, column {}.",
                    parse.line(),
                    parse.column()
                );
            } else {
                eprintln!("{error:#}");
            }
        }
        report.require(
            name,
            preflight.is_ok(),
            "Verify the manifest, pinned artifact digests and the selected host's --doctor capabilities.",
        );
    } else {
        report.require(name, false, "Supply --manifest or set TROGON_SANDBOX_DARWIN_MANIFEST.");
    }
    Ok(report.finish(options.get_flag("json"))?)
}

async fn shutdown_signal() -> std::io::Result<()> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = term.recv() => Ok(()),
    }
}
