//! Application composition for session transitions, restoration, and replay.
//!
//! Rust keeps the owned persistence and session state in lower crates and expresses the
//! application-only effects as contracts here, at the composition root. This preserves
//! sequencing without introducing a dependency from those lower crates back to rendering,
//! background work, or subagents.

use std::path::Path;
use std::time::Duration;

pub use crate::constants::LIVE_SESSION_WORKER_CANCEL_TIMEOUT;
use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_host::TerminalTitle;
use trogonai_harness_interaction::app_session_runtime::ResumeViewStage;
use trogonai_harness_session::resume_view::LoadOutcome;
use trogonai_harness_tooling::{
    MAX_RUN_COMMAND_REFLOW_BYTES, format_historical_terminal_display_target, format_run_command_detail_bounded,
};
use trogonai_harness_types::{ModelId, PersistedToolResult, PersistedToolStatus, ToolCall};

/// Sets the terminal tab to the cached session title or build and workspace.
pub fn sync_terminal_title(
    cached_session_title: Option<&str>,
    workspace_root: &Path,
    trogonai_version: &str,
    terminal_title: &dyn TerminalTitle,
) {
    let label = cached_session_title
        .map(str::to_owned)
        .unwrap_or_else(|| default_terminal_title_label(workspace_root, trogonai_version));
    if let Ok(label) = ModelId::new(label) {
        terminal_title.set_model(&label);
    } else if let Ok(fallback) = ModelId::new(format!("v{trogonai_version}")) {
        terminal_title.set_model(&fallback);
    }
}

/// Builds the terminal title from the running build and workspace.
#[must_use]
pub fn default_terminal_title_label(workspace_root: &Path, trogonai_version: &str) -> String {
    let folder = workspace_root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("workspace");
    format!("v{trogonai_version} | {folder}")
}

/// Why a generated title could not be installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleGenerationFailureReason {
    /// The background worker could not be started.
    SpawnFailed,
    /// The attempt was cancelled.
    Cancelled,
    /// The provider stream failed in transit.
    TransportError,
    /// The provider refused the request.
    ProviderFailure,
    /// The provider returned no title text.
    EmptyContent,
    /// The returned text could not become a safe title.
    Unsanitizable,
    /// No durable session remained active.
    NoActiveSession,
    /// Another session became active before completion.
    SessionChanged,
    /// The active session was no longer writable.
    NotWritable,
    /// Persisting the generated title failed.
    InstallFailed,
    /// A user-supplied title won the race.
    UserTitlePresent,
}

/// Final state retained for title-generation diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TitleGenerationStatus {
    /// No attempt has completed.
    #[default]
    None,
    /// A generated title was installed.
    Installed,
    /// A generated title was dropped at apply time.
    Dropped,
    /// Generation or installation failed.
    Failed,
}

/// Diagnostic snapshot of the latest title-generation attempt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleGenerationLastResult {
    /// Final state of the attempt.
    pub status: TitleGenerationStatus,
    /// Stable failure category, when applicable.
    pub reason: Option<TitleGenerationFailureReason>,
    /// Provider or platform failure detail.
    pub detail: String,
    /// Attempt duration in milliseconds.
    pub elapsed_ms: Option<u64>,
    model: String,
    session_id: String,
}

impl TitleGenerationLastResult {
    /// Model used by the attempt.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Session the attempt was started for.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

/// Maps historical shell session ids to their launch-command label.
///
/// Session ids restart per process, so a later record for the same id wins.
#[derive(Clone, Debug, Default)]
pub struct HistoricalSessionLabels {
    workspace_root: String,
    map: std::collections::HashMap<String, HistoricalSessionLabel>,
}

/// Compact and reflow-bound launch text for one historical session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoricalSessionLabel {
    /// Compact-bound text baked into frozen status lines.
    pub label: String,
    /// Reflow-bound command stored as tool-detail metadata.
    pub reflow: Option<String>,
}

impl HistoricalSessionLabels {
    /// Records labels relative to `workspace_root`.
    #[must_use]
    pub fn new(workspace_root: impl Into<String>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            map: std::collections::HashMap::new(),
        }
    }

    /// Returns the recorded compact launch-command label for a session-scoped call.
    #[must_use]
    pub fn compact_for_call(&self, call: &ToolCall) -> Option<&str> {
        Some(self.entry_for_call(call)?.label.as_str())
    }

    /// Returns the recorded reflow-bound launch command for a session-scoped call.
    #[must_use]
    pub fn reflow_for_call(&self, call: &ToolCall) -> Option<&str> {
        self.entry_for_call(call)?.reflow.as_deref()
    }

    fn entry_for_call(&self, call: &ToolCall) -> Option<&HistoricalSessionLabel> {
        let arguments: Value = serde_json::from_str(&call.arguments_json).ok()?;
        let session_id = arguments.get("session_id")?.as_str()?;
        self.map.get(session_id)
    }

    /// Records the launch command of a completed `run` whose result still names
    /// a live session.
    pub fn record(&mut self, call: &ToolCall, result: &PersistedToolResult) {
        if result.status != PersistedToolStatus::Success {
            return;
        }
        let Ok(arguments) = serde_json::from_str::<Value>(&call.arguments_json) else {
            return;
        };
        let Some(command) = arguments.get("command").and_then(Value::as_str) else {
            return;
        };
        let output = if result.output.is_empty() {
            match result.memory.output().preview() {
                Some(preview) => preview,
                None => return,
            }
        } else {
            result.output.as_str()
        };
        let Some(session_id) = historical_session_id_from_output(output) else {
            return;
        };
        let Some(label) = format_historical_terminal_display_target(command, &self.workspace_root) else {
            return;
        };
        let reflow = format_run_command_detail_bounded(command, &self.workspace_root, MAX_RUN_COMMAND_REFLOW_BYTES);
        self.map.insert(session_id, HistoricalSessionLabel { label, reflow });
    }
}

fn historical_session_id_from_output(output: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<Value>(output)
        && let Some(session_id) = value.get("session_id").and_then(Value::as_str)
        && valid_historical_session_id(session_id)
    {
        return Some(session_id.to_owned());
    }
    const KEY: &str = "\"session_id\":\"";
    let start = output.find(KEY)? + KEY.len();
    let end = output[start..].find('"')? + start;
    let session_id = &output[start..end];
    valid_historical_session_id(session_id).then(|| session_id.to_owned())
}

fn valid_historical_session_id(session_id: &str) -> bool {
    let len = session_id.len();
    (1..=128).contains(&len)
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Surface capable of staging a trusted cached resume view.
pub trait ResumeViewSurface {
    /// Appends trusted terminal text and returns its transcript entry.
    fn append_cached_view(&mut self, text: &str) -> u32;
}

/// A staged view together with the admission that must remain owned until
/// authoritative resume finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedResumeView {
    /// Whether safe text was painted.
    pub stage: ResumeViewStage,
    /// The classified view retained for the subsequent resume.
    pub admission: LoadOutcome,
}

/// The application-level session runtime.
///
/// It holds no state: what it composes is passed to each associated function.
pub struct AppSessionRuntime;

impl AppSessionRuntime {
    /// Stages only an exact, complete cached view captured at the current
    /// terminal size. Older views remain admission evidence but are not painted.
    pub fn stage_resume_view(
        admission: LoadOutcome,
        terminal_rows: u16,
        terminal_cols: u16,
        surface: &mut dyn ResumeViewSurface,
    ) -> StagedResumeView {
        let stage = match &admission {
            LoadOutcome::Exact(view) if view.capture.can_paint_at(terminal_rows, terminal_cols) => {
                ResumeViewStage::Ready(surface.append_cached_view(&view.text))
            }
            LoadOutcome::Missing
            | LoadOutcome::Invalid
            | LoadOutcome::Stale
            | LoadOutcome::Exact(_)
            | LoadOutcome::Older(_) => ResumeViewStage::None,
        };
        StagedResumeView { stage, admission }
    }
}

/// Platform job-control operation.
#[async_trait(?Send)]
pub trait Suspension {
    /// Suspends and later returns after continuation.
    async fn suspend(&mut self) -> Result<(), String>;
}

/// Whether a worker wait that has run for `elapsed` should give up and let
/// the session transition proceed without the worker having gone idle.
#[must_use]
pub const fn live_session_worker_wait_timed_out(elapsed: Duration) -> bool {
    elapsed.as_millis() >= LIVE_SESSION_WORKER_CANCEL_TIMEOUT.as_millis()
}

#[cfg(test)]
#[path = "app_session_runtime_tests.rs"]
mod tests;
