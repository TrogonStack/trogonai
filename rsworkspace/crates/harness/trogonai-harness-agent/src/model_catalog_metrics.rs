//! Bounded model-catalog breadcrumbs for the user-initiated `/trace` report.
//!
//! The trace is session-owned rather than process-global, matching the other
//! Rust diagnostics rings. Details contain model slugs, outcomes, and internal
//! counters only; callers must not record credentials or prompts.

pub use trogonai_harness_gateway::CatalogEventKind as Kind;

use crate::constants::MODEL_CATALOG_METRICS_MAX_DETAIL_BYTES;
use crate::constants::MODEL_CATALOG_METRICS_RING_CAPACITY;
pub use crate::constants::MODEL_CATALOG_METRICS_RING_CAPACITY as RING_CAPACITY;

/// One always-on catalog breadcrumb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    sequence: u64,
    timestamp_ms: i64,
    failed: bool,
    kind: Kind,
    detail: String,
    truncated: bool,
}

impl Event {
    /// Monotonic record number, starting at one.
    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Event timestamp in milliseconds.
    #[must_use]
    pub const fn timestamp_ms(&self) -> i64 {
        self.timestamp_ms
    }

    /// Whether the operation failed.
    #[must_use]
    pub const fn failed(&self) -> bool {
        self.failed
    }

    /// Catalog operation that produced the event.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// Bounded diagnostic detail.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// Whether the original detail exceeded the storage ceiling.
    #[must_use]
    pub const fn truncated(&self) -> bool {
        self.truncated
    }
}

/// The newest catalog breadcrumbs, oldest first.
#[derive(Debug, Default)]
pub struct ModelCatalogTrace {
    events: Vec<Event>,
    total: u64,
}

impl ModelCatalogTrace {
    /// Creates an empty trace.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an event, collapsing a consecutive identical event.
    pub fn record(&mut self, kind: Kind, failed: bool, timestamp_ms: i64, detail: &str) {
        let (detail, truncated) = clip_detail(detail);
        if self
            .events
            .last()
            .is_some_and(|last| last.kind == kind && last.failed == failed && last.detail == detail)
        {
            return;
        }
        self.total = self.total.saturating_add(1);
        if self.events.len() == MODEL_CATALOG_METRICS_RING_CAPACITY {
            self.events.remove(0);
        }
        self.events.push(Event {
            sequence: self.total,
            timestamp_ms,
            failed,
            kind,
            detail,
            truncated,
        });
    }

    /// Events currently retained, oldest first.
    #[must_use]
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// Whether no catalog breadcrumb is retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Forgets every retained breadcrumb and resets sequence numbering.
    pub fn clear(&mut self) {
        self.events.clear();
        self.total = 0;
    }
}

fn clip_detail(detail: &str) -> (String, bool) {
    if detail.len() <= MODEL_CATALOG_METRICS_MAX_DETAIL_BYTES {
        return (detail.to_owned(), false);
    }
    (
        trogonai_harness_text::boundary::prefix_by_bytes(detail, MODEL_CATALOG_METRICS_MAX_DETAIL_BYTES).to_owned(),
        true,
    )
}

#[cfg(test)]
mod tests;
