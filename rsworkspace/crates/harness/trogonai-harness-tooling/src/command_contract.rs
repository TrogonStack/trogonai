//! What running a command produced, in the two shapes anything downstream reads.
//!
//! Nothing in this module runs anything. It is the shape a runner reports in.

use std::fmt::Write as _;

use serde::Serialize;

use crate::stream_preview::StreamPreviewSnapshot;

mod constants;
use constants::WRITE_CANNOT_FAIL;

/// The stored record of a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandResult {
    /// The command line as written.
    pub command: String,
    /// The directory it ran in.
    pub cwd: String,
    /// The status it exited with, when it exited normally.
    pub exit_code: Option<i64>,
    /// The signal that ended it, when one did.
    pub signal: Option<u32>,
    /// Whether the runtime stopped waiting for it.
    pub timed_out: bool,
    /// Whether the runtime could not confirm the final process status.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub termination_indeterminate: bool,
    /// Whether some command output may be missing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub output_incomplete: bool,
    /// How long it ran, when that was measured.
    pub duration_ms: Option<u64>,
    /// How much it wrote to standard output, before any truncation.
    pub stdout_bytes: usize,
    /// How much it wrote to standard error, before any truncation.
    pub stderr_bytes: usize,
    /// Whether the text the model saw was cut short.
    pub truncated: bool,
    /// Where the combined output was spilled, when it was.
    pub output_file: Option<String>,
    /// Where standard output was spilled, when it was.
    pub stdout_file: Option<String>,
    /// Where standard error was spilled, when it was.
    pub stderr_file: Option<String>,
}

impl CommandResult {
    /// A record of a run that reported nothing but where it happened.
    #[must_use]
    pub fn new(command: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            cwd: cwd.into(),
            exit_code: None,
            signal: None,
            timed_out: false,
            termination_indeterminate: false,
            output_incomplete: false,
            duration_ms: None,
            stdout_bytes: 0,
            stderr_bytes: 0,
            truncated: false,
            output_file: None,
            stdout_file: None,
            stderr_file: None,
        }
    }

    /// The record as it is written into a session file.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "a stored result of strings and numbers always serializes"
    )]
    pub fn to_json(&self) -> String {
        #[derive(Serialize)]
        struct StoredCommandResult<'a> {
            kind: &'static str,
            command: &'a str,
            cwd: &'a str,
            exit_code: Option<i64>,
            signal: Option<u32>,
            timed_out: bool,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            termination_indeterminate: bool,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            output_incomplete: bool,
            duration_ms: Option<u64>,
            stdout_bytes: usize,
            stderr_bytes: usize,
            truncated: bool,
            output_file: &'a Option<String>,
            stdout_file: &'a Option<String>,
            stderr_file: &'a Option<String>,
        }

        serde_json::to_string(&StoredCommandResult {
            kind: "command",
            command: &self.command,
            cwd: &self.cwd,
            exit_code: self.exit_code,
            signal: self.signal,
            timed_out: self.timed_out,
            termination_indeterminate: self.termination_indeterminate,
            output_incomplete: self.output_incomplete,
            duration_ms: self.duration_ms,
            stdout_bytes: self.stdout_bytes,
            stderr_bytes: self.stderr_bytes,
            truncated: self.truncated,
            output_file: &self.output_file,
            stdout_file: &self.stdout_file,
            stderr_file: &self.stderr_file,
        })
        .expect("a command result holds only strings, numbers and bools")
    }
}

/// Everything one `run_command` call produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCommandResult {
    /// The text the model reads.
    pub output: String,
    /// The record the session stores, when there is one.
    pub command_result: Option<CommandResult>,
    /// Whether the call was cancelled rather than finished.
    pub cancelled: bool,
}

impl RunCommandResult {
    /// A result carrying only the text the model reads.
    #[must_use]
    pub fn new(output: impl Into<String>) -> Self {
        Self {
            output: output.into(),
            command_result: None,
            cancelled: false,
        }
    }
}

/// How a child process reported ending, including cases a host cannot classify.
///
/// A host that waited successfully hands back [`ExitStatus`](trogonai_harness_host::process::ExitStatus); stopped and unknown terms are
/// [`Self::Indeterminate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildTerm {
    /// It exited with this status.
    Exited(i64),
    /// This signal ended it.
    Signal(u32),
    /// It stopped, or the runtime could not describe how it ended.
    Indeterminate,
}

/// How a command that ran to completion ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandStatus {
    /// It exited with this status.
    ExitCode(i64),
    /// This signal ended it.
    Signal(u32),
    /// It ended, and the runner could not say how.
    Finished,
    /// It started, but the runtime could not confirm how it ended.
    Indeterminate,
}

/// The stored fields projected from a command status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusProjection {
    /// The normal exit status, when known.
    pub exit_code: Option<i64>,
    /// The terminating signal, when known.
    pub signal: Option<u32>,
    /// Whether the final process status could not be confirmed.
    pub termination_indeterminate: bool,
}

impl CommandStatus {
    /// The normal exit status, when known.
    #[must_use]
    pub const fn exit_code(self) -> Option<i64> {
        self.project().exit_code
    }

    /// The terminating signal, when known.
    #[must_use]
    pub const fn signal(self) -> Option<u32> {
        self.project().signal
    }

    /// Projects a status into the stored command-result fields.
    #[must_use]
    pub const fn project(self) -> StatusProjection {
        match self {
            Self::ExitCode(exit_code) => StatusProjection {
                exit_code: Some(exit_code),
                signal: None,
                termination_indeterminate: false,
            },
            Self::Signal(signal) => StatusProjection {
                exit_code: None,
                signal: Some(signal),
                termination_indeterminate: false,
            },
            Self::Finished => StatusProjection {
                exit_code: None,
                signal: None,
                termination_indeterminate: false,
            },
            Self::Indeterminate => StatusProjection {
                exit_code: None,
                signal: None,
                termination_indeterminate: true,
            },
        }
    }
}

/// Everything a runner observed about one completed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResultSnapshot {
    /// The command line as written.
    pub command: String,
    /// The directory it ran in.
    pub cwd: String,
    /// How it ended.
    pub status: CommandStatus,
    /// The standard output the model is to be shown.
    pub stdout_display: String,
    /// The standard error the model is to be shown.
    pub stderr_display: String,
    /// How much it wrote to standard output, before any truncation.
    pub stdout_bytes: usize,
    /// How much it wrote to standard error, before any truncation.
    pub stderr_bytes: usize,
    /// Whether some command output may be missing.
    pub output_incomplete: bool,
    /// How long it ran, when that was measured.
    pub duration_ms: Option<u64>,
}

/// Maps a child termination into the status vocabulary a result uses.
///
/// Stopped and unknown terms become [`CommandStatus::Indeterminate`], because they are not a
/// finished exit and not a signal the model can act on.
#[must_use]
pub const fn command_status_from_term(term: ChildTerm) -> CommandStatus {
    match term {
        ChildTerm::Exited(code) => CommandStatus::ExitCode(code),
        ChildTerm::Signal(signal) => CommandStatus::Signal(signal),
        ChildTerm::Indeterminate => CommandStatus::Indeterminate,
    }
}

/// Renders one completed command with an explicit status and incompleteness flag.
#[must_use]
pub fn format_output_with_status(
    command: impl Into<String>,
    cwd: impl Into<String>,
    status: CommandStatus,
    stdout_raw: &str,
    stderr_raw: &str,
    duration_ms: Option<u64>,
    output_incomplete: bool,
) -> RunCommandResult {
    format_command_result(&CommandResultSnapshot {
        command: command.into(),
        cwd: cwd.into(),
        status,
        stdout_display: stdout_raw.to_owned(),
        stderr_display: stderr_raw.to_owned(),
        stdout_bytes: stdout_raw.len(),
        stderr_bytes: stderr_raw.len(),
        output_incomplete,
        duration_ms,
    })
}

/// Renders one completed command as both the model's text and the stored record.
#[must_use]
pub fn format_command_result(snapshot: &CommandResultSnapshot) -> RunCommandResult {
    const TRIMMED: [char; 4] = [' ', '\r', '\n', '\t'];
    let stdout_text = snapshot.stdout_display.trim_matches(TRIMMED);
    let stderr_text = snapshot.stderr_display.trim_matches(TRIMMED);

    let mut output = String::new();
    write_status_line(&mut output, snapshot.status);
    write_output_envelopes(&mut output, stdout_text, stderr_text);

    let projection = snapshot.status.project();
    let mut result = CommandResult::new(&snapshot.command, &snapshot.cwd);
    result.exit_code = projection.exit_code;
    result.signal = projection.signal;
    result.termination_indeterminate = projection.termination_indeterminate;
    result.output_incomplete = snapshot.output_incomplete;
    result.duration_ms = snapshot.duration_ms;
    result.stdout_bytes = snapshot.stdout_bytes;
    result.stderr_bytes = snapshot.stderr_bytes;

    RunCommandResult {
        output,
        command_result: Some(result),
        cancelled: false,
    }
}

/// Everything a runner observed about a command whose output went to a file.
///
/// Where the output landed is not optional here: a run whose output stayed in memory is
/// reported by [`format_command_result`], and the two are different reports because they answer
/// different questions. This one answers where to go looking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpilledCommandResultSnapshot {
    /// The command line as written.
    pub command: String,
    /// The directory it ran in.
    pub cwd: String,
    /// How it ended.
    pub status: CommandStatus,
    /// How long it ran, when that was measured.
    pub duration_ms: Option<u64>,
    /// How much it wrote to standard output.
    pub stdout_bytes: usize,
    /// How much it wrote to standard error.
    pub stderr_bytes: usize,
    /// Whether the model is being shown less than the command produced.
    pub truncated: bool,
    /// Where the combined output was written.
    pub output_file: String,
    /// Where standard output was written, when it was kept apart.
    pub stdout_file: Option<String>,
    /// Where standard error was written, when it was kept apart.
    pub stderr_file: Option<String>,
    /// The beginning and end of standard output.
    pub stdout_preview: StreamPreviewSnapshot,
    /// The beginning and end of standard error.
    pub stderr_preview: StreamPreviewSnapshot,
    /// Whether the call was cancelled rather than finished.
    pub cancelled: bool,
}

/// Renders a command whose output was too large to hand over as it was.
///
/// The model is told the shape of the run rather than the run: how much came out, where it
/// went, and the two ends of each stream. That is enough to decide whether to go read the file,
/// which is the decision this report exists to support.
///
/// The previews are shown only when something was actually dropped. A run that
/// spilled to a file but stayed inside the budget has already had its whole
/// output counted in the byte lines, and repeating the two ends of it would
/// read as truncation that did not happen.
#[must_use]
#[expect(clippy::expect_used, reason = "writing to a String cannot fail")]
pub fn format_spilled_command_result(snapshot: &SpilledCommandResultSnapshot) -> RunCommandResult {
    let mut output = String::new();
    write_status_line(&mut output, snapshot.status);
    let truncated = if snapshot.truncated { "true" } else { "false" };
    writeln!(output, "truncated={truncated}").expect(WRITE_CANNOT_FAIL);
    writeln!(output, "stdout_bytes={}", snapshot.stdout_bytes).expect(WRITE_CANNOT_FAIL);
    writeln!(output, "stderr_bytes={}", snapshot.stderr_bytes).expect(WRITE_CANNOT_FAIL);
    writeln!(output, "output_file={}", snapshot.output_file).expect(WRITE_CANNOT_FAIL);
    if let Some(path) = &snapshot.stdout_file {
        writeln!(output, "stdout_file={path}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(path) = &snapshot.stderr_file {
        writeln!(output, "stderr_file={path}").expect(WRITE_CANNOT_FAIL);
    }
    if snapshot.truncated {
        output.push_str(&snapshot.stdout_preview.envelope("stdout"));
        output.push_str(&snapshot.stderr_preview.envelope("stderr"));
    }

    let projection = snapshot.status.project();
    let mut result = CommandResult::new(&snapshot.command, &snapshot.cwd);
    result.exit_code = projection.exit_code;
    result.signal = projection.signal;
    result.termination_indeterminate = projection.termination_indeterminate;
    result.duration_ms = snapshot.duration_ms;
    result.stdout_bytes = snapshot.stdout_bytes;
    result.stderr_bytes = snapshot.stderr_bytes;
    result.truncated = snapshot.truncated;
    result.output_file = Some(snapshot.output_file.clone());
    result.stdout_file = snapshot.stdout_file.clone();
    result.stderr_file = snapshot.stderr_file.clone();

    RunCommandResult {
        output,
        command_result: Some(result),
        cancelled: snapshot.cancelled,
    }
}

/// Writes the model-facing status lines for a command.
#[expect(clippy::expect_used, reason = "writing to a String cannot fail")]
pub fn write_status_line(output: &mut String, status: CommandStatus) {
    match status {
        CommandStatus::ExitCode(code) => {
            writeln!(output, "exit_code={code}").expect(WRITE_CANNOT_FAIL);
        }
        CommandStatus::Signal(signal) => {
            writeln!(output, "signal={signal}").expect(WRITE_CANNOT_FAIL);
        }
        CommandStatus::Finished => output.push_str("process finished\n"),
        CommandStatus::Indeterminate => output.push_str(concat!(
            "termination_indeterminate=true\n",
            "message=the command was started, but trogonai could not confirm its final process status; ",
            "do not retry unchanged because side effects may already exist\n",
        )),
    }
}

fn write_output_envelopes(output: &mut String, stdout_text: &str, stderr_text: &str) {
    if !stdout_text.is_empty() {
        output.push_str("<stdout>\n");
        output.push_str(stdout_text);
        output.push_str("\n</stdout>\n");
    }
    if !stderr_text.is_empty() {
        output.push_str("<stderr>\n");
        output.push_str(stderr_text);
        output.push_str("\n</stderr>\n");
    }
    if stdout_text.is_empty() && stderr_text.is_empty() {
        output.push_str("(no output)\n");
    }
}

#[cfg(test)]
mod tests;
