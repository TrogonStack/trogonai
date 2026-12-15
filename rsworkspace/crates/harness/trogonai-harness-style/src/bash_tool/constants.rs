/// The name the model calls the tool by.
pub const BASH_TOOL_NAME: &str = "bash";

/// The seconds a command runs when its call names no timeout.
pub const DEFAULT_TIMEOUT_S: u64 = 120;

/// The most seconds a call may give its command.
pub const MAX_TIMEOUT_S: u64 = 3_600;

/// The shell every command runs in.
pub(super) const BASH_PROGRAM: &str = "bash";

/// Sends standard error into standard output, then becomes a login shell
/// running the command passed as its first argument.
///
/// Both streams share one pipe, so their lines arrive in the order they were
/// written. The command travels as an argument, never spliced into this text.
pub(super) const COMBINED_OUTPUT_SCRIPT: &str = "exec 2>&1; exec bash -lc \"$1\"";

/// What the model is told the tool does.
pub(super) const DESCRIPTION: &str = "Run a command with `bash -lc` in the workspace root and wait for it. \
Returns standard output and standard error together, followed by the exit code and the time it took.";

/// The argument holding the command line.
pub(super) const COMMAND_FIELD: &str = "command";

/// The argument holding the timeout in seconds.
pub(super) const TIMEOUT_FIELD: &str = "timeout_s";

/// The argument holding the caller's note about the command.
pub(super) const DESCRIPTION_FIELD: &str = "description";
