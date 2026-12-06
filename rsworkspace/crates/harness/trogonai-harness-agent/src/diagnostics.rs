//! What a session can say about itself when someone asks.
//!
//! Deliberately separate from the low-level event log, which is opt-in and
//! records everything. These are small bounded summaries that cost nothing to
//! keep and are always there to report.

use trogonai_harness_gateway::{NetworkLifetimeStats, NetworkTrace, NetworkTurnRollup, TracedNetworkCall};
use trogonai_harness_tooling::{ToolCallLifetimeStats, ToolCallTrace, TracedToolCall};

use crate::compaction_metrics::{self, CompactionTrace};
use crate::model_catalog_metrics::{self, ModelCatalogTrace};
use crate::render_metrics::{self, Kind as RenderKind, RenderTrace};

/// The bounded record of what a session has been doing.
#[derive(Debug, Default)]
pub struct SessionDiagnostics {
    network: NetworkTrace,
    tool_calls: ToolCallTrace,
    render: RenderTrace,
    compaction: CompactionTrace,
    model_catalog: ModelCatalogTrace,
}

impl SessionDiagnostics {
    /// A session that has done nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Remembers a network call.
    pub fn record_network_call(&mut self, call: TracedNetworkCall) {
        self.network.record(call);
    }

    /// Remembers a tool call.
    pub fn record_tool_call(&mut self, call: TracedToolCall) {
        self.tool_calls.record(call);
    }

    /// Remembers a renderer breadcrumb.
    pub fn record_render_event(&mut self, kind: RenderKind, timestamp_ms: i64, detail: &str) {
        self.render.record(kind, timestamp_ms, detail);
    }

    /// Remembers a compaction breadcrumb.
    pub fn record_compaction_event(&mut self, record: crate::compaction_trace::CompactionRecord<'_>) {
        self.compaction.record(
            record.name,
            record.turn_id,
            record.step_id,
            record.subagent_id,
            record.failed,
            record.timestamp_ms,
            record.detail,
        );
    }

    /// Remembers a model-catalog breadcrumb.
    pub fn record_model_catalog_event(
        &mut self,
        kind: model_catalog_metrics::Kind,
        failed: bool,
        timestamp_ms: i64,
        detail: &str,
    ) {
        self.model_catalog.record(kind, failed, timestamp_ms, detail);
    }

    /// The network calls, oldest first.
    #[must_use]
    pub fn network_calls(&self) -> &[TracedNetworkCall] {
        self.network.calls()
    }

    /// Session-wide network totals, including evicted calls.
    #[must_use]
    pub fn network_lifetime_stats(&self) -> NetworkLifetimeStats {
        self.network.lifetime_stats()
    }

    /// Retained per-turn network summaries, ascending by turn.
    #[must_use]
    pub fn network_turn_rollups(&self) -> Vec<NetworkTurnRollup> {
        self.network.turn_rollups()
    }

    /// The tool calls, oldest first.
    #[must_use]
    pub fn tool_calls(&self) -> &[TracedToolCall] {
        self.tool_calls.calls()
    }

    /// Session-wide tool totals, including evicted calls.
    #[must_use]
    pub fn tool_call_lifetime_stats(&self) -> ToolCallLifetimeStats {
        self.tool_calls.lifetime_stats()
    }

    /// The renderer breadcrumbs, oldest first.
    #[must_use]
    pub fn render_events(&self) -> &[render_metrics::Event] {
        self.render.events()
    }

    /// The compaction breadcrumbs, oldest first.
    #[must_use]
    pub fn compaction_events(&self) -> &[compaction_metrics::Event] {
        self.compaction.events()
    }

    /// The model-catalog breadcrumbs, oldest first.
    #[must_use]
    pub fn model_catalog_events(&self) -> &[model_catalog_metrics::Event] {
        self.model_catalog.events()
    }

    /// Whether nothing has been recorded at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.network.is_empty()
            && self.tool_calls.is_empty()
            && self.render.is_empty()
            && self.compaction.is_empty()
            && self.model_catalog.is_empty()
    }

    /// Forgets everything, as starting a new session does.
    pub fn clear(&mut self) {
        self.network.clear();
        self.tool_calls.clear();
        self.render.clear();
        self.compaction.clear();
        self.model_catalog.clear();
    }
}

#[cfg(test)]
mod tests;
