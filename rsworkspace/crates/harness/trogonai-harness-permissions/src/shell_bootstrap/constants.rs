pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// The flag the runtime recognises when a bootstrap calls it back.
pub const CONTROL_FLAG: &str = "--trogonai-internal-terminal-control";

/// The event a shell announces once its startup files have finished.
pub const SHELL_READY_EVENT: &str = "shell-ready";

/// The event a shell announces just before the command itself runs.
pub const COMMAND_STARTED_EVENT: &str = "command-started";

/// What the shell exits with when the bootstrap itself could not proceed.
///
/// It is distinct from any status the command could plausibly return, so a caller can tell "the
/// command failed" apart from "the command never started".
pub const BOOTSTRAP_FAILURE_STATUS: i32 = 125;
