//! A smaller model view of a known shell observation.

use super::ObservedState;
use serde::{Deserialize, Serialize};
use trogonai_harness_text::RewriteRule;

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
    output_terminal_safe: bool,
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
    output_delta: String,
}

/// Projects only a known shell envelope; unknown wire fields retain their original representation.
///
/// The output is rewritten here, at request time, rather than when the command
/// finished: the session keeps what the command printed, and the full output
/// stays reachable through its handle. The rules are deterministic, so every
/// request projects the same history to the same bytes.
#[must_use]
pub fn model_snapshot_content(canonical: &str) -> Option<String> {
    super::ShellEvidence::parse(canonical)?;
    let mut snapshot: ModelSnapshot = serde_json::from_str(canonical).ok()?;
    let rewritten = trogonai_harness_text::rewrite_command_output(&snapshot.output_delta, &RewriteRule::ALL);
    if rewritten.is_rewritten() {
        snapshot.output_delta = rewritten.into_text();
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

#[cfg(test)]
mod tests;
