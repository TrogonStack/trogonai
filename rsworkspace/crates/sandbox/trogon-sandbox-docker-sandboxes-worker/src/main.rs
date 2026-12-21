use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{ArgGroup, Parser};
use reqwest::Url;
use trogon_sandbox_contract::{GuestArchitecture, WorkerId};
use trogon_sandbox_docker_sandboxes_worker::api::CloudApi;
use trogon_sandbox_docker_sandboxes_worker::{DEFAULT_MAX_LEASES, DockerSandboxesProvider, DockerSandboxesWorker};
use trogon_sandbox_observability::{DOCKER_SANDBOXES_WORKER, ObservabilityArgs, bootstrap};
use trogon_sandbox_protocol::{AuthorityConfig, AuthorityMode, nats_connect, register_state_dir};
use trogon_std::env::{ReadEnv, SystemEnv};

#[derive(Parser)]
#[command(group(ArgGroup::new("endpoint_trust").required(true).args(["endpoint_origin", "endpoint_domain"])))]
struct Args {
    #[arg(
        long,
        env = "TROGON_SANDBOX_NATS_URL",
        default_value = "nats://127.0.0.1:4222",
        hide_env_values = true
    )]
    nats_url: String,

    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "TROGON_SANDBOX_NATS_CREDS_FILE")]
    nats_creds_file: Option<std::path::PathBuf>,

    #[arg(long, env = "TROGON_SANDBOX_DOCKER_SANDBOXES_ENDPOINT_ORIGIN")]
    endpoint_origin: Option<Url>,

    #[arg(long, env = "TROGON_SANDBOX_DOCKER_SANDBOXES_ENDPOINT_DOMAIN")]
    endpoint_domain: Option<Url>,

    #[arg(
        long,
        env = "TROGON_SANDBOX_DOCKER_SANDBOXES_STATE_DIR",
        default_value = "/var/lib/trogon-sandbox-docker-sandboxes"
    )]
    state_dir: PathBuf,

    #[arg(long, env = "TROGON_SANDBOX_DOCKER_SANDBOXES_MAX_LEASES", default_value_t = DEFAULT_MAX_LEASES)]
    max_leases: u32,

    #[arg(
        long,
        env = "TROGON_SANDBOX_DOCKER_SANDBOXES_BOOT_TIMEOUT_SECONDS",
        default_value_t = 90
    )]
    boot_timeout_seconds: u64,

    /// Creates every sandbox for this architecture, `arm64` or `amd64`, and advertises that guest platform, so leases
    /// that name it are placed here. Unset lets Docker choose and advertises none. The Docker account and every image
    /// must support it.
    #[arg(long, env = "TROGON_SANDBOX_DOCKER_SANDBOXES_GUEST_ARCHITECTURE")]
    guest_architecture: Option<GuestArchitecture>,

    #[arg(long, env = "TROGON_SANDBOX_WORKER_ID")]
    worker_id: Option<String>,

    #[command(flatten)]
    observability: ObservabilityArgs,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _guards = bootstrap(
        "trogon-sandbox-docker-sandboxes-worker",
        DOCKER_SANDBOXES_WORKER,
        &args.observability,
    )?;
    let api = cloud_api(&args, &SystemEnv)?;
    let worker_id = args.worker_id.map(WorkerId::new).transpose()?;
    register_state_dir(&args.state_dir);
    let provider = Arc::new(
        DockerSandboxesProvider::new(
            api,
            &args.state_dir,
            worker_id,
            args.max_leases,
            Duration::from_secs(args.boot_timeout_seconds),
        )?
        .with_guest_architecture(args.guest_architecture),
    );
    let client = nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
        .await
        .map_err(|source| {
            anyhow::anyhow!(
                "connecting to NATS at {}: {source}",
                nats_connect::redact_server_userinfo(&args.nats_url)
            )
        })?;
    let health = args.observability.health().clone();
    let authority = AuthorityConfig::new(AuthorityMode::from_env(&SystemEnv)?);
    DockerSandboxesWorker::new(client, provider, authority)
        .with_health(health.clone())
        .run(async move {
            shutdown_signal().await;
            health.begin_shutdown();
        })
        .await?;
    Ok(())
}

fn cloud_api(args: &Args, env: &impl ReadEnv) -> anyhow::Result<CloudApi> {
    let user = env
        .var("DOCKER_SANDBOXES_USER")
        .ok()
        .context("DOCKER_SANDBOXES_USER is required")?;
    let pat = env
        .var("DOCKER_SANDBOXES_PAT")
        .ok()
        .context("DOCKER_SANDBOXES_PAT is required")?;
    if let Some(origin) = &args.endpoint_origin {
        return Ok(CloudApi::with_docker_pat(&user, &pat, origin.clone())?);
    }
    let domain = args
        .endpoint_domain
        .as_ref()
        .context("a sandbox endpoint origin or domain is required")?;
    Ok(CloudApi::with_docker_pat_endpoint_subdomains(
        &user,
        &pat,
        domain.clone(),
    )?)
}

async fn shutdown_signal() {
    let interrupt = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "could not listen for SIGINT");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "could not listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests;
