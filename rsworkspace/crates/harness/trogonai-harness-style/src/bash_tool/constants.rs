/// The name the model calls the tool by.
pub const BASH_TOOL_NAME: &str = "bash";

/// The seconds a command runs when its call names no timeout.
pub const DEFAULT_TIMEOUT_S: u64 = 120;

/// The most seconds a shared or compatibility call may give its command.
pub const MAX_TIMEOUT_S: u64 = 3_600;

/// The most seconds a FreeHand call may give its command.
pub(super) const FREEHAND_MAX_TIMEOUT_S: u64 = 86_400;

/// The shell every command runs in.
pub(super) const BASH_PROGRAM: &str = "bash";

/// Sends standard error into standard output, then becomes a login shell
/// running the command passed as its first argument.
///
/// Both streams share one pipe, so their lines arrive in the order they were
/// written. The command travels as an argument, never spliced into this text.
pub(super) const LOGIN_OUTPUT_SCRIPT: &str = "exec 2>&1; exec bash -lc \"$1\"";

/// Sends standard error into standard output, then becomes a non-login shell
/// running the command passed as its first argument.
pub(super) const NONLOGIN_OUTPUT_SCRIPT: &str = "exec 2>&1; exec \"$BASH\" -c \"$1\"";

/// Propagate Pi's offline mode in the child without reading or changing the parent environment.
pub(super) const PI_OFFLINE_SCRIPT: &str =
    r#"case "$PI_OFFLINE" in 1|[Tt][Rr][Uu][Ee]|[Yy][Ee][Ss]) export PI_OFFLINE=1 PI_SKIP_VERSION_CHECK=1;; esac; "#;

/// What the model is told the tool does.
pub(super) const DESCRIPTION: &str = "Run a command with `bash -lc` in the workspace root and wait for it. \
Returns standard output and standard error together, followed by the exit code and the time it took.";

/// The argument holding the command line.
pub(super) const COMMAND_FIELD: &str = "command";

/// The argument holding a FreeHand or shared timeout in seconds.
pub(super) const TIMEOUT_S_FIELD: &str = "timeout_s";

/// The argument holding a Pi timeout in seconds.
pub(super) const TIMEOUT_FIELD: &str = "timeout";

/// The argument holding the caller's note about the command.
pub(super) const DESCRIPTION_FIELD: &str = "description";

/// FreeHand's `timeout_s` description.
pub(super) const FREEHAND_TIMEOUT_DESCRIPTION: &str = "seconds before the command is killed";

/// FreeHand's required `description` guidance.
pub(super) const FREEHAND_DESCRIPTION_GUIDANCE: &str = "Briefly explain what the command does in the user's language. Describe its purpose in plain words without repeating the command or paths.";

/// Pi's `command` description.
pub(super) const PI_COMMAND_DESCRIPTION: &str = "Shell command to execute";

/// Pi's `timeout` description.
pub(super) const PI_TIMEOUT_DESCRIPTION: &str = "Timeout in seconds (optional, no default timeout)";

/// Shared schema timeout description.
pub(super) const SHARED_TIMEOUT_DESCRIPTION: &str = "Seconds before the command and everything it started are killed.";

/// Shared schema description field guidance.
pub(super) const SHARED_DESCRIPTION_GUIDANCE: &str = "A few words on what the command is for.";

/// Shared schema command description.
pub(super) const SHARED_COMMAND_DESCRIPTION: &str = "The command line to run.";

/// Pi's empty-success text.
pub(super) const PI_NO_OUTPUT: &str = "(no output)";

/// FreeHand shell behavior presented to the model.
pub(super) const FREEHAND_DESCRIPTION: &str = "Run a command in a Bash login shell in the workspace. Combined output ends with the exit status and elapsed time. The default timeout is 120 seconds.";

/// Pi shell behavior presented to the model.
pub(super) const PI_DESCRIPTION: &str = "Run a Bash command in the working directory without a login shell. Returns combined output. Supply a timeout in seconds to set a deadline.";

/// Recovery location for standalone tools without session-backed storage.
pub(super) const RECOVERY_DIR: &str = ".bash-output";

/// The most recovery files a session keeps.
pub(super) const RECOVERY_FILE_LIMIT: usize = 8;

/// The most bytes one recovery file keeps.
pub(super) const RECOVERY_MAX_BYTES: usize = 4_000_000;

/// Maximum attempts to choose a new recovery file name.
pub(super) const ALLOCATE_ATTEMPTS: u8 = 32;
