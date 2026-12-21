//! Compaction breadcrumbs for `/trace` and the opt-in debug-trace log.
//!
//! [`SessionTraceJournal`] is the one `/trace`-backing journal a session
//! owns, not a compaction-only type: it implements [`CompactionJournal`]
//! here, [`crate::tool_runtime::ToolCallJournal`],
//! [`crate::gateway_step::NetworkJournal`], and
//! [`crate::render_metrics::RenderJournal`] alongside it, and a call site
//! that already holds it for one recorder can hand the same handle to
//! another rather than inventing a second wrapper around the same mutex.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::{Clock, trace_event, trace_log};
use trogonai_harness_text::mask_secrets;

use crate::compaction_metrics;
use crate::diagnostics::SessionDiagnostics;
use crate::gateway_step::NetworkJournal;
use crate::render_metrics::{Kind as RenderKind, RenderJournal};
use crate::tool_runtime::ToolCallJournal;
use trogonai_harness_gateway::{CatalogEvent, ModelCatalogJournal, TracedNetworkCall};
use trogonai_harness_tooling::TracedToolCall;

use crate::constants::{LOG_EVENT_NAME, PROVIDER_DETAIL_PREVIEW_BYTES, TRACE_SCOPE};

/// One compaction breadcrumb about to be recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionRecord<'a> {
    /// Event name.
    pub name: &'a str,
    /// Turn id, or zero when absent.
    pub turn_id: u64,
    /// Step id, or zero when absent.
    pub step_id: u64,
    /// Subagent id, or zero when absent.
    pub subagent_id: u64,
    /// Whether the event is a failure.
    pub failed: bool,
    /// When the event was recorded, in milliseconds.
    pub timestamp_ms: i64,
    /// Detail text.
    pub detail: &'a str,
}

/// Where compaction breadcrumbs are written for `/trace`.
pub trait CompactionJournal: Send + Sync {
    /// Records one compaction breadcrumb.
    fn record_compaction(&self, record: CompactionRecord<'_>);
}

/// A session-owned journal backed by one [`SessionDiagnostics`] value.
///
/// This is the one journal a session hands to every recorder that writes
/// into that shared value, compaction breadcrumbs included but not
/// exclusive: [`ToolCallJournal`], [`crate::gateway_step::NetworkJournal`],
/// and [`crate::render_metrics::RenderJournal`] are implemented here too, so
/// a call site that already holds this journal
/// for one recorder can hand the same handle to
/// [`crate::tool_runtime::ToolMachine::journal`] or a network call site
/// rather than inventing a second wrapper around the same mutex.
pub struct SessionTraceJournal {
    diagnostics: std::sync::Mutex<SessionDiagnostics>,
}

impl SessionTraceJournal {
    /// Wraps one diagnostics value callers mutate elsewhere through the mutex.
    #[must_use]
    pub fn new(diagnostics: SessionDiagnostics) -> Arc<Self> {
        Arc::new(Self {
            diagnostics: std::sync::Mutex::new(diagnostics),
        })
    }

    /// Borrows the live diagnostics value.
    #[expect(
        clippy::expect_used,
        reason = "a poisoned lock means another thread already panicked mid-update"
    )]
    pub fn lock(&self) -> std::sync::MutexGuard<'_, SessionDiagnostics> {
        self.diagnostics.lock().expect("compaction journal lock")
    }
}

impl CompactionJournal for SessionTraceJournal {
    fn record_compaction(&self, record: CompactionRecord<'_>) {
        self.lock().record_compaction_event(record);
    }
}

impl ModelCatalogJournal for SessionTraceJournal {
    fn record_model_catalog(&self, event: CatalogEvent<'_>) {
        self.lock()
            .record_model_catalog_event(event.kind, event.failed, event.timestamp_ms, event.detail);
    }
}

impl ToolCallJournal for SessionTraceJournal {
    fn record(&self, call: TracedToolCall) {
        self.lock().record_tool_call(call);
    }
}

impl NetworkJournal for SessionTraceJournal {
    fn record(&self, call: TracedNetworkCall) {
        self.lock().record_network_call(call);
    }
}

impl RenderJournal for SessionTraceJournal {
    fn record(&self, kind: RenderKind, timestamp_ms: i64, detail: &str) {
        self.lock().record_render_event(kind, timestamp_ms, detail);
    }
}

fn trace_id(value: Option<NonZeroU64>) -> u64 {
    value.map_or(0, NonZeroU64::get)
}

fn timestamp_ms(clock: Option<&dyn Clock>) -> i64 {
    let Some(clock) = clock else {
        return 0;
    };
    i64::try_from(
        clock
            .now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}

fn record(
    journal: Option<&dyn CompactionJournal>,
    clock: Option<&dyn Clock>,
    name: &str,
    ctx: TraceContext,
    failed: bool,
    detail: &str,
) {
    if let Some(journal) = journal {
        journal.record_compaction(CompactionRecord {
            name,
            turn_id: trace_id(ctx.turn()),
            step_id: trace_id(ctx.step()),
            subagent_id: trace_id(ctx.subagent()),
            failed,
            timestamp_ms: timestamp_ms(clock),
            detail,
        });
    }
}

/// Records an informational compaction decision in the always-on ring and
/// forwards the same event to the opt-in debug-trace log unchanged.
pub fn trace_compaction_event(
    journal: Option<&dyn CompactionJournal>,
    tracer: &Tracer,
    clock: Option<&dyn Clock>,
    ctx: TraceContext,
    name: &str,
    detail: &str,
) {
    record(journal, clock, name, ctx, false, detail);
    trace_event!(tracer, TRACE_SCOPE, name, ctx, "{detail}");
}

/// Same as [`trace_compaction_event`] but marks the event as a failure so the
/// trace report can surface it under Problems.
pub fn trace_compaction_failure(
    journal: Option<&dyn CompactionJournal>,
    tracer: &Tracer,
    clock: Option<&dyn Clock>,
    ctx: TraceContext,
    name: &str,
    detail: &str,
) {
    record(journal, clock, name, ctx, true, detail);
    trace_event!(tracer, TRACE_SCOPE, name, ctx, "{detail}");
}

/// Records a free-form compaction note with no turn context and forwards it to
/// the debug-trace log unchanged.
pub fn trace_compaction_log(
    failed: bool,
    journal: Option<&dyn CompactionJournal>,
    tracer: &Tracer,
    clock: Option<&dyn Clock>,
    detail: &str,
) {
    record(journal, clock, LOG_EVENT_NAME, TraceContext::new(), failed, detail);
    trace_log!(tracer, TRACE_SCOPE, "{detail}");
}

/// Masks, previews, and neutralizes one provider error detail before it reaches
/// the compaction ring or the shareable `/trace` report.
#[must_use]
pub fn safe_provider_error_detail(detail: &str) -> String {
    let masked = mask_secrets(detail).into_string();
    preview_terminal_text(&masked, PROVIDER_DETAIL_PREVIEW_BYTES)
}

fn preview_terminal_text(text: &str, max_bytes: usize) -> String {
    let mut visible = String::new();
    for ch in text.chars() {
        if ch.is_control() && ch != '\t' {
            visible.push(' ');
            continue;
        }
        visible.push(ch);
    }
    if visible.len() <= max_bytes {
        return visible;
    }
    trogonai_harness_text::boundary::prefix_by_bytes(&visible, max_bytes).to_owned()
}

pub use compaction_metrics::Event as CompactionEvent;
pub use compaction_metrics::RING_CAPACITY as COMPACTION_TRACE_CAPACITY;

#[cfg(test)]
mod tests;
