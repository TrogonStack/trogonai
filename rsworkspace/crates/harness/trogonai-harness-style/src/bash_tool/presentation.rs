//! How a `bash` call is advertised, decoded, invoked and rendered.

use std::time::Duration;

use trogonai_harness_contracts::{ToolError, ToolOutcome};
use trogonai_harness_host::{ExitStatus, OutputCompleteness, ProcessError, ProcessOutput};

use crate::duration_text::{seconds, tenths};
use crate::output_shape::OutputShape;

use super::constants::{LOGIN_OUTPUT_SCRIPT, NONLOGIN_OUTPUT_SCRIPT, PI_NO_OUTPUT};
use super::input::BashInput;
use super::recovery::Recovery;
use super::shown;

/// The presentation a `bash` tool uses.
///
/// Presentation owns the public schema, argument decoding, shell invocation
/// and result text. It does not own authorization, the workspace root, or how
/// long output is kept; those stay on the tool and [`OutputShape`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BashPresentation {
    /// The original shared schema: `timeout_s` defaulting to 120 seconds, a
    /// login shell, and an exit footer on every result.
    Shared,
    /// FreeHand: a required `description`, `timeout_s`, and a login shell.
    FreeHand,
    /// Pi: an optional `timeout` with no default, no `description`, and a
    /// non-login shell.
    Pi,
}

impl BashPresentation {
    pub(super) const fn description(self) -> &'static str {
        match self {
            Self::Shared => super::constants::DESCRIPTION,
            Self::FreeHand => super::constants::FREEHAND_DESCRIPTION,
            Self::Pi => super::constants::PI_DESCRIPTION,
        }
    }

    /// The combined-output script this presentation runs.
    pub(super) const fn output_script(self) -> &'static str {
        match self {
            Self::Shared | Self::FreeHand => LOGIN_OUTPUT_SCRIPT,
            Self::Pi => NONLOGIN_OUTPUT_SCRIPT,
        }
    }

    /// The model-visible result of one finished or timed-out command.
    pub(super) fn report(
        self,
        input: &BashInput,
        shape: OutputShape,
        result: Result<ProcessOutput, ProcessError>,
        elapsed: Duration,
    ) -> Result<ToolOutcome, ToolError> {
        match self {
            Self::Shared => shared_report(input, shape, result, elapsed),
            Self::FreeHand => freehand_report(input, shape, result, elapsed),
            Self::Pi => pi_report(input, shape, result),
        }
    }

    /// The model-visible result of a FreeHand or Pi call, including a timeout
    /// that still holds the bytes printed before the kill.
    pub(super) fn native_report(
        self,
        input: &BashInput,
        shape: OutputShape,
        output: &ProcessOutput,
        timed_out: bool,
        recovery: Option<&Recovery>,
        elapsed: Duration,
    ) -> Result<ToolOutcome, ToolError> {
        let combined = combined(output);
        match self {
            Self::Shared => shared_report(input, shape, Ok(output.clone()), elapsed),
            Self::FreeHand => freehand_native_report(input, shape, output, timed_out, &combined, recovery, elapsed),
            Self::Pi => pi_native_report(input, shape, output, timed_out, &combined, recovery),
        }
    }

    /// A timeout on a host that discarded the captured bytes.
    pub(super) fn native_timeout_without_output(self, input: &BashInput) -> Result<ToolOutcome, ToolError> {
        match self {
            Self::Shared | Self::FreeHand => {
                let timeout = input.timeout_label.as_deref().unwrap_or("0");
                Ok(ToolOutcome::text(format!("[killed after {timeout}s timeout]")))
            }
            Self::Pi => {
                let timeout = input.timeout_label.as_deref().unwrap_or("0");
                Ok(ToolOutcome::text(format!("Command timed out after {timeout} seconds")).as_error())
            }
        }
    }
}

pub(super) fn combined(output: &ProcessOutput) -> String {
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    combined
}

fn shared_report(
    input: &BashInput,
    shape: OutputShape,
    result: Result<ProcessOutput, ProcessError>,
    elapsed: Duration,
) -> Result<ToolOutcome, ToolError> {
    let took = seconds(elapsed);
    let output = match result {
        Ok(output) => output,
        Err(ProcessError::Timeout(_)) => {
            let timeout = input.timeout_label.as_deref().unwrap_or("0");
            let footer = format!("[timed out after {timeout}s, process group killed, output lost, elapsed {took}]");
            return Ok(ToolOutcome::text(footer).as_error());
        }
        Err(ProcessError::Cancelled) => return Err(ToolError::Cancelled),
        Err(error @ (ProcessError::NotFound(_) | ProcessError::SpawnFailed(_))) => {
            return Err(ToolError::Failed(error.to_string()));
        }
    };
    let mut content = shape.apply(&combined(&output));
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    let ending = match output.status {
        ExitStatus::Code(code) => format!("exit code {code}"),
        ExitStatus::Signal(signal) => format!("killed by signal {signal}"),
    };
    let incomplete = match output.completeness {
        OutputCompleteness::Complete => "",
        OutputCompleteness::Incomplete => ", output incomplete",
    };
    content.push_str(&format!("[{ending}{incomplete}, elapsed {took}]"));
    let outcome = ToolOutcome::text(content);
    Ok(if output.status.is_success() {
        outcome
    } else {
        outcome.as_error()
    })
}

fn freehand_report(
    input: &BashInput,
    shape: OutputShape,
    result: Result<ProcessOutput, ProcessError>,
    elapsed: Duration,
) -> Result<ToolOutcome, ToolError> {
    let output = match result {
        Ok(output) => output,
        Err(ProcessError::Timeout(_)) => {
            let timeout = input.timeout_label.as_deref().unwrap_or("0");
            return Ok(ToolOutcome::text(format!("[killed after {timeout}s timeout]")));
        }
        Err(ProcessError::Cancelled) => return Err(ToolError::Cancelled),
        Err(error @ (ProcessError::NotFound(_) | ProcessError::SpawnFailed(_))) => {
            return Err(ToolError::Failed(error.to_string()));
        }
    };
    let shown = shape.apply(&combined(&output));
    let footer = match output.status {
        ExitStatus::Code(code) => format!("[exit {code}, {}]", tenths(elapsed)),
        ExitStatus::Signal(signal) => format!("[exit {}, {}]", 128 + signal, tenths(elapsed)),
    };
    let content = if shown.trim().is_empty() {
        footer
    } else {
        format!("{}\n{footer}", shown.trim_end_matches('\n'))
    };
    Ok(ToolOutcome::text(content))
}

fn pi_report(
    input: &BashInput,
    shape: OutputShape,
    result: Result<ProcessOutput, ProcessError>,
) -> Result<ToolOutcome, ToolError> {
    match result {
        Ok(output) => {
            let shown = shape.apply(&combined(&output));
            let text = if shown.is_empty() {
                PI_NO_OUTPUT.to_owned()
            } else {
                shown
            };
            match output.status {
                ExitStatus::Code(0) => Ok(ToolOutcome::text(text)),
                ExitStatus::Code(code) => {
                    Ok(ToolOutcome::text(append_status(&text, &format!("Command exited with code {code}"))).as_error())
                }
                ExitStatus::Signal(signal) => Ok(ToolOutcome::text(append_status(
                    &text,
                    &format!("Command exited with code {}", 128 + signal),
                ))
                .as_error()),
            }
        }
        Err(ProcessError::Timeout(_)) => {
            let timeout = input.timeout_label.as_deref().unwrap_or("0");
            Ok(ToolOutcome::text(format!("Command timed out after {timeout} seconds")).as_error())
        }
        Err(ProcessError::Cancelled) => Err(ToolError::Cancelled),
        Err(error @ (ProcessError::NotFound(_) | ProcessError::SpawnFailed(_))) => {
            Err(ToolError::Failed(error.to_string()))
        }
    }
}

fn append_status(text: &str, status: &str) -> String {
    if text.is_empty() {
        status.to_owned()
    } else {
        format!("{text}\n\n{status}")
    }
}

fn freehand_native_report(
    input: &BashInput,
    shape: OutputShape,
    output: &ProcessOutput,
    timed_out: bool,
    combined: &str,
    recovery: Option<&Recovery>,
    elapsed: Duration,
) -> Result<ToolOutcome, ToolError> {
    let shown = shown::cut(BashPresentation::FreeHand, shape, combined, recovery).text;
    let footer = if timed_out {
        let timeout = input.timeout_label.as_deref().unwrap_or("0");
        format!("[killed after {timeout}s timeout]")
    } else {
        match output.status {
            ExitStatus::Code(code) => format!("[exit {code}, {}]", tenths(elapsed)),
            ExitStatus::Signal(signal) => format!("[exit {}, {}]", 128 + signal, tenths(elapsed)),
        }
    };
    let content = if shown.trim().is_empty() {
        footer
    } else {
        format!("{}\n{footer}", shown.trim_end_matches('\n'))
    };
    let outcome = ToolOutcome::text(content);
    Ok(if timed_out { outcome.as_error() } else { outcome })
}

fn pi_native_report(
    input: &BashInput,
    shape: OutputShape,
    output: &ProcessOutput,
    timed_out: bool,
    combined: &str,
    recovery: Option<&Recovery>,
) -> Result<ToolOutcome, ToolError> {
    let shown = shown::cut(BashPresentation::Pi, shape, combined, recovery);
    if timed_out {
        let timeout = input.timeout_label.as_deref().unwrap_or("0");
        let text = if shown.text.is_empty() {
            String::new()
        } else {
            shown.text
        };
        return Ok(ToolOutcome::text(append_status(
            &text,
            &format!("Command timed out after {timeout} seconds"),
        ))
        .as_error());
    }
    let text = if shown.text.is_empty() {
        PI_NO_OUTPUT.to_owned()
    } else {
        shown.text
    };
    match output.status {
        ExitStatus::Code(0) => Ok(ToolOutcome::text(text)),
        ExitStatus::Code(code) => {
            Ok(ToolOutcome::text(append_status(&text, &format!("Command exited with code {code}"))).as_error())
        }
        ExitStatus::Signal(signal) => Ok(ToolOutcome::text(append_status(
            &text,
            &format!("Command exited with code {}", 128 + signal),
        ))
        .as_error()),
    }
}
