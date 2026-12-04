use super::Command;
use super::*;

/// See [`Command::cancelled_failure`].
pub fn cancelled_failure(result: &RunCommandResult) -> Option<ToolExecutionResult> {
    Command::cancelled_failure(result)
}

/// See [`Command::non_zero_failure`].
pub fn non_zero_failure(result: &RunCommandResult) -> Option<ToolExecutionResult> {
    Command::non_zero_failure(result)
}

/// See [`Command::timeout_failure`].
pub fn timeout_failure(
    command: &str,
    cwd: &str,
    timeout: Option<Duration>,
    ran_for: Option<Duration>,
) -> ToolExecutionResult {
    Command::timeout_failure(command, cwd, timeout, ran_for)
}

/// See [`Command::output_capture_failure`].
pub fn output_capture_failure() -> ToolExecutionResult {
    Command::output_capture_failure()
}
