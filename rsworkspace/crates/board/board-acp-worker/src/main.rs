use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use acp_nats::{AcpPrefix, Bridge, Config, NatsConfig};
use anyhow::{Context, Result, bail, ensure};
use board_acp_worker::{
    BoardPermissionResponder, PermissionPolicy, SandboxRuntime, SandboxSettings, TaskClient, WorkerSettings,
    stdio_bridge,
};
use board_client::BoardClient;
use clap::{Args as ClapArgs, Parser};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_sandbox_client::SandboxClient;
use trogon_sandbox_contract::{NetworkPolicy, TenantId};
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
    /// The directory the agent works in. Ignored with `--sandbox`, where the
    /// agent works in the sandbox's checkout.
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
    /// Route permission requests through the Board task for an authorized reviewer.
    #[arg(long)]
    supervised_permissions: bool,
    /// How long a supervised permission request may wait for a reviewer.
    #[arg(long, default_value = "30s", value_parser = humantime::parse_duration)]
    permission_timeout: Duration,
    /// The ACP prefix `acp-host` serves. With `--sandbox`, each task's host
    /// serves a prefix under this one.
    #[arg(long, env = acp_nats::ENV_ACP_PREFIX, default_value = acp_nats::DEFAULT_ACP_PREFIX)]
    acp_prefix: String,
    /// How long to wait at startup for `acp-host` to serve the prefix before
    /// giving up. Ignored with `--sandbox`.
    #[arg(long, default_value = "2m", value_parser = humantime::parse_duration)]
    host_wait: Duration,
    #[command(flatten)]
    sandbox: SandboxArgs,
}

/// Running each task in a sandbox lease of its own. The Board worker must run
/// on the sandbox worker's host: the agent's port is forwarded to that host's
/// loopback. A broker API key, if needed, is read from `SANDBOX_API_KEY`.
#[derive(ClapArgs)]
struct SandboxArgs {
    /// Run each task in its own sandbox lease, with an `acp-host` started for it.
    #[arg(long, requires_all = ["sandbox_tenant", "repo_url"])]
    sandbox: bool,
    /// The NATS server of the sandbox broker; the ACP server when unset.
    #[arg(long, env = "SANDBOX_NATS_URL")]
    sandbox_nats_url: Option<String>,
    /// NATS user credentials file for the sandbox broker's server, for one that uses JWT accounts.
    #[arg(long, env = "SANDBOX_NATS_CREDS_FILE")]
    sandbox_nats_creds_file: Option<PathBuf>,
    /// The tenant the sandboxes are leased for.
    #[arg(long, env = "SANDBOX_TENANT")]
    sandbox_tenant: Option<String>,
    /// The lease program, a path on the sandbox worker's host that is visible
    /// inside the sandbox (under `/usr`) and allowed for the tenant.
    #[arg(long, default_value = "/usr/local/bin/board-acp-lease-agent")]
    sandbox_program: String,
    /// The port the lease program serves the agent on inside the sandbox.
    #[arg(long, default_value_t = board_acp_worker::DEFAULT_AGENT_PORT)]
    sandbox_port: u16,
    /// Environment for the lease program and the agent, as `KEY=VALUE`. Repeatable.
    #[arg(long = "sandbox-env")]
    sandbox_env: Vec<String>,
    /// A JSON file with the sandbox's egress policy, in the sandbox
    /// contract's `NetworkPolicy` form. The network is denied without one.
    #[arg(long)]
    sandbox_network_policy: Option<PathBuf>,
    #[arg(long, default_value_t = NonZeroU32::new(3600).unwrap_or(NonZeroU32::MIN))]
    sandbox_cpu_seconds: NonZeroU32,
    #[arg(long, default_value_t = NonZeroU32::new(8192).unwrap_or(NonZeroU32::MIN))]
    sandbox_memory_mib: NonZeroU32,
    /// How long a sandbox may live; the worker deletes it when the task ends.
    #[arg(long, default_value = "2h", value_parser = humantime::parse_duration)]
    sandbox_ttl: Duration,
    /// How long a granted sandbox has to start serving the agent.
    #[arg(long, default_value = "2m", value_parser = humantime::parse_duration)]
    sandbox_start_timeout: Duration,
    /// The repository each task's checkout is cloned from.
    #[arg(long)]
    repo_url: Option<String>,
    /// The commit to check out for a task without a `sha` label.
    #[arg(long, default_value = "HEAD")]
    default_sha: String,
    /// The `acp-host` binary started for each task.
    #[arg(long, default_value = "acp-host")]
    acp_host: PathBuf,
}

#[tokio::main]
async fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().collect();
    if stdio_bridge::is_bridge_invocation(&argv) {
        std::process::exit(stdio_bridge::run_bridge(&argv));
    }
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    ensure!(
        args.lease >= Duration::from_secs(3),
        "--lease must be at least 3s so renewals can keep up"
    );
    ensure!(
        !(args.sandbox.sandbox && args.supervised_permissions),
        "--supervised-permissions is not supported with --sandbox"
    );
    let token = SystemEnv.var("BOARD_TOKEN").ok();
    let board = board_client::connect(&args.endpoint, connectrpc::Protocol::Connect, token.as_deref(), None)?;

    let config = Config::new(
        AcpPrefix::new(args.acp_prefix.clone())?,
        NatsConfig::from_env(&SystemEnv),
    );
    let config = acp_nats::apply_timeout_overrides(config, &SystemEnv);
    let nats = acp_nats::nats::connect(config.nats(), acp_nats::nats_connect_timeout(&SystemEnv)).await?;
    let jetstream = NatsJetStreamClient::new(async_nats::jetstream::new(nats.clone()));
    let meter = trogon_telemetry::meter("board-acp-worker");
    let policy = if args.allow_permissions {
        PermissionPolicy::Allow
    } else {
        PermissionPolicy::Deny
    };

    let stop = CancellationToken::new();
    tokio::spawn({
        let stop = stop.clone();
        async move {
            trogon_std::signal::shutdown_signal().await;
            info!("Stopping after the current claim attempt");
            stop.cancel();
        }
    });
    // A sandboxed task's agent works in the sandbox's checkout, not here.
    let cwd = if args.sandbox.sandbox {
        args.cwd.clone()
    } else {
        std::fs::canonicalize(&args.cwd).with_context(|| format!("resolve --cwd {}", args.cwd.display()))?
    };
    let settings = WorkerSettings {
        board: args.board.clone(),
        channel: args.channel.clone(),
        labels: board_client::label_map(&args.labels)?,
        lease: args.lease,
        wait: args.wait,
        cwd,
    };
    if args.sandbox.sandbox {
        let sandboxes = match &args.sandbox.sandbox_nats_url {
            Some(url) => SandboxClient::connect_persistent(url, args.sandbox.sandbox_nats_creds_file.as_deref())
                .await
                .with_context(|| {
                    format!(
                        "connect to the sandbox broker's NATS at {}",
                        trogon_nats::redact_server_userinfo(url)
                    )
                })?,
            None => SandboxClient::from_client(nats.clone()),
        };
        let sandboxes = match SystemEnv.var("SANDBOX_API_KEY") {
            Ok(key) => sandboxes.with_api_key(key),
            Err(_) => sandboxes,
        };
        let runtime = SandboxRuntime {
            sandboxes,
            nats,
            jetstream,
            acp: config,
            meter,
            settings: sandbox_settings(&args, policy)?,
        };
        return board_acp_worker::run_sandboxed(&board, &runtime, &settings, &stop).await;
    }

    let bridge = Arc::new(Bridge::new(nats.clone(), jetstream, SystemClock, &meter, config));
    let client = if args.supervised_permissions {
        TaskClient::with_broker(
            policy,
            Arc::new(BoardPermissionResponder::new(
                board.clone(),
                args.board.clone(),
                args.permission_timeout,
            )),
        )
    } else {
        TaskClient::new(policy)
    };
    client.answer_live_probes(nats.clone());
    let client = Arc::new(client);
    let client_task = tokio::spawn(acp_nats::client::run(nats, client.clone(), bridge.clone()));
    run_shared(&board, bridge, client, client_task, &settings, args.host_wait, &stop).await
}

/// Run tasks on the agent `acp-host` already serves under the prefix.
async fn run_shared(
    board: &BoardClient,
    bridge: Arc<Bridge<async_nats::Client, SystemClock, NatsJetStreamClient>>,
    client: Arc<TaskClient>,
    mut client_task: tokio::task::JoinHandle<()>,
    settings: &WorkerSettings,
    host_wait: Duration,
    stop: &CancellationToken,
) -> Result<()> {
    let Some(agent) = board_acp_worker::initialize_when_served(bridge.as_ref(), host_wait, stop).await? else {
        client_task.abort();
        return Ok(());
    };
    client.set_agent_info(&agent);
    info!(agent = ?agent.agent_info, "Connected to the agent");
    // Without the client task nobody receives the agent's updates or answers
    // its permission requests, so its end stops the worker: the current task
    // is released and the process fails for its supervisor to restart.
    let worker = board_acp_worker::run(board, bridge.as_ref(), &client, settings, stop);
    tokio::pin!(worker);
    tokio::select! {
        result = &mut worker => {
            client_task.abort();
            result
        }
        ended = &mut client_task => {
            stop.cancel();
            if let Err(error) = worker.await {
                warn!(error = format!("{error:#}"), "The worker failed while stopping");
            }
            bail!("the ACP client task ended ({ended:?}); agent updates can no longer be received")
        }
    }
}

fn sandbox_settings(args: &Args, policy: PermissionPolicy) -> Result<SandboxSettings> {
    let sandbox = &args.sandbox;
    let tenant = sandbox
        .sandbox_tenant
        .as_deref()
        .context("--sandbox needs --sandbox-tenant")?;
    let repo_url = sandbox.repo_url.clone().context("--sandbox needs --repo-url")?;
    board_acp_worker::check_task_prefix(&args.acp_prefix)?;
    Ok(SandboxSettings {
        tenant: TenantId::new(tenant)?,
        program: sandbox.sandbox_program.clone(),
        port: sandbox.sandbox_port,
        repo_url,
        default_sha: sandbox.default_sha.clone(),
        env: board_client::label_map(&sandbox.sandbox_env)?,
        network: network_policy(sandbox.sandbox_network_policy.as_deref())?,
        cpu_seconds: sandbox.sandbox_cpu_seconds,
        memory_mib: sandbox.sandbox_memory_mib,
        ttl: sandbox.sandbox_ttl,
        start_timeout: sandbox.sandbox_start_timeout,
        acp_host: sandbox.acp_host.clone(),
        bridge: std::env::current_exe().context("locate this binary for the stdio bridge")?,
        acp_prefix: args.acp_prefix.clone(),
        policy,
    })
}

/// The policy in `path`, or deny-all without one.
fn network_policy(path: Option<&std::path::Path>) -> Result<NetworkPolicy> {
    let Some(path) = path else {
        return Ok(NetworkPolicy::DenyAll);
    };
    let raw = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&raw).with_context(|| format!("parse the network policy in {}", path.display()))
}
