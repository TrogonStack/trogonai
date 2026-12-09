//! Formatting one managed shell observation for the model.

use std::ops::Range;

use serde::Serialize;
use trogonai_harness_terminal::result::ReturnOutcome;
use trogonai_harness_text::{TerminalSafe, is_model_safe, strip_terminal_controls};
use trogonai_harness_tooling::command_contract::{CommandStatus, StatusProjection};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::managed_execution::{Snapshot, SnapshotState};
use trogonai_harness_tooling::managed_execution_contract::{Backend, MAX_WAIT_CEILING_MS, Persistence};

use crate::result_store::LARGE_RESULT_THRESHOLD_BYTES;

mod constants;
use constants::{
    FAILURE_CONTEXT_LINES, FAILURE_LINE_INFIXES, FAILURE_LINE_PREFIXES, FAILURE_LINE_SUFFIXES, LINE_SHELL_NAMES,
    LINE_SHELL_PARSE_RETRY_GUIDANCE, OMISSION_MARKER, UNSAVED_OMISSION_MARKER, USAGE_ERROR_RETRY_GUIDANCE,
    ZSH_PARSE_RETRY_GUIDANCE,
};

/// Whether a stop observation should be reported as a tool failure.
#[must_use]
pub fn stop_result_failed(state: SnapshotState) -> bool {
    match state {
        SnapshotState::Lost => true,
        SnapshotState::Stopped(status) => status.is_some_and(|value| match value {
            CommandStatus::Indeterminate => true,
            CommandStatus::ExitCode(_) | CommandStatus::Signal(_) | CommandStatus::Finished => false,
        }),
        SnapshotState::Running | SnapshotState::Completed(_) => false,
    }
}

/// Whether a command observation should be reported as a tool failure.
#[must_use]
pub fn snapshot_failed(snapshot: &Snapshot) -> bool {
    if snapshot.output_incomplete {
        return true;
    }
    match snapshot.state {
        SnapshotState::Running => false,
        SnapshotState::Completed(status) => match status {
            CommandStatus::ExitCode(code) => code != 0,
            CommandStatus::Signal(_) | CommandStatus::Indeterminate => true,
            CommandStatus::Finished => false,
        },
        SnapshotState::Stopped(_) | SnapshotState::Lost => true,
    }
}

/// Maps a terminal return outcome into a stored command status.
#[must_use]
pub fn status_from_outcome(outcome: ReturnOutcome) -> Option<CommandStatus> {
    match outcome {
        ReturnOutcome::Exited(code) => Some(CommandStatus::ExitCode(i64::from(code))),
        ReturnOutcome::Signal(signal) => Some(CommandStatus::Signal(u32::from(signal.get()))),
        ReturnOutcome::Started
        | ReturnOutcome::ConditionMet
        | ReturnOutcome::SafetyCeiling
        | ReturnOutcome::Cancelled => None,
    }
}

/// The wire name for one public lifecycle state.
#[must_use]
pub fn snapshot_state_name(state: SnapshotState) -> &'static str {
    match state {
        SnapshotState::Running => "running",
        SnapshotState::Completed(_) => "completed",
        SnapshotState::Stopped(_) => "stopped",
        SnapshotState::Lost => "lost",
    }
}

/// Formats one observation with the default tool-result ceiling.
///
/// # Errors
///
/// When the formatted JSON cannot be built within the limit.
pub fn format_snapshot(snapshot: &Snapshot, accepted_bytes: Option<u32>) -> Result<String, SnapshotFormatError> {
    format_snapshot_with_limit(snapshot, accepted_bytes, OutputLimit::DEFAULT.max_bytes)
}

/// Formats one observation within an explicit byte ceiling.
///
/// # Errors
///
/// When no encoding fits within `max_bytes`.
pub fn format_snapshot_with_limit(
    snapshot: &Snapshot,
    accepted_bytes: Option<u32>,
    max_bytes: usize,
) -> Result<String, SnapshotFormatError> {
    let inline_max_bytes = max_bytes.min(LARGE_RESULT_THRESHOLD_BYTES);
    // Colors, cursor movement and redrawn lines are removed from the raw bytes
    // before anything is escaped: afterwards a real escape byte and a literal
    // `\x1b` in the output would look the same. Only this view changes; the
    // exact bytes stay behind `full_output_handle` when they were saved, and the status heuristics
    // below still read the raw output.
    let shown = strip_terminal_controls(&snapshot.output_delta);
    if let Some(full) = format_model_safe_snapshot_raw(
        snapshot,
        accepted_bytes,
        &shown,
        snapshot.output_truncated,
        inline_max_bytes,
    )? && full.len() <= inline_max_bytes
    {
        return Ok(full);
    }

    let marker = omission_marker(snapshot);
    let failures = failure_windows(&shown);
    let mut minimum = 0usize;
    let mut maximum = shown.len().min(inline_max_bytes);
    let mut best: Option<String> = None;
    while minimum <= maximum {
        let content_budget = minimum + (maximum - minimum) / 2;
        let projected = excerpt_raw(&shown, &failures, content_budget, marker);
        let Some(candidate) =
            format_model_safe_snapshot_raw(snapshot, accepted_bytes, &projected, true, inline_max_bytes)?
        else {
            if content_budget == 0 {
                break;
            }
            maximum = content_budget - 1;
            continue;
        };
        if candidate.len() <= inline_max_bytes {
            best = Some(candidate);
            minimum = content_budget + 1;
        } else if content_budget == 0 {
            break;
        } else {
            maximum = content_budget - 1;
        }
    }
    best.ok_or(SnapshotFormatError::TooLarge)
        .or_else(|_| format_snapshot_raw(snapshot, accepted_bytes, "", true).map_err(|_| SnapshotFormatError::TooLarge))
}

/// Why a snapshot could not be formatted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotFormatError {
    /// The observation could not be encoded within the byte ceiling.
    #[error("shell snapshot is too large to format")]
    TooLarge,
}

fn format_model_safe_snapshot_raw(
    snapshot: &Snapshot,
    accepted_bytes: Option<u32>,
    output_delta: &[u8],
    output_truncated: bool,
    max_encoded_bytes: usize,
) -> Result<Option<String>, SnapshotFormatError> {
    if is_model_safe(output_delta) {
        let text = std::str::from_utf8(output_delta).expect("model-safe bytes are utf-8");
        return Ok(Some(format_snapshot_raw(
            snapshot,
            accepted_bytes,
            text,
            output_truncated,
        )?));
    }
    let encoded = TerminalSafe::encode(output_delta, max_encoded_bytes);
    if encoded.was_truncated() {
        return Ok(None);
    }
    Ok(Some(format_snapshot_raw(
        snapshot,
        accepted_bytes,
        encoded.as_str(),
        output_truncated,
    )?))
}

fn format_snapshot_raw(
    snapshot: &Snapshot,
    accepted_bytes: Option<u32>,
    output_delta: &str,
    output_truncated: bool,
) -> Result<String, SnapshotFormatError> {
    let status = match snapshot.state {
        SnapshotState::Completed(status) => Some(status),
        SnapshotState::Stopped(status) => status,
        SnapshotState::Lost => Some(CommandStatus::Indeterminate),
        SnapshotState::Running => None,
    };
    let projection = status.map(CommandStatus::project).unwrap_or(StatusProjection {
        exit_code: None,
        signal: None,
        termination_indeterminate: false,
    });
    let retry_guidance = if snapshot.output_incomplete {
        Some(
            "Command output is incomplete. Inspect external state and available output before retrying; do not blindly rerun a command that may have changed state.",
        )
    } else {
        match snapshot.state {
            SnapshotState::Lost => Some(
                "Execution status is indeterminate. Inspect external state before retrying; do not blindly rerun a command that may have changed state.",
            ),
            SnapshotState::Completed(_) => failure_retry_guidance(
                projection.exit_code,
                &snapshot.output_delta,
                OutputCoverage::of(snapshot),
            ),
            SnapshotState::Running | SnapshotState::Stopped(_) => None,
        }
    };
    let body = SnapshotBody {
        session_id: snapshot.retained.then_some(snapshot.execution_id.as_str()),
        state: snapshot_state_name(snapshot.state),
        backend: backend_name(snapshot.backend),
        persistence: persistence_name(snapshot.persistence),
        output_truncated,
        output_incomplete: snapshot.output_incomplete,
        output_terminal_safe: true,
        full_output_handle: snapshot.output_file.as_deref(),
        exit_code: projection.exit_code,
        signal: projection.signal,
        termination_indeterminate: projection.termination_indeterminate,
        duration_ms: snapshot.duration_ms,
        accepted_bytes,
        error: snapshot.error_name.as_deref(),
        retry_guidance,
        note: running_note(snapshot),
        output_delta,
    };
    serde_json::to_string(&body).map_err(|_| SnapshotFormatError::TooLarge)
}

/// What a snapshot tells the model, in the order its keys are written.
#[derive(Serialize)]
struct SnapshotBody<'a> {
    session_id: Option<&'a str>,
    state: &'static str,
    backend: &'static str,
    persistence: &'static str,
    output_truncated: bool,
    output_incomplete: bool,
    output_terminal_safe: bool,
    full_output_handle: Option<&'a str>,
    exit_code: Option<i64>,
    signal: Option<u32>,
    termination_indeterminate: bool,
    duration_ms: Option<u64>,
    accepted_bytes: Option<u32>,
    error: Option<&'a str>,
    retry_guidance: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    output_delta: &'a str,
}

/// What a still-running command's result tells the model in plain words: that
/// the command did not finish and keeps running, and the exact call that waits
/// for it. The `state` and `session_id` fields alone left models unsure whether
/// an empty result meant the command had finished.
fn running_note(snapshot: &Snapshot) -> Option<String> {
    if snapshot.state != SnapshotState::Running || !snapshot.retained {
        return None;
    }
    let wait = serde_json::to_value(WaitCall {
        action: "interact",
        session_id: snapshot.execution_id.as_str(),
        yield_time_ms: MAX_WAIT_CEILING_MS,
    })
    .ok()?;
    Some(format!(
        "The command is still running in the background. To wait for it, call shell with {wait}; do not run it again."
    ))
}

/// The exact call that waits on a command still running in the background.
#[derive(Serialize)]
struct WaitCall<'a> {
    action: &'static str,
    session_id: &'a str,
    yield_time_ms: u32,
}

/// Whether the output being inspected is everything the command printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputCoverage {
    Whole,
    Partial,
}

impl OutputCoverage {
    fn of(snapshot: &Snapshot) -> Self {
        let printed = snapshot.stdout_bytes.saturating_add(snapshot.stderr_bytes);
        if printed == snapshot.output_delta.len() {
            Self::Whole
        } else {
            Self::Partial
        }
    }
}

/// How a shell runs a command, which decides what a parse error means.
///
/// zsh parses a whole command before it runs any of it. bash, sh, and dash
/// parse and run a command one line at a time, so other lines may have run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellFamily {
    Zsh,
    LineByLine,
}

fn failure_retry_guidance(exit_code: Option<i64>, output: &[u8], coverage: OutputCoverage) -> Option<&'static str> {
    let code = exit_code?;
    if code == 0 {
        return None;
    }
    if let Some(guidance) = shell_parse_retry_guidance(output, coverage) {
        return Some(guidance);
    }
    if has_usage_banner_output(output) {
        return Some(USAGE_ERROR_RETRY_GUIDANCE);
    }
    None
}

fn shell_parse_retry_guidance(output: &[u8], coverage: OutputCoverage) -> Option<&'static str> {
    for line in output.split(|byte| *byte == b'\n') {
        let trimmed = trim_ascii_horizontal(line);
        let Some(family) = shell_error_family(trimmed) else {
            continue;
        };
        if contains_ignore_case_bytes(trimmed, b"condition expected") || !names_parse_error(trimmed) {
            continue;
        }
        match family {
            ShellFamily::LineByLine => return Some(LINE_SHELL_PARSE_RETRY_GUIDANCE),
            ShellFamily::Zsh => {
                if coverage == OutputCoverage::Whole && trim_ascii_whitespace(output) == trimmed {
                    return Some(ZSH_PARSE_RETRY_GUIDANCE);
                }
            }
        }
    }
    None
}

fn names_parse_error(line: &[u8]) -> bool {
    [
        &b"unmatched"[..],
        b"unexpected EOF while looking for matching",
        b"syntax error",
        b"parse error",
        b"unterminated quoted string",
    ]
    .iter()
    .any(|phrase| contains_ignore_case_bytes(line, phrase))
}

/// The shell family whose parse error this line reports.
///
/// The token before the first colon may carry an absolute argv[0] path, so its
/// basename is matched. Snapshot and terminal runs pass the command to `eval`,
/// so zsh names the source `(eval)`, as it does for an `eval` inside the
/// command. Under the snapshot, bash names the script it sources
/// `/dev/fd/0`, followed by `eval:`; anchoring bash to that path keeps the
/// `eval` errors of a script the command runs out.
fn shell_error_family(line: &[u8]) -> Option<ShellFamily> {
    let colon = line.iter().position(|byte| *byte == b':')?;
    let token = &line[..colon];
    if token.is_empty() || token.contains(&b' ') {
        return None;
    }
    if token == b"(eval)" {
        return Some(ShellFamily::Zsh);
    }
    if token == b"/dev/fd/0" && line[colon + 1..].starts_with(b" eval:") {
        return Some(ShellFamily::LineByLine);
    }
    let base = token
        .iter()
        .rposition(|byte| *byte == b'/')
        .map_or(token, |slash| &token[slash + 1..]);
    if base == b"zsh" {
        return Some(ShellFamily::Zsh);
    }
    LINE_SHELL_NAMES
        .iter()
        .any(|name| base == name.as_bytes())
        .then_some(ShellFamily::LineByLine)
}

fn has_usage_banner_output(output: &[u8]) -> bool {
    let mut scanned = 0usize;
    for line in output.split(|byte| *byte == b'\n') {
        let trimmed = trim_ascii_horizontal_start(line);
        if trimmed.is_empty() {
            continue;
        }
        if scanned >= 4 {
            return false;
        }
        scanned += 1;
        if trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case(b"usage:") {
            return true;
        }
    }
    false
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let is_blank = |byte: &u8| matches!(*byte, b' ' | b'\t' | b'\r' | b'\n');
    let start = bytes.iter().position(|byte| !is_blank(byte));
    let end = bytes.iter().rposition(|byte| !is_blank(byte));
    match (start, end) {
        (Some(start), Some(end)) => &bytes[start..=end],
        _ => &[],
    }
}

fn trim_ascii_horizontal(bytes: &[u8]) -> &[u8] {
    trim_ascii_horizontal_start(trim_ascii_horizontal_end(bytes))
}

fn trim_ascii_horizontal_start(bytes: &[u8]) -> &[u8] {
    bytes
        .iter()
        .position(|byte| !matches!(*byte, b' ' | b'\t' | b'\r'))
        .map_or(&[], |start| &bytes[start..])
}

fn trim_ascii_horizontal_end(bytes: &[u8]) -> &[u8] {
    bytes
        .iter()
        .rposition(|byte| !matches!(*byte, b' ' | b'\t' | b'\r'))
        .map_or(&[], |end| &bytes[..=end])
}

fn contains_ignore_case_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn backend_name(backend: Backend) -> &'static str {
    match backend {
        Backend::Captured => "captured",
        Backend::Tty => "tty",
    }
}

fn persistence_name(persistence: Persistence) -> &'static str {
    match persistence {
        Persistence::Process => "process",
        Persistence::Session => "session",
    }
}

/// What stands in for the bytes left out of the middle: a pointer to the saved
/// output when there is one, and only the fact of the cut when nothing was saved.
const fn omission_marker(snapshot: &Snapshot) -> &'static str {
    if snapshot.output_file.is_some() {
        OMISSION_MARKER
    } else {
        UNSAVED_OMISSION_MARKER
    }
}

/// The start and end of `bytes`, with the failure lines of the middle between
/// them when the middle has any.
///
/// A test run that prints thousands of lines reports its one failure somewhere
/// in the middle, which a plain head and tail cut away: the model then saw only
/// `FAILED (failures=1)` and spent several calls searching the saved output
/// for which test failed and why. The failures get at most a third of the
/// room; what they leave goes back to the head and tail.
fn excerpt_raw(bytes: &[u8], failures: &[Range<usize>], max_content_bytes: usize, marker: &str) -> Vec<u8> {
    if bytes.len() <= max_content_bytes || max_content_bytes <= marker.len() {
        return head_tail_raw(bytes, max_content_bytes, marker);
    }
    let retained = max_content_bytes - marker.len();
    let head_bytes = retained.div_ceil(2);
    let middle = head_bytes..bytes.len() - (retained - head_bytes);
    let budget = (retained / 3).saturating_sub(marker.len());
    let mut kept: Vec<&[u8]> = Vec::new();
    let mut kept_bytes = 0usize;
    for window in failures
        .iter()
        .filter(|window| middle.start <= window.start && window.end <= middle.end)
    {
        let separator = if kept.is_empty() { 0 } else { marker.len() };
        if kept_bytes + separator + window.len() > budget {
            break;
        }
        kept_bytes += separator + window.len();
        kept.push(&bytes[window.clone()]);
    }
    if kept.is_empty() {
        return head_tail_raw(bytes, max_content_bytes, marker);
    }
    // The head and tail only shrink, so every window kept here still lies
    // between them.
    let rest = retained - marker.len() - kept_bytes;
    let head_bytes = rest.div_ceil(2);
    let mut out = Vec::with_capacity(max_content_bytes);
    out.extend_from_slice(&bytes[..head_bytes]);
    out.extend_from_slice(marker.as_bytes());
    out.extend_from_slice(&kept.join(marker.as_bytes()));
    out.extend_from_slice(marker.as_bytes());
    out.extend_from_slice(&bytes[bytes.len() - (rest - head_bytes)..]);
    out
}

/// The byte ranges of `bytes` that hold a failure line and the lines around
/// it, merged where they touch, in order. Found once per result: the cut tries
/// many budgets and only chooses which of these fit.
fn failure_windows(bytes: &[u8]) -> Vec<Range<usize>> {
    let mut lines: Vec<Range<usize>> = Vec::new();
    let mut start = 0usize;
    for line in bytes.split(|byte| *byte == b'\n') {
        lines.push(start..start + line.len());
        start += line.len() + 1;
    }
    let mut windows: Vec<Range<usize>> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !is_failure_line(&bytes[line.clone()]) {
            continue;
        }
        let first = &lines[index.saturating_sub(FAILURE_CONTEXT_LINES)];
        let last = &lines[(index + FAILURE_CONTEXT_LINES).min(lines.len() - 1)];
        match windows.last_mut() {
            Some(previous) if first.start <= previous.end + 1 => previous.end = last.end,
            _ => windows.push(first.start..last.end),
        }
    }
    windows
}

fn is_failure_line(line: &[u8]) -> bool {
    let line = trim_ascii_whitespace(line);
    FAILURE_LINE_PREFIXES.iter().any(|prefix| line.starts_with(prefix))
        || FAILURE_LINE_SUFFIXES.iter().any(|suffix| line.ends_with(suffix))
        || FAILURE_LINE_INFIXES
            .iter()
            .any(|infix| line.windows(infix.len()).any(|window| window == *infix))
}

fn head_tail_raw(bytes: &[u8], max_content_bytes: usize, marker: &str) -> Vec<u8> {
    if bytes.len() <= max_content_bytes {
        return bytes.to_vec();
    }
    if max_content_bytes <= marker.len() {
        return bytes[..max_content_bytes].to_vec();
    }
    let retained = max_content_bytes - marker.len();
    let head_bytes = retained.div_ceil(2);
    let tail_bytes = retained - head_bytes;
    let mut out = Vec::with_capacity(max_content_bytes);
    out.extend_from_slice(&bytes[..head_bytes.min(bytes.len())]);
    out.extend_from_slice(marker.as_bytes());
    let tail_start = bytes.len().saturating_sub(tail_bytes);
    out.extend_from_slice(&bytes[tail_start..]);
    out
}

#[cfg(test)]
mod tests;
