//! Turning a completed command into model-facing failure output.

use std::fmt::Write as _;
use std::time::Duration;

use trogonai_harness_contracts::failure::{Detail, ExecutionFailure};
use trogonai_harness_tooling::command_contract::{CommandResult, RunCommandResult};
use trogonai_harness_types::result::CommandProcessOutcome;
use trogonai_harness_types::{ToolName, ToolResultMemory};

use crate::tool_contracts::ToolExecutionResult;

use crate::constants::{TIMEOUT_CLEANUP, WRITE_INTO_STRING_CANNOT_FAIL};

fn shell() -> ToolName {
    ToolName::new("shell").expect("shell is a well-formed tool name")
}

/// What the model is told about a completed command.
pub struct Command;

impl Command {
    /// Reports a cancelled command while preserving its stored command record.
    #[must_use]
    pub fn cancelled_failure(result: &RunCommandResult) -> Option<ToolExecutionResult> {
        if !result.cancelled {
            return None;
        }
        Some(ToolExecutionResult {
            cancelled: true,
            command_result_json: result.command_result.as_ref().map(CommandResult::to_json),
            ..ToolExecutionResult::failure("command cancelled\n")
        })
    }

    /// Reports a command that ended unsuccessfully.
    #[must_use]
    pub fn non_zero_failure(result: &RunCommandResult) -> Option<ToolExecutionResult> {
        let command = result.command_result.as_ref()?;

        if command.termination_indeterminate {
            let failure = ExecutionFailure::new(
                shell(),
                "Command started, but its final process status could not be confirmed",
            )
            .with_detail(Detail::text("command", &command.command))
            .with_detail(Detail::text("cwd", &command.cwd))
            .with_detail(Detail::boolean("termination_indeterminate", true))
            .suggesting(
                "Do not retry the command unchanged because its side effects may already exist. \
Inspect the resulting state first.",
            );
            return Some(ToolExecutionResult {
                command_result_json: Some(command.to_json()),
                ..ToolExecutionResult::failure(failure.to_json())
            });
        }

        if !ended_badly(command) {
            return None;
        }

        let mut failure = ExecutionFailure::new(shell(), failure_message(command))
            .with_detail(Detail::text("command", &command.command))
            .with_detail(Detail::text("cwd", &command.cwd))
            .suggesting(
                "Inspect stderr and the command context, then fix the command or explain the \
blocker rather than retrying unchanged.",
            );
        if let Some(code) = command.exit_code {
            failure = failure.with_detail(Detail::integer("exit_code", code));
        }
        if let Some(signal) = command.signal {
            failure = failure.with_detail(Detail::unsigned("signal", u64::from(signal)));
        }
        let stderr_text = envelope_body(&result.output, "<stderr>\n", "\n</stderr>");
        if !stderr_text.is_empty() {
            failure = failure.with_detail(Detail::text("stderr", stderr_text));
        }

        Some(ToolExecutionResult {
            command_result_json: Some(command.to_json()),
            ..ToolExecutionResult::failure(failure.to_json())
        })
    }

    /// Reports a command terminated after exceeding its time limit.
    #[must_use]
    pub fn timeout_failure(
        command: &str,
        cwd: &str,
        timeout: Option<Duration>,
        ran_for: Option<Duration>,
    ) -> ToolExecutionResult {
        let mut output = String::from("timeout=true\n");
        if let Some(timeout) = timeout {
            writeln!(output, "timeout_ms={}", timeout.as_millis()).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        }
        output.push_str(TIMEOUT_CLEANUP);

        let mut record = CommandResult::new(command, cwd);
        record.timed_out = true;
        record.duration_ms = ran_for.map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));

        let output_bytes = output.len();
        ToolExecutionResult {
            command_result_json: Some(record.to_json()),
            tool_result_memory: Some(
                ToolResultMemory::inline(output_bytes, output_bytes, false).ending(CommandProcessOutcome::TimedOut),
            ),
            ..ToolExecutionResult::failure(output)
        }
    }

    /// Reports that a command's output could not be retained.
    #[must_use]
    pub fn output_capture_failure() -> ToolExecutionResult {
        let failure = ExecutionFailure::new(shell(), "Command output could not be retained")
            .with_detail(Detail::boolean("output_capture_failed", true))
            .suggesting(
                "Do not retry unchanged. Inspect available command evidence, free storage if \
needed, or explain that complete output capture failed.",
            );
        ToolExecutionResult {
            tool_result_memory: Some(
                ToolResultMemory::inline(0, 0, false).ending(CommandProcessOutcome::OutputCaptureFailed),
            ),
            ..ToolExecutionResult::failure(failure.to_json())
        }
    }
}

/// Backward-compatible alias for call sites that still import `foreground`.
pub mod foreground;

fn ended_badly(command: &CommandResult) -> bool {
    command.exit_code.is_some_and(|code| code != 0)
        || command.signal.is_some()
        || command.timed_out
        || command.termination_indeterminate
}

fn failure_message(command: &CommandResult) -> &'static str {
    if command.exit_code.is_some() {
        "Command exited with non-zero status"
    } else {
        "Command terminated before completing successfully"
    }
}

fn envelope_body<'output>(output: &'output str, open: &str, close: &str) -> &'output str {
    let Some((_, body)) = output.split_once(open) else {
        return "";
    };
    let Some((body, _)) = body.split_once(close) else {
        return "";
    };
    body
}

#[cfg(test)]
mod tests;
