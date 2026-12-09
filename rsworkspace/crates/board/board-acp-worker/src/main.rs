use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use acp_nats::{AcpPrefix, AgentHandler as _, Bridge, Config, NatsConfig};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{Implementation, InitializeRequest};
use anyhow::{Context, Result, bail, ensure};
use board_acp_worker::{PermissionPolicy, TaskClient, WorkerSettings};
use clap::Parser;
use tokio_util::sync::CancellationToken;
use tracing::info;
use tracing_subscriber::EnvFilter;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogon_std::time::SystemClock;

/// Take ready Board tasks one at a time and run each as an agent session over
/// ACP on NATS. The Board token is read from `BOARD_TOKEN`.
#[derive(Parser)]
#[command(name = "board-acp-worker")]
struct Args {
    #[arg(long, env = "BOARD_ENDPOINT", default_value = "http://127.0.0.1:8080")]
    endpoint: String,
    #[arg(long, env = "BOARD_ID")]
    board: String,
    /// The channel to take ready tasks from.
    #[arg(long)]
    channel: String,
    /// Only take tasks with this label, as `key=value`. Repeatable.
    #[arg(long = "label")]
    labels: Vec<String>,
    /// The directory the agent works in.
    #[arg(long, default_value = ".")]
    cwd: PathBuf,
    /// How long each claim lasts; it is renewed every third of this.
    #[arg(long, default_value = "2m", value_parser = humantime::parse_duration)]
    lease: Duration,
    /// How long one claim attempt waits for a ready task.
    #[arg(long, default_value = "20s", value_parser = humantime::parse_duration)]
    wait: Duration,
    /// Allow the actions the agent asks permission for. By default they are refused.
    #[arg(long)]
    allow_permissions: bool,
    #[arg(long, env = acp_nats::ENV_ACP_PREFIX, default_value = acp_nats::DEFAULT_ACP_PREFIX)]
    acp_prefix: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    ensure!(
        args.lease >= Duration::from_secs(3),
        "--lease must be at least 3s so renewals can keep up"
    );
    let cwd = std::fs::canonicalize(&args.cwd).with_context(|| format!("resolve --cwd {}", args.cwd.display()))?;
    let token = SystemEnv.var("BOARD_TOKEN").ok();
    let board = board_client::connect(&args.endpoint, connectrpc::Protocol::Connect, token.as_deref(), None)?;

    let config = Config::new(AcpPrefix::new(args.acp_prefix)?, NatsConfig::from_env(&SystemEnv));
    let config = acp_nats::apply_timeout_overrides(config, &SystemEnv);
    let nats = acp_nats::nats::connect(config.nats(), acp_nats::nats_connect_timeout(&SystemEnv)).await?;
    let jetstream = NatsJetStreamClient::new(async_nats::jetstream::new(nats.clone()));
    let meter = trogon_telemetry::meter("board-acp-worker");
    let bridge = Arc::new(Bridge::new(nats.clone(), jetstream, SystemClock, &meter, config));
    let policy = if args.allow_permissions {
        PermissionPolicy::Allow
    } else {
        PermissionPolicy::Deny
    };
    let client = Arc::new(TaskClient::new(policy));
    let mut client_task = tokio::spawn(acp_nats::client::run(nats, client.clone(), bridge.clone()));

    let initialize = InitializeRequest::new(ProtocolVersion::V1)
        .client_info(Implementation::new("board-acp-worker", env!("CARGO_PKG_VERSION")));
    let agent = bridge
        .initialize(initialize)
        .await
        .context("initialize the agent; is acp-host serving this prefix?")?;
    info!(agent = ?agent.agent_info, "Connected to the agent");

    let stop = CancellationToken::new();
    tokio::spawn({
        let stop = stop.clone();
        async move {
            trogon_std::signal::shutdown_signal().await;
            info!("Stopping after the current claim attempt");
            stop.cancel();
        }
    });
    let settings = WorkerSettings {
        board: args.board,
        channel: args.channel,
        labels: board_client::label_map(&args.labels)?,
        lease: args.lease,
        wait: args.wait,
        cwd,
    };
    // Without the client task nobody receives the agent's updates or answers
    // its permission requests, so its end stops the worker: the current task
    // is released and the process fails for its supervisor to restart.
    let worker = board_acp_worker::run(&board, bridge.as_ref(), &client, &settings, &stop);
    tokio::pin!(worker);
    tokio::select! {
        () = &mut worker => {
            client_task.abort();
            Ok(())
        }
        ended = &mut client_task => {
            stop.cancel();
            worker.await;
            bail!("the ACP client task ended ({ended:?}); agent updates can no longer be received")
        }
    }
}
