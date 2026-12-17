use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use trogon_sandbox_contract::{DispatchAttemptId, WorkerId};
use trogon_sandbox_observability::{ObservabilityArgs, VIRTAX_WORKER, bootstrap};
use trogon_sandbox_protocol::{AuthorityConfig, AuthorityMode, nats_connect};
use trogon_sandbox_virtax_worker::{VirtaxConfig, confirm_absent, serve};
use trogon_std::env::{ReadEnv, SystemEnv};

#[derive(Parser)]
struct Args {
    #[arg(long, env = "TROGON_SANDBOX_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "TROGON_SANDBOX_NATS_CREDS_FILE")]
    nats_creds_file: Option<std::path::PathBuf>,
    #[arg(long, env = "VIRTAX_API")]
    api: String,
    /// JSON mapping tenant IDs to approved Virtax resource profiles.
    #[arg(long, env = "VIRTAX_PROFILES", hide_env_values = true, default_value = "{}")]
    profiles: trogon_sandbox_virtax_worker::TenantProfiles,
    #[arg(long, env = "TROGON_SANDBOX_VIRTAX_VX_PATH")]
    vx_path: PathBuf,
    #[arg(long, env = "TROGON_SANDBOX_VIRTAX_IMAGE")]
    image: String,
    #[arg(long, env = "TROGON_SANDBOX_VIRTAX_CPUS", default_value_t = 1)]
    cpus: u32,
    #[arg(long, env = "TROGON_SANDBOX_VIRTAX_MEMORY_MIB", default_value_t = 512)]
    memory_mib: u32,
    #[arg(
        long,
        env = "TROGON_SANDBOX_VIRTAX_STATE_DIR",
        default_value = "/var/lib/trogon-sandbox-virtax"
    )]
    state_dir: PathBuf,
    #[arg(long, env = "TROGON_SANDBOX_VIRTAX_MAX_LEASES", default_value_t = 4)]
    max_leases: u32,
    #[arg(long, env = "TROGON_SANDBOX_WORKER_ID")]
    worker_id: Option<String>,
    /// Reconcile a lost create reply after independently verifying all its resources are gone, then exit.
    #[arg(long)]
    confirm_absent_attempt: Option<DispatchAttemptId>,
    #[command(flatten)]
    observability: ObservabilityArgs,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let key = SystemEnv.var("VIRTAX_API_KEY").context("VIRTAX_API_KEY is required")?;
    let config = VirtaxConfig {
        api: args.api,
        profiles: args.profiles,
        vx_path: args.vx_path,
        image: args.image,
        cpus: args.cpus,
        memory_mib: args.memory_mib,
        state_dir: args.state_dir,
        max_leases: args.max_leases,
        worker_id: args.worker_id.map(WorkerId::new).transpose()?,
    };
    if let Some(attempt) = args.confirm_absent_attempt {
        return confirm_absent(config, key, attempt).await;
    }
    let _guards = bootstrap("trogon-sandbox-virtax-worker", VIRTAX_WORKER, &args.observability)?;
    let client = nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
        .await
        .context("connecting to NATS")?;
    let health = args.observability.health().clone();
    health.require_nats(&client);
    let shutdown = shutdown_signal()?;
    serve(
        client,
        key,
        config,
        AuthorityConfig::new(AuthorityMode::from_env(&SystemEnv)?),
        health.clone(),
        async move {
            shutdown.await;
            health.begin_shutdown();
        },
    )
    .await
}

fn shutdown_signal() -> anyhow::Result<impl std::future::Future<Output = ()>> {
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    Ok(async move {
        let interrupt = async {
            if let Err(error) = tokio::signal::ctrl_c().await {
                tracing::error!(%error, "could not listen for SIGINT");
                std::future::pending::<()>().await;
            }
        };
        #[cfg(unix)]
        let terminate = async {
            terminate.recv().await;
        };
        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();
        tokio::select! {
            () = interrupt => {}
            () = terminate => {}
        }
    })
}
