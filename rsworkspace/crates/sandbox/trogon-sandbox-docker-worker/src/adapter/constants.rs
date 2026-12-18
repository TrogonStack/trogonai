use std::time::Duration;

/// Native options this worker accepts under `native.local_docker`.
pub(crate) const NATIVE_OPTION_KEYS: &[&str] = &["pids_limit", "shm_size_mib"];

/// Most output a readiness probe can look back over, per execution.
pub(crate) const PROCESS_OUTPUT_TAIL: usize = 256 * 1024;

/// How often a readiness wait re-evaluates its probe.
pub(crate) const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long stop waits, after SIGKILL, for the execution to be recorded as
/// finished.
pub(crate) const STOP_KILL_SETTLE: Duration = Duration::from_secs(5);

pub(crate) const STOP_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Succeeds when something listens on the TCP port `$1` (four hex digits)
/// in this network namespace. Reads the kernel table, so it needs only `grep`.
pub(crate) const TCP_LISTEN_SCRIPT: &str =
    r#"grep -qiE "^ *[0-9]+: [0-9A-F]+:$1 [0-9A-F]+:[0-9A-F]+ 0A " /proc/net/tcp /proc/net/tcp6 2>/dev/null"#;

/// How long a stdin write waits for the process to accept it before the
/// caller is told to retry with the same sequence number.
pub(crate) const STDIN_WRITE_DEADLINE: Duration = Duration::from_secs(5);

/// How long a write the process already started may take to finish before
/// stdin is declared broken.
pub(crate) const STDIN_STARTED_WRITE_DEADLINE: Duration = Duration::from_secs(30);

/// How long kill waits for a just-started exec to record its Docker exec id.
pub(crate) const EXEC_ID_WAIT: Duration = Duration::from_secs(2);

pub(crate) const EXEC_ID_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Writes queued toward the exec's stdin before callers see backpressure.
pub(crate) const STDIN_QUEUE_DEPTH: usize = 16;

/// How much of stderr a [`OutputRetention::StreamOnly`] execution keeps for
/// `poll_command`.
pub(crate) const STREAM_ONLY_STDERR_TAIL: usize = 64 * 1024;

pub(crate) const EXECUTION_ID_ENV: &str = trogon_sandbox_contract::CommandEnv::RESERVED_KEY;

pub(crate) const SIGNAL_EXEC_USER: &str = "0";

pub(crate) const OUTPUT_SETTLE_GRACE: Duration = Duration::from_secs(5);

/// How long a wait outside a targeted cleanup gives one killed container to
/// disappear when the worker is waiting on no other removal. Removal of a
/// single container on a loaded rootless Podman engine took up to 7 s.
pub(crate) const CONTAINER_DISPOSAL_TIMEOUT: Duration = Duration::from_secs(15);

/// How much longer a removal wait outside a targeted cleanup gets for each
/// removal the worker has in flight alongside it. Rootless Podman removes
/// containers one at a time and in no fixed order: the last of 16 killed
/// together was gone up to 32 s after the kill on a shared Linux bench box,
/// about 2 s for each of the others.
pub(crate) const QUEUED_REMOVAL_ALLOWANCE: Duration = Duration::from_secs(2);

/// How much of the broker's reply window a targeted cleanup may spend on
/// removal waits. The rest covers the reply itself and the ledger write after
/// the teardown.
pub(crate) const TARGETED_CLEANUP_BUDGET: Duration =
    Duration::from_secs(trogon_sandbox_protocol::WORKER_CLEANUP_REPLY_TIMEOUT.as_secs() - 5);

/// The least time a removal wait gets once [`TARGETED_CLEANUP_BUDGET`] is
/// spent, enough for a check to see a container that is already gone. A cleanup
/// makes at most three waits, so the minimums fit the rest of the reply window.
pub(crate) const MIN_REMOVAL_WAIT: Duration = Duration::from_secs(1);

/// How long a deferred removal waits, after a targeted cleanup has answered,
/// for the stopped container to disappear.
pub(crate) const DEFERRED_REMOVAL_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) const DEFERRED_REMOVAL_POLL: Duration = Duration::from_millis(250);

/// How often a targeted cleanup checks whether its killed container has stopped.
pub(crate) const STOP_POLL: Duration = Duration::from_millis(50);

pub(crate) const OP_QUEUED: u8 = 0;

pub(crate) const OP_STARTED: u8 = 1;

pub(crate) const OP_CANCELLED: u8 = 2;

pub(crate) const COMMAND_CUSTODY_BUCKET: &str = "sandbox-docker-command-custody";

pub(crate) const MAX_CUSTODY_RECORD_BYTES: usize = 8192;

pub(crate) const MAX_ARTIFACT_BYTES: usize = 64 * 1024 * 1024;

pub(crate) const OWNER_LABEL: &str = "sandbox.trogon.live/owner";

pub(crate) const DIGEST_LABEL: &str = "sandbox.trogon.live/command-runtime-digest";

pub(crate) const NONCE_LABEL: &str = "sandbox.trogon.live/command-runtime-registration";

pub(crate) const RUNTIME_FILE_NAME: &str = "supervisor";

/// Region an S3 volume uses when the worker is not configured with one.
pub(crate) const DEFAULT_VOLUME_REGION: &str = "us-east-1";

/// How many times a checkpoint tries to unpause its source before retiring the lease.
pub(crate) const THAW_ATTEMPTS: u32 = 3;
