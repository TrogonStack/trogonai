use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use trogon_sandbox_agent37_worker::{
    Agent37Api, Agent37ApiKey, Agent37Config, Agent37ConfigParts, Agent37Endpoint, Agent37Provider, Agent37Template,
    Agent37Worker,
};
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
        env = "TROGON_SANDBOX_AGENT37_API_URL",
        default_value = "https://api.agent37.com"
    )]
    endpoint: String,
    #[arg(long, env = "AGENT37_API_KEY", hide_env_values = true)]
    key: String,
    /// The Agent37 template every lease boots from. Leases must name this template as their image.
    #[arg(long, env = "TROGON_SANDBOX_AGENT37_TEMPLATE")]
    template: String,
    #[arg(
        long,
        env = "TROGON_SANDBOX_AGENT37_STATE_DIR",
        default_value = "/var/lib/trogon-sandbox-agent37"
    )]
    state_dir: PathBuf,
    #[arg(long, default_value_t = 4)]
    max_leases: usize,
    #[arg(long, default_value_t = 300)]
    boot_timeout_seconds: u64,
    #[arg(long, env = "TROGON_SANDBOX_WORKER_ID")]
    worker_id: Option<String>,
}

fn config(args: &Args) -> anyhow::Result<Agent37Config> {
    Ok(Agent37Config::new(Agent37ConfigParts {
        template: Agent37Template::new(args.template.as_str())?,
        state_dir: args.state_dir.clone(),
        boot_timeout: Duration::from_secs(args.boot_timeout_seconds),
        max_leases: args.max_leases,
    })?)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let args = Args::parse();
    let endpoint = Agent37Endpoint::parse(&args.endpoint)?;
    let key = Agent37ApiKey::new(&args.key)?;
    let api = Agent37Api::new(endpoint, key)?;
    let config = config(&args)?;
    register_state_dir(config.state_dir());
    let provider = Arc::new(Agent37Provider::new(api, config)?);
    provider.recover().await?;
    let worker_id = provider.dispatch_ledger().worker_id().to_string();
    anyhow::ensure!(
        args.worker_id.is_none_or(|configured| configured == worker_id),
        "configured worker id differs from its durable identity"
    );
    let client = nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
        .await
        .context("connecting to NATS")?;
    Agent37Worker::new(
        client,
        provider,
        AuthorityConfig::new(AuthorityMode::from_env(&SystemEnv)?),
    )
    .run(shutdown_signal())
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
