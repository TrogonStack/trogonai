use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use trogon_sandbox_instabox_worker::{
    InstaboxApi, InstaboxApiKey, InstaboxConfig, InstaboxConfigParts, InstaboxEndpoint, InstaboxProvider,
    InstaboxTemplate, InstaboxWorker,
};
use trogon_sandbox_observability::{INSTABOX_WORKER, ObservabilityArgs, bootstrap};
use trogon_sandbox_protocol::{AuthorityConfig, AuthorityMode, nats_connect, register_state_dir};
use trogon_std::env::SystemEnv;

#[derive(Parser)]
struct Args {
    #[arg(long, env = "TROGON_SANDBOX_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "TROGON_SANDBOX_NATS_CREDS_FILE")]
    nats_creds_file: Option<std::path::PathBuf>,
    #[arg(
        long,
        env = "TROGON_SANDBOX_INSTABOX_API_URL",
        default_value = "https://api.instabox.sh"
    )]
    endpoint: String,
    #[arg(long, env = "INSTABOX_API_KEY", hide_env_values = true)]
    key: String,
    /// The InstaBox template every lease boots from. Leases must name this template as their image.
    #[arg(long, env = "TROGON_SANDBOX_INSTABOX_TEMPLATE")]
    template: String,
    #[arg(
        long,
        env = "TROGON_SANDBOX_INSTABOX_STATE_DIR",
        default_value = "/var/lib/trogon-sandbox-instabox"
    )]
    state_dir: PathBuf,
    #[arg(long, env = "TROGON_SANDBOX_INSTABOX_MAX_LEASES", default_value_t = 4)]
    max_leases: usize,
    #[arg(long, env = "TROGON_SANDBOX_INSTABOX_BOOT_TIMEOUT_SECONDS", default_value_t = 300)]
    boot_timeout_seconds: u64,
    #[arg(long, env = "TROGON_SANDBOX_WORKER_ID")]
    worker_id: Option<String>,
    #[command(flatten)]
    observability: ObservabilityArgs,
}

fn config(args: &Args) -> anyhow::Result<InstaboxConfig> {
    Ok(InstaboxConfig::new(InstaboxConfigParts {
        template: InstaboxTemplate::new(args.template.as_str())?,
        state_dir: args.state_dir.clone(),
        boot_timeout: Duration::from_secs(args.boot_timeout_seconds),
        max_leases: args.max_leases,
    })?)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _guards = bootstrap("trogon-sandbox-instabox-worker", INSTABOX_WORKER, &args.observability)?;
    let endpoint = InstaboxEndpoint::parse(&args.endpoint)?;
    let key = InstaboxApiKey::new(&args.key)?;
    let api = InstaboxApi::new(endpoint, key)?;
    let config = config(&args)?;
    register_state_dir(config.state_dir());
    let provider = Arc::new(InstaboxProvider::new(api, config)?);
    provider.recover().await?;
    let worker_id = provider.dispatch_ledger().worker_id().to_string();
    anyhow::ensure!(
        args.worker_id.is_none_or(|configured| configured == worker_id),
        "configured worker id differs from its durable identity"
    );
    let client = nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
        .await
        .context("connecting to NATS")?;
    let health = args.observability.health().clone();
    health.started_with_nats(&client);
    InstaboxWorker::new(
        client,
        provider,
        AuthorityConfig::new(AuthorityMode::from_env(&SystemEnv)?),
    )
    .run(async move {
        shutdown_signal().await;
        health.begin_shutdown();
    })
    .await?;
    Ok(())
}

/// Resolves when the process is asked to stop with SIGINT or SIGTERM.
///
/// A signal handler that cannot be installed is logged and never resolves, so a registration failure cannot be
/// mistaken for a shutdown request.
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
