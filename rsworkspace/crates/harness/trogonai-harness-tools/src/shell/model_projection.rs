//! A smaller model view of a known shell observation.

use std::path::Path;

use super::ObservedState;
use serde::{Deserialize, Serialize};
use trogonai_harness_permissions::command_lex::{tokenize_argv, wrapper_strip_argv};
use trogonai_harness_text::RewriteRule;

mod constants;
use constants::{COMMAND_SEPARATORS, TEXT_DISPLAY_PROGRAMS};

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Backend {
    Captured,
    Tty,
}
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Persistence {
    Process,
    Session,
}
fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ModelSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    state: ObservedState,
    #[serde(skip_serializing_if = "Option::is_none")]
    backend: Option<Backend>,
    #[serde(skip_serializing_if = "Option::is_none")]
    persistence: Option<Persistence>,
    #[serde(skip_serializing_if = "is_false")]
    output_truncated: bool,
    #[serde(skip_serializing_if = "is_false")]
    output_incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_terminal_safe: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    full_output_handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signal: Option<u32>,
    #[serde(skip_serializing_if = "is_false")]
    termination_indeterminate: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accepted_bytes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_guidance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    output_delta: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<String>,
}

impl ModelSnapshot {
    /// Whether this one result holds everything the command printed. A session
    /// id means the command was once reported as still running, so part of its
    /// output went out in an earlier result.
    fn holds_whole_output(&self) -> bool {
        matches!(self.state, ObservedState::Completed)
            && self.session_id.is_none()
            && !self.output_truncated
            && !self.output_incomplete
    }
}

/// Projects only a known shell envelope; unknown wire fields retain their original representation.
///
/// The output is rewritten here, at request time, rather than when the command
/// finished: the session keeps what the command printed, and the full output
/// stays reachable through its handle. The rules are deterministic, so every
/// request projects the same history to the same bytes.
///
/// A result that shows the whole output drops its handle, which would only read
/// back text the model already has, and the always-true terminal-safe flag:
/// every request re-sends the history, so both cost tokens on each later call.
/// Truncated, rewritten, or partial output keeps them.
///
/// `rewrite` is [`rewrites_output`] for the call that produced the result.
#[must_use]
pub fn model_snapshot_content(canonical: &str, rewrite: bool) -> Option<String> {
    super::ShellEvidence::parse(canonical)?;
    let mut snapshot: ModelSnapshot = serde_json::from_str(canonical).ok()?;
    let mut shows_whole_output = snapshot.holds_whole_output();
    if rewrite {
        let rewritten = trogonai_harness_text::rewrite_command_output(&snapshot.output_delta, &RewriteRule::ALL);
        if rewritten.is_rewritten() {
            snapshot.output_delta = rewritten.into_text();
            shows_whole_output = false;
        }
    }
    if shows_whole_output {
        snapshot.full_output_handle = None;
        snapshot.output_terminal_safe = snapshot.output_terminal_safe.filter(|safe| !safe);
    }
    if snapshot.session_id.is_none() {
        if snapshot.backend == Some(Backend::Captured) {
            snapshot.backend = None;
        }
        if snapshot.persistence == Some(Persistence::Process) {
            snapshot.persistence = None;
        }
    }
    let body = serde_json::to_string(&snapshot).ok()?;
    (body.len() < canonical.len()).then_some(body)
}

#[derive(Deserialize)]
struct CommandArgument {
    command: String,
}

/// Whether a shell call's output may be rewritten for the model.
///
/// The rules are for what a build or test run prints. A command that shows
/// text already saved, such as `cat test-output.txt`, keeps its output as
/// printed: the model asked to read that text, and a marker in place of the
/// lines it needs sends it back to read them again. A command the lexer cannot
/// read keeps its output too, because its source is unknown. A call with no
/// command, such as waiting on a running session, is rewritten as before.
#[must_use]
pub fn rewrites_output(arguments_json: &str) -> bool {
    let Ok(CommandArgument { command }) = serde_json::from_str(arguments_json) else {
        return true;
    };
    let Ok(tokens) = tokenize_argv(&command) else {
        return false;
    };
    !tokens
        .split(|token| !token.quoted && COMMAND_SEPARATORS.contains(&token.raw))
        .filter(|argv| !argv.is_empty())
        .any(|argv| {
            let Some(program) = wrapper_strip_argv(argv).and_then(<[_]>::first) else {
                return true;
            };
            Path::new(&program.value)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| TEXT_DISPLAY_PROGRAMS.contains(&name))
        })
}

#[cfg(test)]
mod tests;
