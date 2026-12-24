//! Telling the model what its edits broke, before it asks.
//!
//! Every file a step commits through a mutation tool is reported to the
//! language servers as it lands. Once the step's last result is in, the
//! servers are asked what changed in those files, and one message saying so
//! follows the results: what the step introduced, what persisted, what it
//! fixed, and which files nobody could answer for. A step whose edits were
//! clean adds nothing to the conversation. A slow or missing server costs at
//! most the configured deadline and is reported, never a failed turn.

use std::path::PathBuf;
use std::time::Duration;

use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_host::{CancelToken, Clock, DiagnosticsRequest, DiagnosticsView, FileChange, LanguageServices};
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;
use trogonai_harness_tools::lsp::{ReportStyle, render_report};
use trogonai_harness_types::{Message, SessionId};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::tool_batch::StepBatch;

use crate::constants::LANGUAGE_DIAGNOSTICS_TRACE_SCOPE;

/// Language services as one turn uses them.
pub struct LanguageSurface<'a> {
    /// The servers.
    pub services: &'a dyn LanguageServices,
    /// Whose reports these are; each session is told about an error once.
    pub session: SessionId,
    /// How long a step waits for diagnostics.
    pub deadline: Duration,
    /// Where paths are shown relative to, when there is a workspace.
    pub workspace_root: Option<WorkspaceRoot>,
}

/// Reports one committed change to the servers and remembers the file for the
/// step's report.
pub(crate) async fn record_committed(
    surface: &LanguageSurface<'_>,
    batch: &mut StepBatch,
    handoff: &CommittedFileHandoff,
) {
    let path = PathBuf::from(&handoff.tracker.raw_path);
    let change = match &handoff.tracker.previous_content {
        Some(previous) => FileChange::Modified {
            path: path.clone(),
            previous: previous.clone(),
        },
        None => FileChange::Created { path: path.clone() },
    };
    surface.services.changed(change).await;
    batch.record_written(path);
}

/// Asks about the files this step wrote and holds what is worth saying for the
/// step's close.
pub(crate) async fn collect_step_diagnostics(
    surface: Option<&LanguageSurface<'_>>,
    batch: &mut StepBatch,
    cancel: &CancelToken,
    clock: &dyn Clock,
    tracer: &Tracer,
    trace_context: TraceContext,
) {
    let Some(surface) = surface else {
        return;
    };
    let paths = batch.take_written_paths();
    if paths.is_empty() || cancel.is_cancelled() {
        return;
    }
    let started = clock.elapsed();
    let report = surface
        .services
        .diagnostics(DiagnosticsRequest {
            session: &surface.session,
            paths: &paths,
            view: DiagnosticsView::Changes,
            deadline: surface.deadline,
            cancel,
        })
        .await;
    let paths_count = paths.len();
    let files = report.files.len();
    let unavailable = report.unavailable.len();
    let elapsed_ms = clock.elapsed().saturating_sub(started).as_millis();
    trace_event!(
        tracer,
        LANGUAGE_DIAGNOSTICS_TRACE_SCOPE,
        "step_diagnostics",
        trace_context,
        "paths={paths_count} files={files} unavailable={unavailable} elapsed_ms={elapsed_ms}"
    );
    if let Some(text) = render_report(&report, surface.workspace_root.as_ref(), ReportStyle::AfterStep) {
        batch.hold_diagnostics(Message::system(text));
    }
}
