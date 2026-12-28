use std::time::Duration;

use acp_nats::nats::AcpStream;

/// Largest future a worker entry point may put on its caller's stack (#2536).
#[cfg(test)]
pub(crate) const ENTRY_FUTURE_LIMIT: usize = 4 * 1024;

pub(crate) const LIVE_RUN_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Pause after a failed claim or a lost lease before claiming again.
pub(crate) const RETRY_AFTER: Duration = Duration::from_secs(5);

/// The first argument that makes the worker binary a stdio-to-TCP bridge, the
/// agent command a task's `acp-host` runs to reach the agent in the task's
/// sandbox.
pub(crate) const STDIO_BRIDGE_FLAG: &str = "--stdio-to-tcp";

/// The task label naming the commit a sandboxed task's checkout starts at.
pub(crate) const SHA_LABEL: &str = "sha";

/// Each task's sandbox lease is named this followed by the task's id, so the
/// task's next claim finds a sandbox a lost claim left running.
pub(crate) const LEASE_NAME_PREFIX: &str = "board-task-";

/// Where a subprocess sandbox mounts the lease's workspace; the agent's
/// session works there.
pub(crate) const SANDBOX_WORKSPACE: &str = "/workspace";

/// The environment variable that tells the lease program which port to serve
/// the agent on, inside the sandbox.
pub const AGENT_PORT_ENV: &str = "BOARD_ACP_AGENT_PORT";

/// The environment variable naming the agent command the lease program runs
/// for each connection, as a whitespace-separated command line.
pub const AGENT_COMMAND_ENV: &str = "BOARD_ACP_AGENT_COMMAND";

/// The port the lease program serves the agent on when none is set.
pub const DEFAULT_AGENT_PORT: u16 = 7400;

/// The agent command the lease program runs when none is set.
pub(crate) const DEFAULT_AGENT_COMMAND: &str = "trogonai-agent acp";

/// Where the lease program looks for a bare agent command when the sandbox
/// gives it no `PATH`.
pub(crate) const DEFAULT_SEARCH_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// How long a lease request may wait for the sandbox to be launched, which
/// includes cloning the repository.
pub(crate) const LEASE_GRANT_TIMEOUT: Duration = Duration::from_secs(600);

/// How long a readiness probe keeps its connection open: one the sandbox's
/// port forward has not closed by then reached the lease program.
pub(crate) const PROBE_HOLD: Duration = Duration::from_millis(500);

/// Pause between readiness probes of a starting sandbox.
pub(crate) const PROBE_INTERVAL: Duration = Duration::from_millis(250);

/// Pause between `initialize` attempts while a task's `acp-host` starts.
pub(crate) const INITIALIZE_RETRY: Duration = Duration::from_secs(1);

/// First pause between `initialize` attempts while the shared `acp-host`
/// is not serving yet; it doubles up to [`HOST_WAIT_BACKOFF_MAX`].
pub(crate) const HOST_WAIT_BACKOFF_START: Duration = Duration::from_millis(250);

/// Longest pause between `initialize` attempts while waiting for `acp-host`.
pub(crate) const HOST_WAIT_BACKOFF_MAX: Duration = Duration::from_secs(5);

/// How long the stdio bridge keeps trying to connect to the agent's endpoint.
pub(crate) const BRIDGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Pause between the stdio bridge's connection attempts.
pub(crate) const BRIDGE_CONNECT_RETRY: Duration = Duration::from_millis(200);

/// The JetStream streams `acp-host` creates for its prefix. A task's host
/// runs on a prefix of its own, so they are deleted with the task's sandbox.
pub(crate) const HOST_STREAMS: [AcpStream; 3] = [AcpStream::Commands, AcpStream::Responses, AcpStream::ClientOps];

/// The environment variable `acp-host` reads its agent command from.
pub(crate) const ACP_HOST_AGENT_ENV: &str = "ACP_HOST_AGENT";

/// Read buffer size for the bridges between sockets and pipes.
pub(crate) const COPY_BUFFER: usize = 16 * 1024;

/// The `_meta` key under which the worker sends a prompt's operation id.
pub(crate) const OPERATION_META: &str = "trogonai";

/// The error an agent answers a prompt with while another turn in the
/// session is still running.
pub(crate) const OPERATION_ACTIVE: i32 = -32020;

/// Pause before sending a prompt again while another turn is running.
pub(crate) const ACTIVE_TURN_RETRY: Duration = Duration::from_secs(1);

/// How long a live-run probe waits for the agent's `session/status` before
/// it goes unanswered. Board waits longer than this for the reply.
pub(crate) const PROBE_STATUS_TIMEOUT: Duration = Duration::from_secs(1);
