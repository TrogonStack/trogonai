use std::time::Duration;

pub(crate) const APPEND: &str = "printf '%s' \"$2\" | base64 -d >> \"$1\"";

pub(crate) const CODE_MEMORY_NOT_SAVED: &str = "memory_not_saved";

pub(crate) const CODE_TRY_AGAIN: &str = "try_again";

pub(crate) const CREATE_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) const DEFAULT_FILE_MODE: u32 = 0o644;

pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(35);

pub(crate) const DISCARD: &str = "rm -f -- \"$1\"";

pub(crate) const EXEC_GRACE: Duration = Duration::from_secs(20);

pub(crate) const FILE_CHUNK: usize = 48 * 1024;

pub(crate) const FILE_SHELL_SECONDS: u32 = 30;

pub(crate) const FINISH: &str = "chmod -- \"$3\" \"$1\" && mv -f -- \"$1\" \"$2\"";

pub(crate) const LEDGER_FILE: &str = "dispatch.db";

pub(crate) const MAKE_TEMP: &str = "mkdir -p -- \"$(dirname -- \"$1\")\" && mktemp -- \"$1.trogon.XXXXXX\"";

pub(crate) const MAKE_WORKSPACE: &str = "mkdir -p -- \"$1\"";

pub(crate) const MAX_COMMAND_BYTES: usize = 120_000;

pub(crate) const MAX_FILES: usize = 256;

pub(crate) const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

pub(crate) const MAX_FILE_MODE: u32 = 0o7777;

/// The most leases one worker may hold.
pub const MAX_LEASES_LIMIT: usize = 128;

pub(crate) const MAX_MEMORY_MIB: u32 = 32 * 1024;

pub(crate) const MAX_TIMEOUT_SECONDS: u32 = 600;

/// The largest vCPU count this worker advertises, in the wire's millis.
pub const MAX_VCPU_MILLIS: u32 = 4000;

pub(crate) const META_ATTEMPT: &str = "trogon_dispatch_attempt";

pub(crate) const META_LEASE: &str = "trogon_lease";

pub(crate) const META_NAME: &str = "trogon_attempt_name";

pub(crate) const META_OWNER: &str = "trogon_owner";

pub(crate) const MIN_VCPU_MILLIS: u32 = 1000;

pub(crate) const OPERATIONS_SUBJECT: &str = "sandbox.provider.agent37.*.*";

pub(crate) const OWNER_FILE: &str = "owner";

pub(crate) const POLL: Duration = Duration::from_millis(250);

pub(crate) const READ_CHUNK_BYTES: usize = 192 * 1024;

pub(crate) const READ_CHUNK_SCRIPT: &str = "test -e \"$1\" || exit 3; test -f \"$1\" || exit 1; tmp=$(mktemp) || exit 1; trap 'rm -f -- \"$tmp\"' EXIT; dd if=\"$1\" of=\"$tmp\" bs=196608 skip=\"$2\" count=1 status=none || exit 1; base64 -w 0 \"$tmp\"";

pub(crate) const READ_EXIT_NOT_FOUND: i32 = 3;

pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) const RETRY_ATTEMPTS: usize = 5;

pub(crate) const STATE_LOCK_FILE: &str = "worker.lock";

pub(crate) const EXEC_STREAM_LIMIT: usize = 512 * 1024;

/// The inner shell runs the command in the background of a shell that traps the TERM `timeout` sends: the trap
/// writes the marker, passes TERM on and escalates to KILL after a second. It uses no single quote, so it can sit
/// inside the outer `'...'`.
pub(crate) const CAPTURE_SCRIPT: &str = concat!(
    "d=$(mktemp -d) || exit 125; trap 'rm -rf -- \"$d\"' EXIT; tok=$1; limit=$2; cwd=$3; shift 3; ",
    "timeout -k 1s \"$limit\" /bin/sh -c '",
    "t=$1; c=; ",
    "f() { : >\"$t\"; if [ -n \"$c\" ]; then kill -TERM \"$c\" 2>/dev/null; { sleep 1; kill -KILL \"$c\" 2>/dev/null; } & fi; }; ",
    "trap f TERM; : >\"$t.armed\"; cd -- \"$2\" || exit 1; shift 2; ",
    "env -- \"$@\" & c=$!; ",
    "if [ -e \"$t\" ]; then kill -TERM \"$c\" 2>/dev/null; fi; ",
    "wait \"$c\"; r=$?; ",
    "while kill -0 \"$c\" 2>/dev/null; do wait \"$c\"; r=$?; done; ",
    "exit $r",
    "' sandbox-exec \"$d/timedout\" \"$cwd\" \"$@\"; rc=$?; flag=0; ",
    "if [ -e \"$d/timedout\" ]; then flag=1; ",
    "elif [ ! -e \"$d/timedout.armed\" ] && [ \"$rc\" -lt 125 -o \"$rc\" -gt 127 ]; then flag=1; fi; ",
    "printf '\\n%s:%s:%s\\n' \"$tok\" \"$rc\" \"$flag\" >&2; exit 0",
);

/// Instance shapes Agent37 offers on its default type, as (vCPUs, memory in GB), smallest first.
pub(crate) const SHAPES: [(u32, u32); 4] = [(2, 4), (4, 8), (4, 16), (4, 32)];

/// The low bit of the funding state: set while the wallet has refused this worker.
pub(crate) const UNFUNDED: u64 = 1;
