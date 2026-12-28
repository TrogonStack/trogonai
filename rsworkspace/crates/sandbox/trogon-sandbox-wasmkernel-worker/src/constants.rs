use std::time::Duration;

use trogon_sandbox_contract::ProviderKind;

pub(crate) const PROVIDER: ProviderKind = ProviderKind::Wasmkernel;

/// What a host may take to start its sandbox from the prepared base, on top of building that base.
pub(crate) const START_LIMIT: Duration = Duration::from_secs(120);
/// What a host may take to end once its stdin closed, before it is killed. It takes some 15 ms.
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(2);
/// How long a cleanup waits to see that a host is gone before it reports failure.
pub(crate) const GONE_LIMIT: Duration = Duration::from_secs(10);
pub(crate) const GONE_CHECK_INTERVAL: Duration = Duration::from_millis(50);
/// Frames on their way to one host. Only file operations put data in one.
pub(crate) const QUEUED_REQUESTS: usize = 4;
/// How long past its time limit a host may take to report a command's end. wasmkernel needs up to 4 s to kill one that
/// does not go. A host that takes longer is broken and its lease ends.
pub(crate) const REPLY_GRACE: Duration = Duration::from_secs(10);

/// File operations of a lease at once. The host holds up to 16 MiB for each, and the worker the request and its reply.
pub(crate) const FILE_REQUESTS: usize = 2;
/// Signals of a lease at once, so that one still reaches a lease that is busy with commands and files.
pub(crate) const SIGNAL_REQUESTS: usize = 1;
/// Output of one command that waits to be streamed. With chunks of 64 KiB this is 4 MiB.
pub(crate) const QUEUED_CHUNKS: usize = 64;
/// How long a finished command's reply waits for the rest of its output to be streamed.
pub(crate) const PUBLISH_LIMIT: Duration = Duration::from_secs(3);
/// Finished detached commands of a lease that can still be polled. Each keeps at most 1 MiB of each stream.
pub(crate) const FINISHED_COMMANDS: usize = 32;
/// Guest scripts behind file operations and signals.
pub(crate) const SCRIPT_LIMIT: Duration = Duration::from_secs(60);
pub(crate) const MAX_SCRIPT_ERROR_BYTES: usize = 4 << 10;
/// What a script prints when it answers with a few numbers.
pub(crate) const SHORT_ANSWER_BYTES: usize = 4 << 10;
/// Sends signal `$1` to the process group `$2`, a negative number. Busybox takes no `--` here.
pub(crate) const SIGNAL_SCRIPT: &str = r#"kill "-$1" "$2""#;
/// Makes a lease's working folder `$1` for the account `$2`. One the base already has is left as it is.
pub(crate) const WORKING_DIR_SCRIPT: &str = r#"[ -d "$1" ] || { mkdir -p -- "$1" && chown "$2" -- "$1"; }"#;
pub(crate) const SIGKILL: u8 = 9;
/// What a killed command may take to be reported ended.
pub(crate) const KILL_LIMIT: Duration = Duration::from_secs(10);

/// The host cuts output at its end and the contract drops the middle, so the host passes everything on and the worker
/// drops.
pub(crate) const UNCUT_OUTPUT_BYTES: u64 = i64::MAX as u64;
/// The largest file one read returns. A larger one does not fit in one reply once encoded.
pub(crate) const MAX_READ_BYTES: usize = 32 << 20;
/// What a listing may print. Entries past it are left out and the listing says so.
pub(crate) const MAX_LISTING_BYTES: usize = 16 << 20;
/// Variables a lease may set for all its commands, so that half of what a command can carry stays free.
pub(crate) const MAX_LEASE_ENV_BYTES: usize = 32 << 10;

/// Verbs served at once by the worker.
pub(crate) const MAX_SERVED_REQUESTS: usize = 256;
pub(crate) const DRAIN_LIMIT: Duration = Duration::from_secs(30);
pub(crate) const CLEANUP_RETRY_INTERVAL: Duration = Duration::from_secs(15);

pub(crate) const LEDGER_FILE: &str = "dispatch.sqlite";
pub(crate) const LEASES_DIR: &str = "leases";
/// The folder of one lease that its host locks.
pub(crate) const HOST_STATE_DIR: &str = "state";
