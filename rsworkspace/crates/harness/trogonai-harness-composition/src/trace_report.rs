//! Private `/trace` diagnostic reports.
//!
//! The report is composition behavior because it combines agent, gateway,
//! tooling, and host facts; it draws no terminal, and the interactive
//! application adds only the transcript timeline. Formatting remains pure;
//! writing the report goes through [`trogonai_harness_host::PrivateFiles`].

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use trogonai_harness_agent::compaction_metrics::Event as CompactionEvent;
use trogonai_harness_agent::diagnostics::SessionDiagnostics;
use trogonai_harness_agent::model_cache_runtime::ModelCacheTrace;
use trogonai_harness_agent::model_catalog_metrics::Event as ModelCatalogEvent;
use trogonai_harness_agent::render_metrics::Event as RenderEvent;
use trogonai_harness_contracts::SessionGrant;
use trogonai_harness_gateway::{
    Capabilities, ImageInputSupport, ModelCallCounts, ModelPurpose, NetworkCallKind, TracedNetworkCall,
};
use trogonai_harness_host::{Clock, Entropy, PrivateFileError, PrivateFiles};
use trogonai_harness_interaction::app_commands::{first_useful_preview_line, interrupted_tool_arguments, trace_line};
use trogonai_harness_text::{Capped, mask_secrets};
use trogonai_harness_tooling::{ToolCallOutcome, TracedPayloads, TracedToolCall};
use trogonai_harness_types::{CivilDateTime, HistoryTurn, ModelId, UnixMillis};

use crate::app_session_runtime::{TitleGenerationFailureReason, TitleGenerationLastResult, TitleGenerationStatus};
pub use crate::constants::{LAST_SHUTDOWN_MAX_STAGES, LAST_SHUTDOWN_REPORT_MAX_BYTES};
use crate::constants::{
    TRACE_COMPACTION_MAX_EVENTS, TRACE_MAX_LINES, TRACE_TAIL_BYTES, TRACE_TRANSCRIPT_MAX_LINE_BYTES, WRITE_CANNOT_FAIL,
};

/// Facts every diagnostic report starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary<'a> {
    /// Running application version.
    pub version: &'a str,
    /// Source revision, when the build recorded one.
    pub revision: &'a str,
    /// Target platform label.
    pub platform: &'a str,
    /// Build profile label.
    pub build: &'a str,
    /// Selected model.
    pub model: &'a str,
    /// Whether fast inference is enabled.
    pub fast_mode: bool,
    /// Active permission mode label.
    pub permission_mode: &'a str,
    /// Effective sandbox label.
    pub sandbox: &'a str,
    /// Workspace root.
    pub workspace: &'a str,
}

/// Optional application sections supplied to [`build_trace_report`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Sections<'a> {
    /// Current application state.
    pub current_state: &'a str,
    /// Recent problems.
    pub problems: &'a str,
    /// Session-title generation state.
    pub session_title: &'a str,
    /// Permission grants.
    pub permissions: &'a str,
    /// Subagent state.
    pub subagents: &'a str,
    /// Model catalog cache state and selected-model capabilities.
    pub model_catalog_state: &'a str,
    /// Runtime context.
    pub runtime_context: &'a str,
    /// Renderer state.
    pub renderer_state: &'a str,
    /// Sanitized transcript timeline.
    pub transcript_timeline: &'a str,
    /// Optional low-level trace log bytes.
    pub trace_log: Option<(&'a Path, &'a [u8])>,
    /// Raw last-shutdown.json contents from the previous interactive exit.
    pub last_shutdown: Option<&'a str>,
}

/// Authentication facts safe to include in a trace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthState<'a> {
    /// Active credential source label.
    pub source: &'a str,
    /// Whether credentials can be refreshed.
    pub refreshable: bool,
    /// Gateway-team resolution label.
    pub gateway_team: &'a str,
}

/// Worker facts included in current state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkerState<'a> {
    /// Whether a turn is processing.
    pub processing: bool,
    /// Number of queued prompts.
    pub queued: usize,
    /// Whether cancellation was requested.
    pub cancel_requested: bool,
    /// Pending permission label.
    pub pending_permission: Option<&'a str>,
}

/// Application facts included in current state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CurrentState<'a> {
    /// Active session identifier.
    pub session_id: Option<&'a str>,
    /// Active session storage directory.
    pub session_dir: Option<&'a str>,
    /// Agent step budget.
    pub agent_step_limit: Option<usize>,
    /// Reasoning effort label.
    pub effort: Option<&'a str>,
    /// Total input tokens.
    pub total_input_tokens: Option<u64>,
    /// Total output tokens.
    pub total_output_tokens: Option<u64>,
    /// Total web searches.
    pub total_web_search_requests: Option<u64>,
    /// Authentication state.
    pub auth: Option<AuthState<'a>>,
    /// Worker state.
    pub worker: Option<WorkerState<'a>>,
    /// Pending question labels and option counts.
    pub pending_questions: Vec<(&'a str, usize)>,
    /// Pending image media types and paths.
    pub pending_images: Vec<(&'a str, &'a str)>,
    /// Whether project context is enabled and how many bytes were loaded.
    pub project_context: Option<(bool, usize)>,
    /// Stream state summary.
    pub stream: Option<&'a str>,
    /// Terminal dimensions.
    pub terminal: Option<(u16, u16)>,
    /// Renderer metric summary.
    pub metrics: Option<&'a str>,
}

/// One problem already classified by the composition root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Problem<'a> {
    /// Person-readable, potentially sensitive text.
    pub text: &'a str,
}

/// Session-title state included in a private diagnostic report.
#[derive(Clone, Copy, Debug, Default)]
pub struct SessionTitleSummary<'a> {
    /// Whether generated titles are enabled.
    pub setting_enabled: Option<bool>,
    /// Cached title displayed by the application.
    pub title: Option<&'a str>,
    /// Active generation, when one is running.
    pub running: Option<RunningTitleGeneration<'a>>,
    /// Most recently completed generation attempt.
    pub last: Option<&'a TitleGenerationLastResult>,
}

/// Identity and timing of an active title-generation attempt.
#[derive(Clone, Copy, Debug)]
pub struct RunningTitleGeneration<'a> {
    /// Session the attempt names.
    pub session_id: &'a str,
    /// Model serving the attempt.
    pub model: &'a str,
    /// Milliseconds elapsed so far.
    pub elapsed_ms: Option<u64>,
}

/// One background task included in runtime context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackgroundTask<'a> {
    /// Task identifier.
    pub id: u64,
    /// Public task state label.
    pub state: &'a str,
    /// Process identifier label.
    pub pid: &'a str,
    /// Working directory.
    pub cwd: &'a str,
    /// Command line.
    pub command: &'a str,
    /// Log path.
    pub log: &'a str,
    /// Optional server URL.
    pub server_url: Option<&'a str>,
}

/// One MCP server included in runtime context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpServer<'a> {
    /// Configured server name.
    pub name: &'a str,
    /// Public connection-state label.
    pub state: &'a str,
    /// Number of tools discovered.
    pub tool_count: usize,
    /// Launch command.
    pub command: &'a str,
    /// Last connection error.
    pub error: Option<&'a str>,
}

/// Environment, background, and MCP facts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuntimeContext<'a> {
    /// Terminal type.
    pub term: Option<&'a str>,
    /// Terminal program.
    pub term_program: Option<&'a str>,
    /// Locale.
    pub lang: Option<&'a str>,
    /// Background tasks.
    pub background_tasks: Vec<BackgroundTask<'a>>,
    /// MCP discovery is still running.
    pub mcp_discovering: bool,
    /// MCP runtime was installed.
    pub mcp_loaded: bool,
    /// Configured MCP servers.
    pub mcp_servers: Vec<McpServer<'a>>,
}

/// Renderer facts that do not require the renderer itself to format them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RendererState<'a> {
    /// Layout line.
    pub layout: &'a str,
    /// Cursor line.
    pub cursor: &'a str,
    /// Transcript line.
    pub transcript: &'a str,
    /// Committed-projection line.
    pub projection: &'a str,
    /// Replaceable-entry line.
    pub replaceable: &'a str,
    /// Shadow-grid summary, when available.
    pub shadow_grid: Option<&'a str>,
    /// Non-empty visible shadow-grid rows.
    pub visible_rows: Vec<(u16, &'a str)>,
}

/// One subagent included in the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubagentState<'a> {
    /// Stable identifier.
    pub id: &'a str,
    /// User-facing label.
    pub label: &'a str,
    /// Public status label.
    pub status: &'a str,
    /// Unread event count.
    pub unread: usize,
    /// Whether external work is still running.
    pub external_busy: bool,
}

/// Whether a network call belongs in the report's problems section.
#[must_use]
pub fn network_call_is_error(call: &TracedNetworkCall) -> bool {
    call.is_error()
}

/// Masks a value that remains on the same report line.
#[must_use]
pub fn write_masked_inline(text: &str) -> String {
    mask_secrets(text).into_string()
}

/// Formats authentication state without exposing credentials.
#[must_use]
pub fn write_auth_state_summary(auth: Option<AuthState<'_>>) -> String {
    auth.map_or_else(String::new, |auth| {
        format!(
            "auth: source={} refreshable={} gateway_team={}\n",
            auth.source,
            bool_label(auth.refreshable),
            auth.gateway_team
        )
    })
}

/// Formats current application state from its typed snapshot.
#[must_use]
pub fn write_current_state_summary(state: &CurrentState<'_>) -> String {
    let mut out = String::from("\n## Current State\n");
    if let Some(id) = state.session_id {
        writeln!(out, "session_id: {id}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(directory) = state.session_dir {
        writeln!(out, "session_dir: {}", write_masked_inline(directory)).expect(WRITE_CANNOT_FAIL);
    }
    if let Some(limit) = state.agent_step_limit {
        writeln!(out, "agent_step_limit: {limit}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(effort) = state.effort {
        writeln!(out, "effort: {effort}").expect(WRITE_CANNOT_FAIL);
    }
    if let (Some(input), Some(output)) = (state.total_input_tokens, state.total_output_tokens) {
        writeln!(out, "tokens_total: {input}->{output}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(searches) = state.total_web_search_requests {
        writeln!(out, "web_search_requests_total: {searches}").expect(WRITE_CANNOT_FAIL);
    }
    out.push_str(&write_auth_state_summary(state.auth));
    if let Some(worker) = state.worker {
        writeln!(
            out,
            "worker: processing={} queued={} cancel={}",
            bool_label(worker.processing),
            worker.queued,
            bool_label(worker.cancel_requested)
        )
        .expect(WRITE_CANNOT_FAIL);
        if let Some(label) = worker.pending_permission {
            writeln!(out, "pending_permission: {}", write_masked_inline(label)).expect(WRITE_CANNOT_FAIL);
        }
    }
    if !state.pending_questions.is_empty() {
        writeln!(out, "pending_questions: {}", state.pending_questions.len()).expect(WRITE_CANNOT_FAIL);
        for (question, options) in state.pending_questions.iter().take(3) {
            writeln!(out, "  - {} options={options}", write_masked_inline(question)).expect(WRITE_CANNOT_FAIL);
        }
        if state.pending_questions.len() > 3 {
            writeln!(
                out,
                "  ... {} more pending questions",
                state.pending_questions.len() - 3
            )
            .expect(WRITE_CANNOT_FAIL);
        }
    }
    if !state.pending_images.is_empty() {
        writeln!(out, "pending_images: {}", state.pending_images.len()).expect(WRITE_CANNOT_FAIL);
        for (media, path) in state.pending_images.iter().take(3) {
            writeln!(out, "  - media={media} path={}", write_masked_inline(path)).expect(WRITE_CANNOT_FAIL);
        }
    }
    if let Some((enabled, bytes)) = state.project_context {
        write!(out, "project_context: enabled={}", bool_label(enabled)).expect(WRITE_CANNOT_FAIL);
        if bytes == 0 {
            out.push_str(" not_loaded\n");
        } else {
            writeln!(out, " bytes={bytes}").expect(WRITE_CANNOT_FAIL);
        }
    }
    if let Some(stream) = state.stream {
        writeln!(out, "stream: {stream}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some((cols, rows)) = state.terminal {
        writeln!(out, "terminal: {cols} cols x {rows} rows").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(metrics) = state.metrics {
        writeln!(out, "metrics: {metrics}").expect(WRITE_CANNOT_FAIL);
    }
    out
}

/// Formats the most recent compaction failures for the Problems section.
#[must_use]
pub fn write_compaction_failure_problems(events: &[CompactionEvent]) -> String {
    let mut out = String::new();
    let mut reported = 0;
    for event in events.iter().rev() {
        if !event.failed() {
            continue;
        }
        reported += 1;
        if reported > 3 {
            break;
        }
        write!(out, "- context compaction {}", event.name()).expect(WRITE_CANNOT_FAIL);
        if event.turn_id() != 0 {
            write!(out, " turn_id={}", event.turn_id()).expect(WRITE_CANNOT_FAIL);
        }
        if !event.detail().is_empty() {
            write!(out, " detail=").expect(WRITE_CANNOT_FAIL);
            let detail = event.detail();
            let visible = if detail.len() > 160 {
                &detail[..trogonai_harness_text::boundary::backward_boundary(detail, 160)]
            } else {
                detail
            };
            out.push_str(&trogonai_harness_interaction::app_commands::write_trace_text_neutralized(visible));
            if detail.len() > 160 {
                out.push_str(" ...");
            }
        }
        out.push('\n');
    }
    out
}

/// Formats the always-on compaction decision and failure trail.
#[must_use]
pub fn write_compaction_summary(events: &[CompactionEvent]) -> String {
    let mut out = String::from("\n## Context Compaction\n");
    if events.is_empty() {
        out.push_str("(none recorded)\n");
        return out;
    }
    let failed = events.iter().filter(|event| event.failed()).count();
    write!(out, "last={} failed={failed}", events.len()).expect(WRITE_CANNOT_FAIL);
    let overwritten = events.first().map_or(0, |event| event.sequence().saturating_sub(1));
    if overwritten > 0 {
        write!(out, " overwritten_before={overwritten}").expect(WRITE_CANNOT_FAIL);
    }
    out.push_str(" (always recorded; does not require TROGONAI_AGENT_TRACE)\n");

    let start = events.len().saturating_sub(TRACE_COMPACTION_MAX_EVENTS);
    if start > 0 {
        writeln!(out, "... ({start} older events omitted)").expect(WRITE_CANNOT_FAIL);
    }
    for event in &events[start..] {
        let mut line = String::new();
        write_trace_timestamp_ms(&mut line, event.timestamp_ms());
        write!(line, " event={}", event.name()).expect(WRITE_CANNOT_FAIL);
        if event.turn_id() != 0 {
            write!(line, " turn_id={}", event.turn_id()).expect(WRITE_CANNOT_FAIL);
        }
        if event.step_id() != 0 {
            write!(line, " step_id={}", event.step_id()).expect(WRITE_CANNOT_FAIL);
        }
        if event.subagent_id() != 0 {
            write!(line, " subagent_id={}", event.subagent_id()).expect(WRITE_CANNOT_FAIL);
        }
        if event.failed() {
            line.push_str(" failed");
        }
        if !event.detail().is_empty() {
            line.push(' ');
            line.push_str(event.detail());
        }
        if event.truncated() {
            line.push_str(" ...");
        }
        let visible = if line.len() > TRACE_TRANSCRIPT_MAX_LINE_BYTES {
            &line[..trogonai_harness_text::boundary::backward_boundary(&line, TRACE_TRANSCRIPT_MAX_LINE_BYTES)]
        } else {
            &line
        };
        out.push_str(&trogonai_harness_interaction::app_commands::write_trace_text_neutralized(visible));
        if line.len() > TRACE_TRANSCRIPT_MAX_LINE_BYTES {
            out.push_str(" ...\n");
        } else {
            out.push('\n');
        }
    }
    out
}

/// Formats recent failed model-catalog operations for the Problems section.
#[must_use]
pub fn write_model_catalog_failure_problems(events: &[ModelCatalogEvent]) -> String {
    let mut out = String::new();
    for event in events.iter().rev().filter(|event| event.failed()).take(3) {
        write!(out, "- model catalog {}", event.kind().name()).expect(WRITE_CANNOT_FAIL);
        if !event.detail().is_empty() {
            write!(
                out,
                " detail={}",
                trogonai_harness_interaction::app_commands::write_trace_text_neutralized(event.detail())
            )
            .expect(WRITE_CANNOT_FAIL);
        }
        out.push('\n');
    }
    out
}

/// Formats the catalog cache state and the selected model's resolved capabilities.
#[must_use]
pub fn write_model_catalog_state(
    cache: Option<&ModelCacheTrace>,
    selected: Option<(&ModelId, &Capabilities)>,
) -> String {
    let mut out = String::new();
    if let Some(cache) = cache {
        write!(out, "state={} entries={}", cache.state, cache.entries).expect(WRITE_CANNOT_FAIL);
        if let Some(age) = cache.since_last_attempt {
            write!(out, " last_attempt={}s ago", age.as_secs()).expect(WRITE_CANNOT_FAIL);
        }
        if let Some(failure) = &cache.failure {
            write!(out, " failure={} retryable={}", failure.category, failure.retryable).expect(WRITE_CANNOT_FAIL);
            if let Some(status) = failure.http_status {
                write!(out, " status={}", status.code()).expect(WRITE_CANNOT_FAIL);
            }
            if failure.anonymous_fallback {
                out.push_str(" anonymous_fallback=true");
            }
        }
        out.push('\n');
    }
    if let Some((model, capabilities)) = selected {
        let features = capabilities.features();
        write!(
            out,
            "selected_model={} image_input={} vision={} file_input={} tool_use={}",
            trogonai_harness_interaction::app_commands::write_trace_text_neutralized(model.as_str()),
            match capabilities.image_input_support() {
                ImageInputSupport::Unknown => "unknown",
                ImageInputSupport::NonNative => "non_native",
                ImageInputSupport::Native => "native",
            },
            features.vision,
            features.file_input,
            features.tool_use
        )
        .expect(WRITE_CANNOT_FAIL);
        if let Some(window) = capabilities.context_window() {
            write!(out, " context_window={window}").expect(WRITE_CANNOT_FAIL);
        }
        out.push('\n');
    }
    out
}

/// Formats the always-on model-catalog outcome trail.
#[must_use]
pub fn write_model_catalog_summary(state: &str, events: &[ModelCatalogEvent]) -> String {
    let mut out = String::from("\n## Model Catalog\n");
    out.push_str(state);
    if events.is_empty() {
        out.push_str("(none recorded)\n");
        return out;
    }
    let failed = events.iter().filter(|event| event.failed()).count();
    write!(out, "last={} failed={failed}", events.len()).expect(WRITE_CANNOT_FAIL);
    let overwritten = events.first().map_or(0, |event| event.sequence().saturating_sub(1));
    if overwritten > 0 {
        write!(out, " overwritten_before={overwritten}").expect(WRITE_CANNOT_FAIL);
    }
    out.push_str(" (always recorded; does not require TROGONAI_AGENT_TRACE)\n");
    for event in events {
        write_trace_timestamp_ms(&mut out, event.timestamp_ms());
        write!(
            out,
            " event={} failed={} detail={}",
            event.kind().name(),
            event.failed(),
            trogonai_harness_interaction::app_commands::write_trace_text_neutralized(event.detail())
        )
        .expect(WRITE_CANNOT_FAIL);
        if event.truncated() {
            out.push_str(" truncated=true");
        }
        out.push('\n');
    }
    out
}

/// Formats the renderer breadcrumb trail.
#[must_use]
pub fn write_render_events_summary(events: &[RenderEvent]) -> String {
    let mut out = String::from("\n## Recent Renderer Events\n");
    out.push_str("Internal rendering decisions, not terminal readback. Idle and same-row updates are omitted.\n");
    if events.is_empty() {
        out.push_str("(none recorded)\n");
        return out;
    }
    let overwritten = events.first().map_or(0, |event| event.sequence().saturating_sub(1));
    writeln!(
        out,
        "retained={} capacity={} overwritten_before={overwritten}",
        events.len(),
        trogonai_harness_agent::render_metrics::RING_CAPACITY,
    )
    .expect(WRITE_CANNOT_FAIL);
    for event in events {
        write_trace_timestamp_ms(&mut out, event.timestamp_ms());
        write!(
            out,
            " seq={} kind={} {}",
            event.sequence(),
            event.kind().name(),
            trogonai_harness_interaction::app_commands::write_trace_text_neutralized(event.detail())
        )
        .expect(WRITE_CANNOT_FAIL);
        if event.truncated() {
            out.push_str(" [truncated]");
        }
        out.push('\n');
    }
    out
}

/// Writes `timestamp_ms` as the bracketed UTC timestamp every `/trace`
/// section uses, so the sections of one report line up.
pub fn write_trace_timestamp_ms(out: &mut String, timestamp_ms: i64) {
    let millis = UnixMillis::new(timestamp_ms);
    let timestamp = CivilDateTime::from_unix_millis(millis);
    let ms = millis.as_millis().rem_euclid(1_000);
    let text = timestamp.to_string();
    write!(out, "[{}.{ms:03}Z]", text.trim_end_matches('Z')).expect(WRITE_CANNOT_FAIL);
}

/// Formats already-classified problems, or the explicit healthy fallback.
#[must_use]
pub fn write_problems_summary(problems: &[Problem<'_>]) -> String {
    let mut out = String::from("\n## Problems\n");
    if problems.is_empty() {
        out.push_str("- no obvious errors captured in recent network, tool, compaction, subagent, or MCP state\n");
    } else {
        for problem in problems {
            writeln!(out, "- {}", write_masked_inline(problem.text)).expect(WRITE_CANNOT_FAIL);
        }
    }
    out
}

/// Formats the cached title and retained background-generation outcome.
#[must_use]
pub fn write_session_title_summary(summary: &SessionTitleSummary<'_>) -> String {
    let mut out = String::from("\n## Session Title\n");
    if let Some(enabled) = summary.setting_enabled {
        writeln!(out, "setting: {}", bool_label(enabled)).expect(WRITE_CANNOT_FAIL);
    }
    match summary.title {
        Some(title) => writeln!(out, "title: {}", write_masked_inline(title)).expect(WRITE_CANNOT_FAIL),
        None => out.push_str("title: (none)\n"),
    }
    if let Some(running) = summary.running {
        write!(
            out,
            "generation: status=running session={} model={}",
            running.session_id, running.model
        )
        .expect(WRITE_CANNOT_FAIL);
        if let Some(elapsed_ms) = running.elapsed_ms {
            write!(out, " elapsed={elapsed_ms}ms").expect(WRITE_CANNOT_FAIL);
        }
        out.push('\n');
        return out;
    }
    let Some(last) = summary.last else {
        out.push_str("generation: status=none\n");
        return out;
    };
    write!(out, "generation: status={}", title_generation_status_label(last.status)).expect(WRITE_CANNOT_FAIL);
    if !last.session_id().is_empty() {
        write!(out, " session={}", last.session_id()).expect(WRITE_CANNOT_FAIL);
    }
    if !last.model().is_empty() {
        write!(out, " model={}", last.model()).expect(WRITE_CANNOT_FAIL);
    }
    if let Some(reason) = last.reason {
        write!(out, " reason={}", title_generation_failure_label(reason)).expect(WRITE_CANNOT_FAIL);
    }
    if !last.detail.is_empty() {
        write!(out, " detail={}", write_masked_inline(&last.detail)).expect(WRITE_CANNOT_FAIL);
    }
    if let Some(elapsed_ms) = last.elapsed_ms {
        write!(out, " elapsed={elapsed_ms}ms").expect(WRITE_CANNOT_FAIL);
    }
    out.push('\n');
    out
}

const fn title_generation_status_label(status: TitleGenerationStatus) -> &'static str {
    match status {
        TitleGenerationStatus::None => "none",
        TitleGenerationStatus::Installed => "installed",
        TitleGenerationStatus::Dropped => "dropped",
        TitleGenerationStatus::Failed => "failed",
    }
}

const fn title_generation_failure_label(reason: TitleGenerationFailureReason) -> &'static str {
    match reason {
        TitleGenerationFailureReason::SpawnFailed => "spawn_failed",
        TitleGenerationFailureReason::Cancelled => "cancelled",
        TitleGenerationFailureReason::TransportError => "transport_error",
        TitleGenerationFailureReason::ProviderFailure => "provider_failure",
        TitleGenerationFailureReason::EmptyContent => "empty_content",
        TitleGenerationFailureReason::Unsanitizable => "unsanitizable",
        TitleGenerationFailureReason::NoActiveSession => "no_active_session",
        TitleGenerationFailureReason::SessionChanged => "session_changed",
        TitleGenerationFailureReason::NotWritable => "not_writable",
        TitleGenerationFailureReason::InstallFailed => "install_failed",
        TitleGenerationFailureReason::UserTitlePresent => "user_title_present",
    }
}

/// Formats environment, background-task, and MCP runtime facts.
#[must_use]
pub fn write_runtime_context_summary(context: &RuntimeContext<'_>) -> String {
    let mut out = String::from("\n## Runtime Context\n");
    writeln!(out, "TERM: {}", context.term.unwrap_or("(unset)")).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "TERM_PROGRAM: {}", context.term_program.unwrap_or("(unset)")).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "LANG: {}", context.lang.unwrap_or("(unset)")).expect(WRITE_CANNOT_FAIL);
    if context.background_tasks.is_empty() {
        out.push_str("background_tasks: none\n");
    } else {
        writeln!(out, "background_tasks ({}):", context.background_tasks.len()).expect(WRITE_CANNOT_FAIL);
        for task in &context.background_tasks {
            write!(
                out,
                "  - id={} state={} pid={} cwd={} command={} log={}",
                task.id,
                task.state,
                task.pid,
                write_masked_inline(task.cwd),
                write_masked_inline(task.command),
                write_masked_inline(task.log)
            )
            .expect(WRITE_CANNOT_FAIL);
            if let Some(url) = task.server_url {
                write!(out, " url={}", write_masked_inline(url)).expect(WRITE_CANNOT_FAIL);
            }
            out.push('\n');
        }
    }
    if context.mcp_discovering {
        out.push_str("mcp_servers: discovery in progress\n");
    } else if !context.mcp_loaded {
        out.push_str("mcp_servers: runtime not loaded\n");
    } else if context.mcp_servers.is_empty() {
        out.push_str("mcp_servers: none\n");
    } else {
        writeln!(out, "mcp_servers ({}):", context.mcp_servers.len()).expect(WRITE_CANNOT_FAIL);
        for server in &context.mcp_servers {
            writeln!(
                out,
                "  - {} state={} tools={} command={}",
                server.name,
                server.state,
                server.tool_count,
                write_masked_inline(server.command)
            )
            .expect(WRITE_CANNOT_FAIL);
            if let Some(error) = server.error {
                writeln!(out, "    error: {}", write_masked_inline(error)).expect(WRITE_CANNOT_FAIL);
            }
        }
    }
    out
}

/// Formats renderer internals and masked visible shadow-grid rows.
#[must_use]
pub fn write_renderer_state(state: &RendererState<'_>) -> String {
    let mut out = String::new();
    writeln!(out, "layout: {}", state.layout).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "cursor: {}", state.cursor).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "transcript: {}", state.transcript).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "projection: {}", state.projection).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "replaceable: {}", state.replaceable).expect(WRITE_CANNOT_FAIL);
    let Some(grid) = state.shadow_grid else {
        out.push_str("shadow_grid: unavailable\n");
        return out;
    };
    writeln!(out, "shadow_grid: {grid}").expect(WRITE_CANNOT_FAIL);
    out.push_str("shadow_grid_visible_rows:\n");
    if state.visible_rows.is_empty() {
        out.push_str("  (empty)\n");
    } else {
        for (row, text) in &state.visible_rows {
            writeln!(out, "  {row:03}: {}", write_masked_inline(text)).expect(WRITE_CANNOT_FAIL);
        }
    }
    out
}

/// Formats one network call without including request or response content.
#[must_use]
pub fn write_network_call_compact(call: &TracedNetworkCall) -> String {
    let mut out = String::new();
    write_trace_timestamp_utc(&mut out, call.started_at());
    write!(out, " model={}", call.model().text()).expect(WRITE_CANNOT_FAIL);
    if call.kind() != NetworkCallKind::Gateway {
        write!(out, " kind={}", network_kind_label(call.kind())).expect(WRITE_CANNOT_FAIL);
    }
    if let Some(subagent) = call.origin().subagent {
        write!(out, " source=subagent#{subagent}").expect(WRITE_CANNOT_FAIL);
    } else {
        out.push_str(" source=parent");
    }
    if let Some(failure) = call.failure() {
        write!(out, " err={}", failure.text()).expect(WRITE_CANNOT_FAIL);
    } else if let Some(status) = call.status() {
        write!(out, " status={status}").expect(WRITE_CANNOT_FAIL);
    }
    write!(
        out,
        " duration={}ms bytes={}",
        call.duration().as_millis(),
        call.response_bytes()
    )
    .expect(WRITE_CANNOT_FAIL);
    let tokens = call.tokens();
    if tokens.input.value() > 0 || tokens.output.value() > 0 {
        write!(out, " tokens={}->{}", tokens.input.value(), tokens.output.value()).expect(WRITE_CANNOT_FAIL);
    }
    if let Some(searches) = call.web_search_requests() {
        write!(out, " web_search_requests={searches}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(reason) = call.stop_reason() {
        write!(out, " stop_reason={}", reason.text()).expect(WRITE_CANNOT_FAIL);
    }
    // The conversation's own calls are the common case and say nothing extra.
    if let Some(purpose) = call.purpose()
        && purpose != ModelPurpose::Agent
    {
        write!(out, " purpose={}", purpose.label()).expect(WRITE_CANNOT_FAIL);
    }
    if call.is_retry() {
        write!(out, " attempt={}", call.attempt()).expect(WRITE_CANNOT_FAIL);
    }
    let origin = call.origin();
    if let Some(turn) = origin.turn {
        write!(out, " turn={turn}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(step) = origin.step {
        write!(out, " step={step}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(diagnostic) = call.diagnostics() {
        if let Some(schema) = &diagnostic.schema {
            write!(out, " gateway_schema=\"{}\"", schema.text()).expect(WRITE_CANNOT_FAIL);
        }
        write!(out, " request_shape=\"{}\"", diagnostic.request_shape.text()).expect(WRITE_CANNOT_FAIL);
    }
    out.push('\n');
    out
}

/// Summarizes the remembered network window and session-wide totals.
#[must_use]
pub fn write_network_calls_summary(diagnostics: &SessionDiagnostics) -> String {
    let calls = diagnostics.network_calls();
    if calls.is_empty() {
        return "\n## Network Calls\n(none recorded)\n".to_owned();
    }
    let errors = calls.iter().filter(|call| network_call_is_error(call)).count();
    let total_ms: u128 = calls.iter().map(|call| call.duration().as_millis()).sum();
    let min_ms = calls
        .iter()
        .map(|call| call.duration().as_millis())
        .min()
        .unwrap_or_default();
    let max_ms = calls
        .iter()
        .map(|call| call.duration().as_millis())
        .max()
        .unwrap_or_default();
    let mut out = format!(
        "\n## Network Calls\nlast={} ok={} errors={} avg={}ms min={}ms max={}ms\n",
        calls.len(),
        calls.len() - errors,
        errors,
        total_ms / calls.len() as u128,
        min_ms,
        max_ms
    );
    let lifetime = diagnostics.network_lifetime_stats();
    writeln!(
        out,
        "session: calls={} ok={} errors={} total_time={}s",
        lifetime.total_calls,
        lifetime.ok_calls,
        lifetime.error_calls,
        lifetime.total_duration.as_secs()
    )
    .expect(WRITE_CANNOT_FAIL);
    if lifetime.model_calls.requests() > 0 {
        out.push_str("model:");
        write_model_call_counts(&mut out, lifetime.model_calls);
        out.push('\n');
    }
    if lifetime.total_calls > calls.len() as u64 {
        write!(
            out,
            "coverage: window holds only the last {} of {} calls, oldest retained ",
            calls.len(),
            lifetime.total_calls
        )
        .expect(WRITE_CANNOT_FAIL);
        write_trace_timestamp_utc(&mut out, calls[0].started_at());
        out.push_str("; run with TROGONAI_AGENT_TRACE_LOG for a complete transport record\n");
    } else {
        out.push_str("coverage: complete (window holds every recorded call)\n");
    }

    let rollups = diagnostics.network_turn_rollups();
    if !rollups.is_empty() {
        if lifetime.evicted_turns > 0 {
            writeln!(
                out,
                "turns: most recent {} shown, {} older evicted",
                rollups.len(),
                lifetime.evicted_turns
            )
            .expect(WRITE_CANNOT_FAIL);
        } else {
            out.push_str("turns:\n");
        }
        for rollup in rollups {
            write!(
                out,
                "  turn {}: calls={} errors={} total_time={}s",
                rollup.turn,
                rollup.calls,
                rollup.error_calls,
                rollup.total_duration.as_secs()
            )
            .expect(WRITE_CANNOT_FAIL);
            if rollup.subagent_calls > 0 {
                write!(out, " subagent_calls={}", rollup.subagent_calls).expect(WRITE_CANNOT_FAIL);
            }
            if rollup.model_calls.requests() > 0 {
                write_model_call_counts(&mut out, rollup.model_calls);
            }
            if rollup.first_started_at > UNIX_EPOCH {
                out.push_str(" started ");
                write_trace_timestamp_utc(&mut out, rollup.first_started_at);
            }
            out.push('\n');
        }
    }
    for call in calls {
        out.push_str(&write_network_call_compact(call));
    }
    out
}

/// Writes how many model calls were made and how many requests they took.
///
/// A call is counted once however many times it was asked; `model_requests`
/// counts every ask. The two differ by the retries, which is the number a
/// comparison with another agent needs to see separately.
fn write_model_call_counts(out: &mut String, calls: ModelCallCounts) {
    write!(
        out,
        " model_calls={} model_requests={}",
        calls.total(),
        calls.requests()
    )
    .expect(WRITE_CANNOT_FAIL);
    for purpose in ModelPurpose::ALL {
        let count = calls.get(purpose);
        if count > 0 {
            write!(out, " {}={count}", purpose.label()).expect(WRITE_CANNOT_FAIL);
        }
    }
}

/// Formats one tool call without its potentially multi-line payloads.
#[must_use]
pub fn write_tool_call_compact(call: &TracedToolCall) -> String {
    let mut out = String::new();
    write_trace_timestamp_utc(&mut out, call.started_at());
    write!(
        out,
        " call_id={} name={} outcome={} duration={}ms",
        call.call_id(),
        call.name().text(),
        call.outcome().label(),
        call.duration().as_millis()
    )
    .expect(WRITE_CANNOT_FAIL);
    if let Some(subagent) = call.subagent() {
        write!(out, " source=subagent#{subagent}").expect(WRITE_CANNOT_FAIL);
    } else {
        out.push_str(" source=parent");
    }
    out.push('\n');
    out
}

/// Formats a complete diagnostic field with clipping and secret masking.
#[must_use]
pub fn write_tool_field_block(label: &str, body: &Capped) -> String {
    if body.is_empty() {
        return String::new();
    }
    let masked = mask_secrets(trim_ascii(body.text()));
    if masked.as_str().is_empty() {
        return String::new();
    }
    if !masked.as_str().contains('\n') {
        let mut out = format!("  {label}: {}", masked.as_str());
        if body.was_clipped() {
            write!(out, " ... ({} more bytes)", body.dropped_bytes()).expect(WRITE_CANNOT_FAIL);
        }
        out.push('\n');
        return out;
    }
    let mut out = format!("  {label}:\n");
    for line in masked.as_str().split('\n') {
        writeln!(out, "    {}", line.trim_end_matches([' ', '\t', '\r'])).expect(WRITE_CANNOT_FAIL);
    }
    if body.was_clipped() {
        writeln!(out, "    ... ({} more bytes)", body.dropped_bytes()).expect(WRITE_CANNOT_FAIL);
    }
    out
}

/// Formats only the first useful line of a successful tool result.
#[must_use]
pub fn write_tool_result_preview(result: &Capped) -> String {
    if result.is_empty() {
        return String::new();
    }
    let masked = mask_secrets(trim_ascii(result.text()));
    let preview = first_useful_preview_line(masked.as_str());
    if preview.is_empty() {
        return String::new();
    }
    let shown = trogonai_harness_text::prefix_by_bytes(preview, 180);
    let mut out = format!("  result_preview: {shown}");
    if shown.len() < preview.len() {
        out.push_str(" ...");
    }
    if result.total_bytes() > preview.len() {
        write!(out, " ({} bytes total)", result.total_bytes()).expect(WRITE_CANNOT_FAIL);
    }
    out.push('\n');
    out
}

/// Summarizes the remembered tool window and session-wide totals.
#[must_use]
pub fn write_tool_calls_summary(diagnostics: &SessionDiagnostics) -> String {
    let calls = diagnostics.tool_calls();
    if calls.is_empty() {
        return "\n## Tool Calls\n(none recorded)\n".to_owned();
    }
    let count = |outcome| calls.iter().filter(|call| call.outcome() == outcome).count();
    let succeeded = count(ToolCallOutcome::Succeeded);
    let rejected = count(ToolCallOutcome::Rejected);
    let command_failed = count(ToolCallOutcome::CommandFailed);
    let tool_failed = count(ToolCallOutcome::ToolFailed);
    let runtime_failed = count(ToolCallOutcome::RuntimeFailed);
    let total_ms: u128 = calls.iter().map(|call| call.duration().as_millis()).sum();
    let mut out = format!(
        "\n## Tool Calls\nlast={} succeeded={} rejected={} command_failed={} tool_failed={} runtime_failed={} total={}ms\n",
        calls.len(),
        succeeded,
        rejected,
        command_failed,
        tool_failed,
        runtime_failed,
        total_ms
    );
    let lifetime = diagnostics.tool_call_lifetime_stats();
    writeln!(
        out,
        "session: calls={} succeeded={} rejected={} command_failed={} tool_failed={} runtime_failed={} total_time={}s",
        lifetime.total_calls,
        lifetime.count_for(ToolCallOutcome::Succeeded),
        lifetime.count_for(ToolCallOutcome::Rejected),
        lifetime.count_for(ToolCallOutcome::CommandFailed),
        lifetime.count_for(ToolCallOutcome::ToolFailed),
        lifetime.count_for(ToolCallOutcome::RuntimeFailed),
        lifetime.total_duration.as_secs()
    )
    .expect(WRITE_CANNOT_FAIL);
    if lifetime.total_calls > calls.len() as u64 {
        writeln!(
            out,
            "coverage: window holds only the last {} of {} tool calls; full results persist in the session directory",
            calls.len(),
            lifetime.total_calls
        )
        .expect(WRITE_CANNOT_FAIL);
    } else {
        out.push_str("coverage: complete (window holds every recorded tool call)\n");
    }
    if succeeded != calls.len() {
        out.push_str("non-successes first:\n");
        for call in calls.iter().filter(|call| !call.succeeded()) {
            out.push_str(&write_tool_call_compact(call));
            append_tool_payloads(&mut out, call, false);
        }
    }
    out.push_str("recent successes (compact):\n");
    for call in calls.iter().filter(|call| call.succeeded()) {
        out.push_str(&write_tool_call_compact(call));
        append_tool_payloads(&mut out, call, true);
    }
    out
}

/// Formats session permission grants in approval order.
#[must_use]
pub fn write_permissions_summary(grants: &[SessionGrant]) -> String {
    if grants.is_empty() {
        return "\n## Permissions\npermission grants: none\n".to_owned();
    }
    let mut out = format!("\n## Permissions\npermission grants ({}):\n", grants.len());
    for grant in grants {
        writeln!(out, "  - {} :: {}", grant.permission, grant.pattern).expect(WRITE_CANNOT_FAIL);
    }
    out
}

/// Formats subagent status snapshots.
#[must_use]
pub fn write_subagents_summary(entries: &[SubagentState<'_>]) -> String {
    if entries.is_empty() {
        return "\n## Subagents\n(none)\n".to_owned();
    }
    let mut out = format!("\n## Subagents\ncount={}\n", entries.len());
    for entry in entries {
        write!(
            out,
            "[{}] {} status={} unread={}",
            entry.id,
            write_masked_inline(entry.label),
            entry.status,
            entry.unread
        )
        .expect(WRITE_CANNOT_FAIL);
        if entry.external_busy {
            out.push_str(" external_busy=true");
        }
        out.push('\n');
    }
    out
}

/// Returns the final interrupted history turn, if the final turn was one.
#[must_use]
pub fn last_interrupted_turn(items: &[HistoryTurn]) -> Option<&trogonai_harness_types::InterruptedHistoryTurn> {
    match items.last() {
        Some(HistoryTurn::Interrupted(turn)) => Some(turn),
        Some(HistoryTurn::CompactedSummary(_) | HistoryTurn::Assistant(_)) | None => None,
    }
}

/// Formats details held by the final interrupted turn.
#[must_use]
pub fn write_last_interrupted_detail(items: &[HistoryTurn]) -> String {
    let Some(turn) = last_interrupted_turn(items) else {
        return String::new();
    };
    let mut out = String::from("\n## Interrupted Turn\nlast turn was interrupted by user\n");
    if let Some(call) = &turn.tool_call {
        writeln!(out, "  in_flight_tool: {}", call.name).expect(WRITE_CANNOT_FAIL);
        if !call.arguments_json.is_empty() {
            out.push_str("  in_flight_args:\n    ");
            out.push_str(&interrupted_tool_arguments(&call.arguments_json));
            out.push('\n');
        }
    }
    if !turn.completed_tool_names.is_empty() {
        write!(out, "  completed_tools ({}):", turn.completed_tool_names.len()).expect(WRITE_CANNOT_FAIL);
        for name in &turn.completed_tool_names {
            write!(out, " {name}").expect(WRITE_CANNOT_FAIL);
        }
        out.push('\n');
    }
    out
}

/// Writes the UTC trace timestamp prefix.
pub fn write_trace_timestamp_utc(out: &mut String, at: SystemTime) {
    let Some(millis) = UnixMillis::from_system_time(at) else {
        out.push_str("[----------T--:--:--Z]");
        return;
    };
    write_trace_timestamp_ms(out, millis.as_millis());
}

/// Produces the bounded, sanitized tail of a low-level trace log.
#[must_use]
pub fn write_trace_log_tail(path: &Path, bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let offset = bytes.len().saturating_sub(TRACE_TAIL_BYTES);
    let tail = String::from_utf8_lossy(&bytes[offset..]);
    let lines: Vec<&str> = tail
        .split('\n')
        .map(|line| line.trim_end_matches([' ', '\t', '\r']))
        .filter(|line| !line.is_empty())
        .collect();
    let start = lines.len().saturating_sub(TRACE_MAX_LINES);
    let mut out = format!(
        "\n## Trace Tail\npath={} last_bytes={}\nonly obvious secrets masked\n",
        path.display(),
        bytes.len() - offset
    );
    if offset > 0 {
        out.push_str("... (older lines truncated)\n");
    }
    for line in &lines[start..] {
        out.push_str(&trace_line(line));
        out.push('\n');
    }
    out
}

/// Builds the complete Markdown diagnostic report from application snapshots.
#[must_use]
pub fn build_trace_report(
    generated_at: SystemTime,
    summary: &Summary<'_>,
    diagnostics: &SessionDiagnostics,
    sections: Sections<'_>,
) -> String {
    let mut out = String::from(
        "# trogonai trace\n\nPrivate diagnostic report. It may include prompts, file paths, command output, and file snippets.\n\n## Summary\n",
    );
    if let Some(millis) = UnixMillis::from_system_time(generated_at) {
        writeln!(out, "generated: {}", CivilDateTime::from_unix_millis(millis)).expect(WRITE_CANNOT_FAIL);
    }
    writeln!(out, "version: {} ({})", summary.version, summary.revision).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "platform: {}", summary.platform).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "build: {}", summary.build).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "model: {}", summary.model).expect(WRITE_CANNOT_FAIL);
    if summary.fast_mode {
        out.push_str("fast_mode: on\n");
    }
    writeln!(out, "permission_mode: {}", summary.permission_mode).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "sandbox: {}", summary.sandbox).expect(WRITE_CANNOT_FAIL);
    writeln!(out, "workspace: {}", summary.workspace).expect(WRITE_CANNOT_FAIL);
    append_named_section(&mut out, "Current State", sections.current_state);
    let mut problems = sections.problems.to_owned();
    let compaction_problems = write_compaction_failure_problems(diagnostics.compaction_events());
    if !compaction_problems.is_empty() {
        problems.push_str(&compaction_problems);
    }
    let catalog_problems = write_model_catalog_failure_problems(diagnostics.model_catalog_events());
    if !catalog_problems.is_empty() {
        problems.push_str(&catalog_problems);
    }
    if problems.is_empty() {
        problems.push_str("- no obvious errors captured in recent network, tool, compaction, subagent, or MCP state\n");
    }
    append_named_section(&mut out, "Problems", &problems);
    out.push_str(&write_last_shutdown_section(sections.last_shutdown));
    out.push_str(&write_compaction_summary(diagnostics.compaction_events()));
    out.push_str(&write_model_catalog_summary(
        sections.model_catalog_state,
        diagnostics.model_catalog_events(),
    ));
    append_named_section(&mut out, "Session Title", sections.session_title);
    out.push_str(&write_network_calls_summary(diagnostics));
    out.push_str(&write_tool_calls_summary(diagnostics));
    append_named_section(&mut out, "Subagents", sections.subagents);
    append_named_section(&mut out, "Permissions", sections.permissions);
    append_named_section(&mut out, "Runtime Context", sections.runtime_context);
    append_named_section(&mut out, "Renderer State", sections.renderer_state);
    out.push_str(&write_render_events_summary(diagnostics.render_events()));
    append_named_section(
        &mut out,
        "Transcript Timeline",
        if sections.transcript_timeline.is_empty() {
            "(empty)"
        } else {
            sections.transcript_timeline
        },
    );
    if let Some((path, bytes)) = sections.trace_log {
        out.push_str(&write_trace_log_tail(path, bytes));
    }
    out
}

/// Creates a private randomized Markdown report under `temporary_directory`.
///
/// # Errors
///
/// Returns the host's private-file error if all eight names are refused.
pub async fn write_trace_report_file(
    files: &dyn PrivateFiles,
    clock: &dyn Clock,
    entropy: &dyn Entropy,
    temporary_directory: &Path,
    contents: &str,
) -> Result<PathBuf, PrivateFileError> {
    let now = clock.now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let millis = i64::try_from(now).unwrap_or(i64::MAX);
    let timestamp = CivilDateTime::from_unix_millis(UnixMillis::new(millis));
    let stamp = timestamp.to_string().replace(['-', ':'], "");
    let mut last_error = PrivateFileError::Unsupported;
    for _ in 0..8 {
        let mut random = [0_u8; 6];
        entropy.fill(&mut random);
        let random = trogonai_harness_types::hex::encode(&random);
        let path = temporary_directory.join(format!(
            "trogonai-trace-{}-{random}.md",
            stamp.trim_end_matches('Z').replace('T', "-")
        ));
        match files.create_exclusive(&path, contents.as_bytes()).await {
            Ok(()) => return Ok(path),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn append_tool_payloads(out: &mut String, call: &TracedToolCall, preview: bool) {
    let TracedPayloads::Recorded { .. } = call.payloads() else {
        return;
    };
    if let Some(arguments) = call.payloads().arguments() {
        out.push_str(&write_tool_field_block("args", arguments));
    }
    if let Some(result) = call.payloads().result() {
        if preview {
            out.push_str(&write_tool_result_preview(result));
        } else {
            out.push_str(&write_tool_field_block("result", result));
        }
    }
}

/// One recorded interactive-shutdown stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShutdownStage {
    /// Stage name written to TROGONAI_AGENT_TRACE_LOG and last-shutdown.json.
    pub name: &'static str,
    /// Milliseconds since the previous stage.
    pub step_ms: i64,
    /// Milliseconds since shutdown started.
    pub total_ms: i64,
}

/// Encodes the final shutdown observation for persistence and later diagnostics.
#[must_use]
pub fn encode_last_shutdown_report(recorded_at_ms: i64, total_ms: i64, stages: &[ShutdownStage]) -> String {
    let stages: Vec<Value> = stages
        .iter()
        .take(LAST_SHUTDOWN_MAX_STAGES)
        .map(|stage| {
            let mut entry = Map::new();
            entry.insert("name".to_owned(), Value::from(stage.name));
            entry.insert("step_ms".to_owned(), Value::from(stage.step_ms));
            entry.insert("total_ms".to_owned(), Value::from(stage.total_ms));
            Value::Object(entry)
        })
        .collect();
    let mut report = Map::new();
    report.insert("version".to_owned(), Value::from(1));
    report.insert("recorded_at_ms".to_owned(), Value::from(recorded_at_ms));
    report.insert("total_ms".to_owned(), Value::from(total_ms));
    report.insert("stages".to_owned(), Value::Array(stages));
    Value::Object(report).to_string()
}

/// A previous exit's persisted shutdown report, as read back for `/trace`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedShutdownReport(String);

impl PersistedShutdownReport {
    /// What was read, or nothing when it ran past
    /// [`LAST_SHUTDOWN_REPORT_MAX_BYTES`]: a report that large was not written
    /// by a shutdown and is not worth rendering.
    #[must_use]
    pub fn from_read(bytes: &[u8]) -> Option<Self> {
        (bytes.len() <= LAST_SHUTDOWN_REPORT_MAX_BYTES).then(|| Self(String::from_utf8_lossy(bytes).into_owned()))
    }

    /// The report text, for [`write_last_shutdown_section`].
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Renders the Last Shutdown section from persisted JSON, or a missing/unreadable placeholder.
#[must_use]
pub fn write_last_shutdown_section(contents: Option<&str>) -> String {
    let mut out = String::from("\n## Last Shutdown\n");
    let Some(contents) = contents else {
        out.push_str("(none recorded)\n");
        return out;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(contents) else {
        out.push_str("(last shutdown report unreadable)\n");
        return out;
    };
    let Some(root) = parsed.as_object() else {
        out.push_str("(last shutdown report unreadable)\n");
        return out;
    };
    let total_ms = json_i64(root.get("total_ms")).unwrap_or(-1);
    write!(out, "total_ms={total_ms}").expect(WRITE_CANNOT_FAIL);
    if let Some(recorded_at_ms) = json_i64(root.get("recorded_at_ms"))
        && recorded_at_ms >= 0
    {
        write!(
            out,
            " recorded={}",
            CivilDateTime::from_unix_millis(UnixMillis::new(recorded_at_ms))
        )
        .expect(WRITE_CANNOT_FAIL);
    }
    out.push('\n');
    if let Some(stages) = root.get("stages").and_then(Value::as_array) {
        for stage in stages {
            let Some(stage) = stage.as_object() else {
                continue;
            };
            let name = stage.get("name").and_then(Value::as_str).unwrap_or("?");
            let step_ms = json_i64(stage.get("step_ms")).unwrap_or(-1);
            writeln!(out, "- {name} step_ms={step_ms}").expect(WRITE_CANNOT_FAIL);
        }
    }
    out
}

fn json_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_i64(),
        _ => None,
    }
}

fn append_named_section(out: &mut String, name: &str, body: &str) {
    write!(out, "\n## {name}\n").expect(WRITE_CANNOT_FAIL);
    out.push_str(body);
    if !body.ends_with('\n') {
        out.push('\n');
    }
}

const fn network_kind_label(kind: NetworkCallKind) -> &'static str {
    match kind {
        NetworkCallKind::Gateway => "gateway",
        NetworkCallKind::WebSearch => "web_search",
        NetworkCallKind::WebFetchTarget => "web_fetch_target",
    }
}

const fn bool_label(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn trim_ascii(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\r', '\n'])
}

#[cfg(test)]
#[path = "trace_report_tests.rs"]
mod tests;
