//! Running each task in a sandbox lease of its own.
//!
//! For a claimed task the worker leases a sandbox whose workspace is a clone
//! of the repository at the task's commit, and whose program (see
//! [`crate::lease_agent`]) serves the agent's ACP stdio on a loopback port
//! inside it. The sandbox worker forwards that port to a loopback port on its
//! own host, so the Board worker must run on the same host. The worker then
//! starts an `acp-host` for the task on an ACP prefix of its own, whose agent
//! command is this binary as a stdio-to-TCP bridge to that port, and runs the
//! task over ACP on NATS as it does without a sandbox. Whatever the outcome,
//! the host is stopped, its streams deleted and the lease deleted.
//!
//! Setting it up, with the subprocess sandbox worker:
//!
//! - Install `board-acp-lease-agent` and the agent (`trogonai-agent`) under
//!   `/usr/local/bin` on the sandbox worker's host. A subprocess sandbox
//!   mounts `/usr` read-only and nothing else from the host, and its program
//!   gets no arguments, only the lease's environment.
//! - Allow the lease program for the tenant (`trogon-sandbox-admin
//!   image-policy set --tenant <tenant> --pattern /usr/local/bin/board-acp-lease-agent`).
//! - Run the Board worker on that host with `--sandbox`, `--sandbox-tenant`
//!   and `--repo-url`. A task's `sha` label picks the commit; without one the
//!   clone's default branch tip is used.
//!
//! The sandbox's network is denied unless `--sandbox-network-policy` names a
//! policy file. To let the agent reach its model, allow the model's host there;
//! the subprocess worker then routes the sandbox's traffic through its egress
//! proxy and sets `HTTPS_PROXY` for the agent.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::future::{Future, pending};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use acp_nats::{AcpPrefix, AgentHandler as _, Bridge, Config};
use agent_client_protocol::ErrorCode;
use anyhow::{Context, Result, bail};
use board_client::BoardClient;
use board_client::tasks::{self, HeldTask};
use board_client::trogonai::board::v1alpha1 as api;
use opentelemetry::metrics::Meter;
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_sandbox_client::SandboxClient;
use trogon_sandbox_contract::{
    BootMode, CloneAuth, GetSandboxDomainResponse, LeaseId, LeaseName, LeaseRequest, LeaseRequestKey, NetworkPolicy,
    OciImageRef, Port, ProviderKind, SandboxImage, SandboxSpec, SandboxSpecParts, TenantId, WorkspaceSource,
};
use trogon_std::time::SystemClock;

use crate::agent_client::{PermissionPolicy, TaskClient};
use crate::constants::{
    ACP_HOST_AGENT_ENV, AGENT_PORT_ENV, HOST_STREAMS, INITIALIZE_RETRY, LEASE_GRANT_TIMEOUT, LEASE_NAME_PREFIX,
    PROBE_HOLD, PROBE_INTERVAL, SANDBOX_WORKSPACE, SHA_LABEL, STDIO_BRIDGE_FLAG,
};
use crate::worker::{
    Claimed, ClientEndedError, Turn, WorkerSettings, claim, current_thread, fail, initialize_request, resumable,
    run_passes, work,
};

type TaskBridge = Bridge<async_nats::Client, SystemClock, NatsJetStreamClient>;

/// How each task's sandbox is leased and reached.
#[derive(Debug, Clone)]
pub struct SandboxSettings {
    pub tenant: TenantId,
    /// The lease program: an executable on the sandbox worker's host, visible
    /// inside the sandbox, and allowed for `tenant`.
    pub program: String,
    /// The port the lease program serves the agent on inside the sandbox.
    pub port: u16,
    /// The repository each task's workspace is cloned from.
    pub repo_url: String,
    /// The commit to check out when the task has no `sha` label.
    pub default_sha: String,
    /// Extra environment for the lease program and the agent it starts.
    pub env: BTreeMap<String, String>,
    /// The sandbox's egress policy; deny-all unless the agent needs to reach
    /// its model.
    pub network: NetworkPolicy,
    pub cpu_seconds: NonZeroU32,
    pub memory_mib: NonZeroU32,
    pub ttl: Duration,
    /// How long the lease program and the task's `acp-host` have to become
    /// ready once the sandbox is granted.
    pub start_timeout: Duration,
    /// The `acp-host` binary started for each task.
    pub acp_host: PathBuf,
    /// This binary, which `acp-host` runs as the stdio-to-TCP bridge.
    pub bridge: PathBuf,
    /// Each task's ACP prefix is this followed by a unique token.
    pub acp_prefix: String,
    pub policy: PermissionPolicy,
}

/// What the worker needs to start a task's sandbox and talk to its agent.
pub struct SandboxRuntime {
    pub sandboxes: SandboxClient,
    pub nats: async_nats::Client,
    pub jetstream: NatsJetStreamClient,
    /// The ACP configuration each task's prefix is applied to.
    pub acp: Config,
    pub meter: Meter,
    pub settings: SandboxSettings,
}

/// Run tasks one after another, each in a sandbox of its own, until `stop`
/// fires. An error means the worker can't go on: a task's ACP client ended.
pub async fn run_sandboxed(
    board: &BoardClient,
    runtime: &SandboxRuntime,
    settings: &WorkerSettings,
    stop: &CancellationToken,
) -> Result<()> {
    Box::pin(run_passes(stop, || run_one_sandboxed(board, runtime, settings, stop))).await
}

/// Claim one ready task and run it in a sandbox of its own.
pub async fn run_one_sandboxed(
    board: &BoardClient,
    runtime: &SandboxRuntime,
    settings: &WorkerSettings,
    stop: &CancellationToken,
) -> Result<Turn> {
    Box::pin(run_one_sandboxed_inner(board, runtime, settings, stop)).await
}

async fn run_one_sandboxed_inner(
    board: &BoardClient,
    runtime: &SandboxRuntime,
    settings: &WorkerSettings,
    stop: &CancellationToken,
) -> Result<Turn> {
    let Some((task, thread)) = claim(board, settings).await? else {
        return Ok(Turn::Idle);
    };
    if stop.is_cancelled() {
        tasks::release(board, &settings.board, &task).await?;
        return Ok(Turn::Stopped);
    }
    let key = format!("board-acp-worker-{}-{}", task.id, task.epoch());
    let request = lease_request(&runtime.settings, &key, &thread)?;
    let prefix = AcpPrefix::new(task_prefix(&runtime.settings.acp_prefix))?;
    let expires_at_ms = task.live_until(&thread)?;
    // A stop waits for the grant, and a grant the claim is lost during is
    // still finished and deleted: dropping the request mid-way could leave a
    // sandbox nobody deletes before its TTL.
    let grant = TaskSandbox::lease(runtime, &request, prefix);
    tokio::pin!(grant);
    let held = tasks::hold(board, &settings.board, &task, expires_at_ms, grant.as_mut(), pending()).await;
    let (held, abandoned) = finish_abandoned(grant, held).await;
    if let Some(sandbox) = abandoned {
        sandbox.close(runtime, false).await;
    }
    let mut sandbox = match held {
        Ok(Some(Ok(sandbox))) => sandbox,
        Ok(Some(Err(error))) => {
            let reason = format!("could not lease the task's sandbox: {error:#}");
            return fail(board, settings, &task, reason).await;
        }
        Ok(None) => bail!("the sandbox lease was given up without a stop"),
        Err(error) => return Err(error.context(format!("task {}", task.id))),
    };
    let thread_id = task.thread_id.clone();
    let turn = run_in(board, runtime, settings, &mut sandbox, task, stop).await;
    // A claim lost mid-turn leaves the sandbox for the task's next claim,
    // which gets it back by the lease's name and resumes the turn there.
    let keep_lease = turn.is_err() && resumable(board, settings, &thread_id).await;
    sandbox.close(runtime, keep_lease).await;
    turn
}

/// When holding the claim failed before `grant` finished, finish it, so a
/// sandbox granted after the claim was lost is still handed back to be
/// deleted. The grant's own timeout bounds the wait.
pub(crate) async fn finish_abandoned<S, G>(
    grant: Pin<&mut G>,
    held: Result<Option<G::Output>>,
) -> (Result<Option<G::Output>>, Option<S>)
where
    G: Future<Output = Result<S>>,
{
    match held {
        Err(error) => (Err(error), grant.await.ok()),
        held => (held, None),
    }
}

/// Start the agent in `sandbox` and run the task there.
async fn run_in(
    board: &BoardClient,
    runtime: &SandboxRuntime,
    settings: &WorkerSettings,
    sandbox: &mut TaskSandbox,
    task: HeldTask,
    stop: &CancellationToken,
) -> Result<Turn> {
    Box::pin(run_in_inner(board, runtime, settings, sandbox, task, stop)).await
}

async fn run_in_inner(
    board: &BoardClient,
    runtime: &SandboxRuntime,
    settings: &WorkerSettings,
    sandbox: &mut TaskSandbox,
    task: HeldTask,
    stop: &CancellationToken,
) -> Result<Turn> {
    let deadline = Instant::now() + runtime.settings.start_timeout;
    // The claim was renewed while the sandbox was granted, so each hold
    // starts from the expiry Board shows now.
    let thread = current_thread(board, &settings.board, &task.thread_id).await?;
    let connect = sandbox.connect(runtime, deadline);
    match hold_from(board, settings, &task, &thread, connect, stop.cancelled()).await {
        Ok(Some(Ok(()))) => {}
        Ok(Some(Err(error))) => {
            let reason = format!("could not start the agent in the task's sandbox: {error:#}");
            return fail(board, settings, &task, reason).await;
        }
        Ok(None) => {
            tasks::release(board, &settings.board, &task).await?;
            return Ok(Turn::Stopped);
        }
        Err(error) => return Err(error.context(format!("task {}", task.id))),
    }
    let thread = current_thread(board, &settings.board, &task.thread_id).await?;
    let claimed = Claimed { task, thread };
    let workspace = Path::new(SANDBOX_WORKSPACE);
    let client_task = sandbox
        .client_task
        .as_mut()
        .context("the task's ACP client was not started")?;
    // Without the client task nobody receives the agent's updates or answers
    // its permission requests, so its end stops the turn, releases the task
    // and stops the worker for its supervisor to restart.
    let turn_stop = stop.child_token();
    let turn = work(
        board,
        sandbox.bridge.as_ref(),
        &sandbox.client,
        settings,
        claimed,
        workspace,
        &turn_stop,
    );
    tokio::pin!(turn);
    tokio::select! {
        turn = &mut turn => turn,
        ended = client_task => {
            turn_stop.cancel();
            if let Err(error) = turn.await {
                warn!(error = format!("{error:#}"), "Could not settle the task after its ACP client ended");
            }
            Err(anyhow::Error::new(ClientEndedError(format!("{ended:?}"))))
        }
    }
}

/// Run `work` while renewing `task`'s claim, as [`tasks::hold`] does, from
/// the expiry `thread` shows.
async fn hold_from<T>(
    board: &BoardClient,
    settings: &WorkerSettings,
    task: &HeldTask,
    thread: &api::Thread,
    work: impl Future<Output = T>,
    stop: impl Future<Output = ()>,
) -> Result<Option<T>> {
    let expires_at_ms = task.live_until(thread)?;
    tasks::hold(board, &settings.board, task, expires_at_ms, work, stop).await
}

/// One task's sandbox: its lease, its `acp-host` and the ACP connection to it.
struct TaskSandbox {
    lease: LeaseId,
    prefix: AcpPrefix,
    host: Option<Child>,
    bridge: Arc<TaskBridge>,
    client: Arc<TaskClient>,
    client_task: Option<JoinHandle<()>>,
}

impl TaskSandbox {
    async fn lease(runtime: &SandboxRuntime, request: &LeaseRequest, prefix: AcpPrefix) -> Result<Self> {
        let granted = runtime.sandboxes.lease(request, LEASE_GRANT_TIMEOUT).await?;
        let lease = granted.lease_id;
        info!(lease = %lease, "Leased a sandbox for the task");
        let config = Config::new(prefix.clone(), runtime.acp.nats().clone())
            .with_operation_timeout(runtime.acp.operation_timeout())
            .with_prompt_timeout(runtime.acp.prompt_timeout());
        let bridge = Arc::new(Bridge::new(
            runtime.nats.clone(),
            runtime.jetstream.clone(),
            SystemClock,
            &runtime.meter,
            config,
        ));
        let client = TaskClient::in_sandbox(runtime.settings.policy, lease.clone());
        client.answer_live_probes(runtime.nats.clone());
        let client = Arc::new(client);
        Ok(Self {
            lease,
            prefix,
            host: None,
            bridge,
            client,
            client_task: None,
        })
    }

    /// Wait for the lease program, start the task's `acp-host` and initialize
    /// the agent through it.
    async fn connect(&mut self, runtime: &SandboxRuntime, deadline: Instant) -> Result<()> {
        let settings = &runtime.settings;
        let endpoint = wait_for_agent(&runtime.sandboxes, &self.lease, settings.port, deadline).await?;
        let mut host = Command::new(&settings.acp_host);
        host.env(acp_nats::ENV_ACP_PREFIX, self.prefix.as_str())
            .env(ACP_HOST_AGENT_ENV, agent_launch(&settings.bridge, &endpoint)?)
            .kill_on_drop(true);
        let host = self.host.insert(
            host.spawn()
                .with_context(|| format!("start {}", settings.acp_host.display()))?,
        );
        self.client_task = Some(tokio::spawn(acp_nats::client::run(
            runtime.nats.clone(),
            self.client.clone(),
            self.bridge.clone(),
        )));
        loop {
            if let Some(status) = host.try_wait()? {
                bail!("acp-host exited before the agent was ready: {status}");
            }
            match self.bridge.initialize(initialize_request()).await {
                Ok(agent) => {
                    self.client.set_agent_info(&agent);
                    info!(lease = %self.lease, agent = ?agent.agent_info, "Connected to the task's agent");
                    return Ok(());
                }
                // Nothing serves the prefix until the host has started and
                // reached the agent; any other answer is the agent's own.
                Err(error)
                    if error.code == ErrorCode::new(acp_nats::AGENT_UNAVAILABLE) && Instant::now() < deadline =>
                {
                    tokio::time::sleep(INITIALIZE_RETRY).await;
                }
                Err(error) => {
                    return Err(anyhow::Error::new(error).context("initialize the agent in the sandbox"));
                }
            }
        }
    }

    /// Stop the task's `acp-host`, delete its streams and, unless
    /// `keep_lease`, delete the lease. Failures are logged: the lease's TTL
    /// is the backstop.
    async fn close(mut self, runtime: &SandboxRuntime, keep_lease: bool) {
        if let Some(task) = self.client_task.take() {
            task.abort();
        }
        if let Some(mut host) = self.host.take()
            && let Err(error) = host.kill().await
        {
            warn!(%error, "Could not stop the task's acp-host");
        }
        for stream in HOST_STREAMS {
            let name = stream.stream_name(&self.prefix);
            if let Err(error) = runtime.jetstream.context().delete_stream(&name).await {
                warn!(stream = %name, %error, "Could not delete the task's ACP stream");
            }
        }
        if keep_lease {
            info!(lease = %self.lease, "Kept the task's sandbox for its next claim");
            return;
        }
        match runtime
            .sandboxes
            .delete_lease(runtime.settings.tenant.clone(), &self.lease)
            .await
        {
            Ok(()) => info!(lease = %self.lease, "Deleted the task's sandbox"),
            Err(error) => warn!(lease = %self.lease, %error, "Could not delete the task's sandbox"),
        }
    }
}

/// The lease for one claim of a task: the repository cloned at the task's
/// commit, the configured network policy, and the agent's port exposed. `key` makes a
/// retried request return the same sandbox. The lease is named after the
/// task, so while a lost claim's sandbox still runs, the next claim gets that
/// sandbox, with the agent's sessions and the turn's work in it, instead of
/// a new one.
pub(crate) fn lease_request(settings: &SandboxSettings, key: &str, thread: &api::Thread) -> Result<LeaseRequest> {
    let task = thread.task.as_option().context("missing task on sandbox thread")?;
    let mut env = settings.env.clone();
    env.insert(AGENT_PORT_ENV.to_owned(), settings.port.to_string());
    let spec = SandboxSpec::new(SandboxSpecParts {
        image: SandboxImage::Registry {
            reference: OciImageRef::parse_unqualified(&settings.program),
            pull_secret: None,
        },
        workspace: WorkspaceSource::Clone {
            url: settings.repo_url.clone(),
            sha: task_sha(thread).unwrap_or(&settings.default_sha).to_owned(),
            base_sha: None,
            auth: CloneAuth::None(Default::default()),
        },
        env,
        cpu_seconds: settings.cpu_seconds,
        memory_mib: settings.memory_mib,
        snapshot_out: None,
        // Explicit: a lease without a policy gets whatever network the
        // worker that takes it gives by default, which an unconfined worker
        // leaves open. A policy also keeps the lease off such workers.
        network_policy: Some(settings.network.clone()),
        mounts: Vec::new(),
        drives: Vec::new(),
        exposed_ports: vec![Port::new(settings.port)?],
        boot_mode: BootMode::default(),
        working_dir: None,
        user: None,
        privileged: Default::default(),
        wasi_capabilities: None,
        fs_policy: None,
        secret_bindings: Default::default(),
        vault_binding: None,
        platform: Default::default(),
        idle_timeout_seconds: None,
        no_ttl: Default::default(),
        idle_policy: None,
        vcpu_millis: None,
        disk_mib: None,
        retention: Default::default(),
    })?;
    Ok(LeaseRequest {
        tenant: settings.tenant.clone(),
        provider_pref: vec![ProviderKind::Subprocess],
        spec,
        ttl_seconds: u32::try_from(settings.ttl.as_secs()).unwrap_or(u32::MAX),
        idempotency_key: LeaseRequestKey::new(key)?,
        isolation_tier: None,
        host_imports: Vec::new(),
        required_capabilities: None,
        prewarm: Default::default(),
        tags: Default::default(),
        name: Some(LeaseName::new(format!("{LEASE_NAME_PREFIX}{}", task.id))?),
        persistent: Default::default(),
        native: None,
        region: None,
        fallback_regions: Vec::new(),
        operation_id: None,
    })
}

/// The commit the task asks for, from the `sha` label of its first message.
pub(crate) fn task_sha(thread: &api::Thread) -> Option<&str> {
    thread
        .messages
        .first()
        .and_then(|message| message.labels.get(SHA_LABEL))
        .map(String::as_str)
        .filter(|sha| !sha.trim().is_empty())
}

/// A per-task ACP prefix under `base`. It is longer than `base`, so check
/// `base` with [`check_task_prefix`] at startup.
fn task_prefix(base: &str) -> String {
    format!("{base}.task-{}", ulid::Ulid::generate().to_string().to_lowercase())
}

/// Whether every task prefix under `base` is a valid ACP prefix.
pub fn check_task_prefix(base: &str) -> Result<()> {
    AcpPrefix::new(task_prefix(base))
        .map(drop)
        .with_context(|| format!("--acp-prefix {base:?} leaves no room for a per-task suffix"))
}

/// An `ACP_HOST_AGENT` value in the JSON form `acp-host` accepts, so no path
/// needs quoting.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct AgentLaunch {
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
}

/// The `ACP_HOST_AGENT` value that runs this binary as the bridge to
/// `endpoint`.
pub(crate) fn agent_launch(bridge: &Path, endpoint: &str) -> Result<String> {
    let launch = AgentLaunch {
        command: bridge.to_string_lossy().into_owned(),
        args: vec![STDIO_BRIDGE_FLAG.to_owned(), endpoint.to_owned()],
    };
    Ok(serde_json::to_string(&launch)?)
}

/// Resolve the forwarded endpoint of the lease program's port and wait until
/// the program answers on it. Before the program listens, the sandbox's
/// forward accepts a connection and closes it at once; once it listens, the
/// connection stays open, since the program waits for the client to speak.
async fn wait_for_agent(sandboxes: &SandboxClient, lease: &LeaseId, port: u16, deadline: Instant) -> Result<String> {
    loop {
        match sandboxes.get_sandbox_domain(lease, port).await? {
            GetSandboxDomainResponse::Available { endpoint, .. } => {
                let endpoint = forwarded_address(&endpoint).to_owned();
                if answers(&endpoint).await {
                    return Ok(endpoint);
                }
            }
            GetSandboxDomainResponse::NotReady { .. } => {}
            other => bail!("the sandbox does not forward port {port}: {other:?}"),
        }
        if Instant::now() >= deadline {
            bail!("the lease program did not start serving port {port} in time");
        }
        tokio::time::sleep(PROBE_INTERVAL).await;
    }
}

/// `host:port` from an endpoint a worker may also write with a scheme.
pub(crate) fn forwarded_address(endpoint: &str) -> &str {
    endpoint
        .strip_prefix("tcp://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .unwrap_or(endpoint)
        .trim_end_matches('/')
}

/// Whether something holds a connection to `endpoint` open without speaking
/// first, as the lease program does.
pub(crate) async fn answers(endpoint: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect(endpoint).await else {
        return false;
    };
    let mut byte = [0];
    tokio::time::timeout(PROBE_HOLD, stream.read(&mut byte)).await.is_err()
}
