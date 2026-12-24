use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use trogon_sandbox_celesto_worker::{CelestoConfig, CelestoSize, serve};
use trogon_sandbox_contract::WorkerId;
use trogon_sandbox_observability::{CELESTO_WORKER, ObservabilityArgs, bootstrap};
use trogon_sandbox_protocol::{AuthorityConfig, AuthorityMode, nats_connect};
use trogon_std::env::{ReadEnv, SystemEnv};

#[derive(Parser)]
struct Args {
    #[arg(long, env = "TROGON_SANDBOX_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "TROGON_SANDBOX_NATS_CREDS_FILE")]
    nats_creds_file: Option<std::path::PathBuf>,
    #[arg(long, env = "TROGON_SANDBOX_CELESTO_TEMPLATE", default_value = "scratch")]
    template: String,
    #[arg(long, env = "TROGON_SANDBOX_CELESTO_TEMPLATE_VERSION")]
    template_version: Option<String>,
    #[arg(long, env = "TROGON_SANDBOX_CELESTO_SIZE", value_enum, default_value = "micro")]
    size: CelestoSize,
    #[arg(
        long,
        env = "TROGON_SANDBOX_CELESTO_STATE_DIR",
        default_value = "/var/lib/trogon-sandbox-celesto"
    )]
    state_dir: PathBuf,
    #[arg(long, env = "TROGON_SANDBOX_CELESTO_MAX_LEASES", default_value_t = 4)]
    max_leases: u32,
    #[arg(long, env = "TROGON_SANDBOX_WORKER_ID")]
    worker_id: Option<String>,
    #[command(flatten)]
    observability: ObservabilityArgs,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let key = SystemEnv
        .var("CELESTO_API_KEY")
        .context("CELESTO_API_KEY is required")?;
    let config = CelestoConfig {
        template: args.template,
        template_version: args.template_version,
        size: args.size,
        state_dir: args.state_dir,
        max_leases: args.max_leases,
        worker_id: args.worker_id.map(WorkerId::new).transpose()?,
    };
    let _guards = bootstrap("trogon-sandbox-celesto-worker", CELESTO_WORKER, &args.observability)?;
    let client = nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
        .await
        .context("connecting to NATS")?;
    let health = args.observability.health().clone();
    health.require_nats(&client);
    let shutdown = shutdown_signal()?;
    serve(
        client,
        &key,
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
