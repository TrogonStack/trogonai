use std::time::Duration;

pub(super) const TRACE_SCOPE: &str = "core";

/// The first argument a re-run of the runtime carries when it is a supervisor.
pub const FOREGROUND_SESSION_TOKEN: &str = "__trogonai_foreground_session__";

/// How long a parent waits for a supervisor to say its session exists.
pub const SETUP_TIMEOUT: Duration = Duration::from_millis(5000);

/// How long a target is left to shut down cleanly before it is killed.
pub(super) const TERMINATION_GRACE: Duration = Duration::from_millis(700);

/// How long a finished target's descendants are chased after it.
pub(super) const CLEANUP_WAIT: Duration = Duration::from_millis(250);

/// How long the supervisor waits between two readings of the process table.
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(1);

/// How many readings in a row must find nothing before a tree counts as empty.
///
/// One is not enough. A process that exited between two readings and a process
/// that has not been started yet look the same in a single reading, and a
/// forked child appears only after its parent has already gone.
pub(super) const QUIET_SCANS: u8 = 2;

/// The code a supervisor exits with when the target never started.
pub const LAUNCH_FAILURE_EXIT_CODE: u8 = 125;

/// How many random bytes make the nonce that tags a launch-failure line.
pub const FAILURE_NONCE_BYTES: usize = 16;

/// What a launch-failure line starts with.
///
/// A NUL first, because the line goes out on the same standard error the target
/// would have written to and a command may legitimately print anything else.
pub const LAUNCH_FAILURE_PREFIX: &str = "\u{0}TROGONAI_FOREGROUND_EXEC_FAILED:";

/// How much of an error name a launch-failure line may carry.
///
/// A cap rather than a set: a name longer than this is a line that was never
/// written by a supervisor, and reading it as one would be reading whatever the
/// command happened to print.
pub const LAUNCH_ERROR_NAME_BYTES: usize = 64;

/// How long the parent waits on the ready byte before looking up again.
///
/// Short enough that a person who cancels while a session is being set up is
/// answered without waiting out the whole setup allowance.
pub const READY_POLL: Duration = Duration::from_millis(50);
