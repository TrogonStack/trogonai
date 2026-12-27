//! What a code-mode program is told of a command it ran.
//!
//! Made from the record of the run and the bytes it printed, not from the text
//! a model would be shown: that one is cut to what a conversation can hold, with
//! failure lines picked out of its middle, and a program that filters output
//! needs the output.

use trogonai_harness_contracts::{CommandEnding, CommandRun};
use trogonai_harness_text::{clip_head_tail, mask_secrets, strip_terminal_controls};

use crate::command_contract::CommandResult;
use crate::stream_preview::truncation_line;

mod constants;
use constants::SIGNAL_STATUS_BASE;
pub use constants::{SCRIPT_COMMAND_OUTPUT_BYTES, SCRIPT_COMMAND_RETAINED_BYTES};

/// What a program is told of the run `result` records, which printed `output`.
///
/// Secrets are masked before the output is cut, so no cut can leave the part of
/// one that no longer reads as a secret. Terminal controls are removed, as they
/// are from what a model reads; that is not counted as something missing.
#[must_use]
pub fn command_run(result: &CommandResult, output: &[u8], problem: Option<String>) -> CommandRun {
    let ending = if result.timed_out {
        CommandEnding::TimedOut
    } else if result.termination_indeterminate {
        CommandEnding::Unknown
    } else if let Some(code) = result.exit_code {
        CommandEnding::Exited(code)
    } else if let Some(signal) = result.signal {
        CommandEnding::Exited(SIGNAL_STATUS_BASE + i64::from(signal))
    } else {
        CommandEnding::Unknown
    };
    let (output, cut) = program_output(output);
    CommandRun {
        ending,
        output,
        truncated: cut || result.truncated || result.output_incomplete,
        problem: problem.map(|problem| mask_secrets(&problem).into_string()),
    }
}

/// A command that never started, for this reason.
#[must_use]
pub fn command_not_started(problem: &str) -> CommandRun {
    CommandRun {
        ending: CommandEnding::NotStarted,
        output: String::new(),
        truncated: false,
        problem: Some(mask_secrets(problem).into_string()),
    }
}

/// `output` as a program reads it, and whether any of it was left out.
fn program_output(output: &[u8]) -> (String, bool) {
    let shown = strip_terminal_controls(output);
    let text = String::from_utf8_lossy(&shown);
    let masked = mask_secrets(&text).into_string();
    if masked.len() <= SCRIPT_COMMAND_OUTPUT_BYTES {
        return (masked, false);
    }
    let clipped = clip_head_tail(&masked, SCRIPT_COMMAND_OUTPUT_BYTES, |omitted| {
        format!("\n{}", truncation_line(omitted))
    });
    (clipped.text.into_owned(), true)
}

#[cfg(test)]
mod tests;
