//! Turning what a stdio child said about its own failure into one safe line.
//!
//! A child that will not start left nothing behind but a connect error naming
//! the stage that gave up on it. This is why a startup failure is a poor
//! diagnosis on its own: the child's own standard error, and whatever it wrote
//! on standard output that was not a JSON-RPC frame, are what a person actually
//! debugging a broken MCP server needs to see, and neither one is trusted.
//!
//! Both the bounded head-and-tail stderr capture and the rejected output line
//! are raw bytes off a pipe, so before either reaches a person or a model they
//! are: decoded losslessly to valid UTF-8, trimmed of whatever partial word a
//! capture boundary cut through, masked for secrets, and escaped so a terminal
//! prints the result rather than acting on it. What comes out is text, never
//! protocol and never an instruction.

use trogonai_harness_host::{ChildDiagnostics, ExitStatus, StderrCapture};
use trogonai_harness_text::{TerminalSafe, mask_secrets};

use crate::stdio_dispatcher::RejectedOutput;

mod constants;
use constants::{GAP_MARKER, REJECTED_OUTPUT_DISPLAY_BYTES, STDERR_DISPLAY_BYTES};

/// What a connect failure is left holding about the child beyond the error
/// that stopped it, when there is anything to add.
///
/// `base` is the message the failed attempt already carries. The child's exit
/// and its standard error, when either is known, are appended to it; a child
/// nothing is known about leaves `base` untouched.
#[must_use]
pub fn describe_stdio_failure(base: &str, diagnostics: &ChildDiagnostics) -> String {
    let mut parts = vec![base.to_owned()];
    if let Some(exit) = diagnostics.exit {
        parts.push(describe_exit(exit));
    }
    if let Some(stderr) = describe_stderr(&diagnostics.stderr) {
        parts.push(format!("standard error: {stderr}"));
    }
    parts.join("; ")
}

/// What a line the child wrote on standard output, rejected as not being a
/// JSON-RPC frame, is safe to say about itself.
#[must_use]
pub fn describe_rejected_output(rejected: &RejectedOutput) -> String {
    let sanitized = sanitize(rejected.prefix(), REJECTED_OUTPUT_DISPLAY_BYTES);
    if rejected.truncated() {
        format!("rejected output (truncated): {sanitized}")
    } else {
        format!("rejected output: {sanitized}")
    }
}

/// How the child ended, in words.
fn describe_exit(exit: ExitStatus) -> String {
    match exit {
        ExitStatus::Code(code) => format!("the process exited with code {code}"),
        ExitStatus::Signal(signal) => format!("the process was killed by signal {signal}"),
    }
}

/// A safe-to-display excerpt of a bounded stderr capture, or nothing when the
/// child said nothing worth showing.
fn describe_stderr(capture: &StderrCapture) -> Option<String> {
    let head = String::from_utf8_lossy(capture.head()).into_owned();
    if !capture.omitted() {
        let trimmed = head.trim();
        return (!trimmed.is_empty()).then(|| sanitize(trimmed, STDERR_DISPLAY_BYTES));
    }

    let tail_bytes = capture.tail();
    let tail = String::from_utf8_lossy(&tail_bytes).into_owned();
    let head_kept = drop_trailing_partial_word(head.trim_start()).trim_end();
    let tail_kept = drop_leading_partial_word(tail.trim_end()).trim_start();

    let combined = match (head_kept.is_empty(), tail_kept.is_empty()) {
        (true, true) => return None,
        (false, true) => head_kept.to_owned(),
        (true, false) => tail_kept.to_owned(),
        (false, false) => format!("{head_kept}\n{GAP_MARKER}\n{tail_kept}"),
    };
    Some(sanitize(&combined, STDERR_DISPLAY_BYTES))
}

/// `text` with whatever partial word trails off the end dropped, when it does
/// not already end on whitespace.
fn drop_trailing_partial_word(text: &str) -> &str {
    if text.is_empty() || text.ends_with(char::is_whitespace) {
        return text;
    }
    match text.rfind(char::is_whitespace) {
        Some(index) => &text[..index],
        None => "",
    }
}

/// `text` with whatever partial word opens it dropped, when it does not
/// already start on whitespace.
fn drop_leading_partial_word(text: &str) -> &str {
    if text.is_empty() || text.starts_with(char::is_whitespace) {
        return text;
    }
    match text.find(char::is_whitespace) {
        Some(index) => &text[index..],
        None => "",
    }
}

/// Masks secrets, then escapes and bounds what is left so a terminal prints it
/// rather than obeying it.
fn sanitize(text: &str, max_display_bytes: usize) -> String {
    let masked = mask_secrets(text);
    TerminalSafe::encode(masked.as_str().as_bytes(), max_display_bytes)
        .as_str()
        .to_owned()
}

#[cfg(test)]
mod tests;
