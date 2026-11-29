//! What a formatted shell observation says about its command, apart from the
//! bookkeeping that differs between two runs that did the same thing.

use serde::{Deserialize, Serialize};
use trogonai_harness_types::{ArtifactHandle, ContentHash};

/// The public lifecycle an observation reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedState {
    /// The command is still running and can be observed again.
    Running,
    /// The command ended on its own.
    Completed,
    /// The command was stopped.
    Stopped,
    /// The runtime no longer knows what became of the command.
    Lost,
}

/// The identity of a retained shell session another call can observe.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShellSessionId(String);

impl ShellSessionId {
    /// The identity as the model was given it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ShellSessionId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What an observation established about its command's output and process.
///
/// Elapsed duration and replay handle names are left out: a command repeated
/// with the same output and status is the same evidence however long it took
/// and wherever its replay was spooled. A content-addressed replay handle is
/// kept by its digest, because that names the bytes rather than the spool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShellContent {
    state: ObservedState,
    backend: String,
    persistence: String,
    exit_code: Option<i64>,
    signal: Option<u32>,
    termination_indeterminate: bool,
    output_truncated: bool,
    output_incomplete: bool,
    accepted_bytes: Option<u32>,
    error: Option<String>,
    output_digest: ContentHash,
    full_output_digest: Option<String>,
}

/// One formatted shell observation, read back as typed evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellEvidence {
    session: Option<ShellSessionId>,
    content: ShellContent,
}

#[derive(Deserialize)]
struct Envelope {
    session_id: Option<String>,
    state: ObservedState,
    backend: String,
    persistence: String,
    output_truncated: bool,
    output_incomplete: bool,
    full_output_handle: Option<String>,
    exit_code: Option<i64>,
    signal: Option<u32>,
    termination_indeterminate: bool,
    accepted_bytes: Option<u32>,
    error: Option<String>,
    output_delta: String,
}

impl ShellEvidence {
    /// Reads an observation formatted by [`super::format_snapshot`].
    ///
    /// `None` for text that is not such an observation, which includes a
    /// shell failure reported as plain text.
    #[must_use]
    pub fn parse(formatted: &str) -> Option<Self> {
        let envelope = serde_json::from_str::<Envelope>(formatted).ok()?;
        let full_output_digest = envelope.full_output_handle.and_then(|handle| {
            ArtifactHandle::new(handle, trogonai_harness_tooling::command_replay::SPOOL_SUFFIX)
                .ok()
                .and_then(|handle| handle.digest_hex().map(str::to_owned))
        });
        Some(Self {
            session: envelope.session_id.map(ShellSessionId),
            content: ShellContent {
                state: envelope.state,
                backend: envelope.backend,
                persistence: envelope.persistence,
                exit_code: envelope.exit_code,
                signal: envelope.signal,
                termination_indeterminate: envelope.termination_indeterminate,
                output_truncated: envelope.output_truncated,
                output_incomplete: envelope.output_incomplete,
                accepted_bytes: envelope.accepted_bytes,
                error: envelope.error,
                output_digest: ContentHash::of(envelope.output_delta.as_bytes()),
                full_output_digest,
            },
        })
    }

    /// Whether the command was still running when it was observed.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.content.state == ObservedState::Running
    }

    /// The session a later call can observe the command through, when one was kept.
    #[must_use]
    pub const fn session(&self) -> Option<&ShellSessionId> {
        self.session.as_ref()
    }

    /// What the observation established, for comparing against earlier ones.
    #[must_use]
    pub const fn content(&self) -> &ShellContent {
        &self.content
    }
}

#[cfg(test)]
mod tests;
