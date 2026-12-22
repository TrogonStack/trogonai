use std::time::Duration;

/// Native options this worker accepts under `native.local_docker`.
pub(crate) const NATIVE_OPTION_KEYS: &[&str] = &["pids_limit", "shm_size_mib"];

/// Most output a readiness probe can look back over, per execution.
pub(crate) const PROCESS_OUTPUT_TAIL: usize = 256 * 1024;

/// How often a readiness wait re-evaluates its probe.
pub(crate) const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);

pub(crate) const STOP_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Most process identities a signal scan may report back. A container with
/// more live processes than this is reported as unconfirmed rather than read
/// without bound.
pub(crate) const MAX_FAMILY_MEMBERS: usize = 4096;

/// Succeeds when something listens on the TCP port `$1` (four hex digits)
/// in this network namespace. Reads the kernel table, so it needs only `grep`.
pub(crate) const TCP_LISTEN_SCRIPT: &str =
    r#"grep -qiE "^ *[0-9]+: [0-9A-F]+:$1 [0-9A-F]+:[0-9A-F]+ 0A " /proc/net/tcp /proc/net/tcp6 2>/dev/null"#;

/// Reports `gone` (exit 0) only with affirmative evidence that the PID named as `"$1"` is no longer the live
/// process whose `/proc` stat start time (field 22) is `"$2"`: no such PID exists, the PID now belongs to a
/// different process, or the pinned process is a zombie. It reports `alive` (exit 0) when the pinned process is
/// still that exact live process. Every other outcome — `/proc` not visible, the stat unreadable or malformed,
/// a missing reader — is an abnormal exit with a reason on stderr, which the caller must treat as unproven.
/// This is the pinned-identity check an owner-side retirement of a destroyed command custody runs before it
/// may take a family away from its supervisor, and before it may settle on a census rooted at the command.
pub(crate) const PINNED_IDENTITY_SCRIPT: &str = r#"pid="$1"; start="$2"
[ -e /proc/self/stat ] || { printf untrusted >&2; exit 43; }
stat_file="/proc/$pid/stat"
if [ ! -e "$stat_file" ]; then printf gone; exit 0; fi
stat=$(cat "$stat_file" 2>/dev/null) || { printf unreadable >&2; exit 43; }
case $stat in *")"*) ;; *) printf malformed >&2; exit 43 ;; esac
rest=${stat##*)}
set -- $rest
case "${20}" in ""|*[!0-9]*) printf malformed >&2; exit 43 ;; esac
if [ "${20}" != "$start" ]; then printf gone; exit 0; fi
if [ "$1" = "Z" ]; then printf gone; exit 0; fi
printf alive; exit 0"#;

/// How long a stdin write waits for the process to accept it before the
/// caller is told to retry with the same sequence number.
pub(crate) const STDIN_WRITE_DEADLINE: Duration = Duration::from_secs(5);

/// How long a write the process already started may take to finish before
/// stdin is declared broken.
pub(crate) const STDIN_STARTED_WRITE_DEADLINE: Duration = Duration::from_secs(30);

pub(crate) const EXEC_ID_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Writes queued toward the exec's stdin before callers see backpressure.
pub(crate) const STDIN_QUEUE_DEPTH: usize = 16;

/// How much of stderr a [`OutputRetention::StreamOnly`] execution keeps for
/// `poll_command`.
pub(crate) const STREAM_ONLY_STDERR_TAIL: usize = 64 * 1024;

pub(crate) const EXECUTION_ID_ENV: &str = trogon_sandbox_contract::CommandEnv::RESERVED_KEY;

pub(crate) const SIGNAL_EXEC_USER: &str = "0";

/// The first pause between scans for a command whose process does not exist
/// yet. Each scan is an exec of its own, so the pause doubles up to
/// [`SIGNAL_RESCAN_MAX`] to spare an engine that is already slow.
pub(crate) const SIGNAL_RESCAN_INTERVAL: Duration = Duration::from_millis(250);

pub(crate) const SIGNAL_RESCAN_MAX: Duration = Duration::from_secs(2);

/// How long a caller's signal waits for the command's process to appear. It
/// ends before the client's 10 s request timeout, so the caller still gets the
/// answer.
pub(crate) const KILL_APPEAR_LIMIT: Duration = Duration::from_secs(8);

/// How long a passed deadline waits for the command's process to appear, so
/// the command cannot outlive its deadline by starting late. First output on a
/// loaded rootless Podman engine took up to 44 s (#3123).
pub(crate) const DEADLINE_APPEAR_LIMIT: Duration = Duration::from_secs(60);

pub(crate) const OUTPUT_SETTLE_GRACE: Duration = Duration::from_secs(5);

/// How long a wait outside a targeted cleanup gives a killed container to
/// disappear while the engine removes no container at all. Removal of a single
/// container on a loaded rootless Podman engine took up to 7 s.
pub(crate) const CONTAINER_DISPOSAL_TIMEOUT: Duration = Duration::from_secs(15);

/// The longest a removal wait outside a targeted cleanup runs, however much
/// progress the engine makes removing other containers.
pub(crate) const REMOVAL_WAIT_CEILING: Duration = Duration::from_secs(300);

/// How long removal waits pause before subscribing again to the engine's
/// removal events after the subscription ends or fails.
pub(crate) const ENGINE_EVENTS_RETRY: Duration = Duration::from_secs(1);

/// The longest break in following the engine's events that still counts as
/// following them: the next wait takes over within one [`ENGINE_EVENTS_RETRY`].
pub(crate) const ENGINE_EVENTS_HANDOVER: Duration = ENGINE_EVENTS_RETRY.saturating_mul(2);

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

/// How long a failed command launch waits for its supervisor to end before its outcome stays unproven.
pub(crate) const WITHDRAW_LIMIT: Duration = Duration::from_secs(10);

const CAP_CHOWN: u64 = 1 << 0;
const CAP_DAC_OVERRIDE: u64 = 1 << 1;
const CAP_FOWNER: u64 = 1 << 3;
const CAP_FSETID: u64 = 1 << 4;
const CAP_KILL: u64 = 1 << 5;
const CAP_SETGID: u64 = 1 << 6;
const CAP_SETUID: u64 = 1 << 7;

/// The capabilities a container's processes may still hold for a cancellable launch: the worker's
/// own drop-all baseline, `ContainerHardening::RETAINED_CAPABILITIES`, and nothing more. The bit
/// numbers follow the Linux capability ABI.
pub(crate) const STRONG_LAUNCH_CAPABILITIES: u64 =
    CAP_CHOWN | CAP_DAC_OVERRIDE | CAP_FOWNER | CAP_FSETID | CAP_KILL | CAP_SETGID | CAP_SETUID;

/// The user the capability probe runs as: an explicit numeric root, so the reported masks witness
/// the container's configuration and never depend on the launch's user.
pub(crate) const CAPABILITY_PROBE_USER: &str = "0";
