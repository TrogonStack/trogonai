/// The tool the model runs commands through.
pub const SHELL_TOOL_NAME: &str = "shell";

/// The tool the model runs interactive programs through: a TTY, typed input, and control over
/// which shell and startup files a run uses. It shares `shell`'s sessions and runtime; only the
/// fields it accepts differ.
pub const SHELL_SESSION_TOOL_NAME: &str = "shell_session";

/// The terminal tool `shell` replaced. It cannot be called today, but recorded sessions still
/// name it, and its `exec` action ran a command.
pub const LEGACY_TERMINAL_TOOL_NAME: &str = "terminal";

/// The command tool before `terminal`. It cannot be called today; recorded sessions may still
/// name it, and every call to it ran a command.
pub const LEGACY_RUN_COMMAND_TOOL_NAME: &str = "run_command";
