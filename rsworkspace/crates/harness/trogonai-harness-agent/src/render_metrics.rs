//! Bounded renderer breadcrumbs for the user-initiated `/trace` report.

use crate::constants::MAX_DETAIL_BYTES;
use crate::constants::RENDER_METRICS_RING_CAPACITY;
pub use crate::constants::RENDER_METRICS_RING_CAPACITY as RING_CAPACITY;

/// What kind of renderer step produced a breadcrumb.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A source rewrite rebuilt the view.
    SourceRewrite,
    /// A source was marked invalid.
    SourceInvalidated,
    /// History was projected into the view.
    HistoryProjection,
    /// A lifecycle transition fired.
    Transition,
    /// A frame was committed.
    Commit,
    /// The renderer was reset.
    Reset,
    /// A redraw was requested.
    Redraw,
    /// The terminal was resized.
    Resize,
}

impl Kind {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SourceRewrite => "source_rewrite",
            Self::SourceInvalidated => "source_invalidated",
            Self::HistoryProjection => "history_projection",
            Self::Transition => "transition",
            Self::Commit => "commit",
            Self::Reset => "reset",
            Self::Redraw => "redraw",
            Self::Resize => "resize",
        }
    }
}

/// One breadcrumb, as `/trace` remembers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    sequence: u64,
    timestamp_ms: i64,
    kind: Kind,
    detail: String,
    truncated: bool,
}

impl Event {
    /// Sequence number, counting from one for the first event ever recorded.
    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// When the event was recorded, in milliseconds.
    #[must_use]
    pub const fn timestamp_ms(&self) -> i64 {
        self.timestamp_ms
    }

    /// What kind of renderer step this was.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// The detail text, held to [`MAX_DETAIL_BYTES`].
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// Whether the detail was cut to fit the ceiling.
    #[must_use]
    pub const fn truncated(&self) -> bool {
        self.truncated
    }
}

/// The last [`RENDER_METRICS_RING_CAPACITY`] render events, oldest first.
#[derive(Debug, Default)]
pub struct RenderTrace {
    events: Vec<Event>,
    total: u64,
}

impl RenderTrace {
    /// An empty trace.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a breadcrumb, dropping the oldest once the ring is full.
    pub fn record(&mut self, kind: Kind, timestamp_ms: i64, detail: &str) {
        let (detail, truncated) = clip_detail(detail);
        self.total = self.total.saturating_add(1);
        if self.events.len() >= RENDER_METRICS_RING_CAPACITY {
            self.events.remove(0);
        }
        self.events.push(Event {
            sequence: self.total,
            timestamp_ms,
            kind,
            detail,
            truncated,
        });
    }

    /// Every event held, oldest first.
    #[must_use]
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// Copies the newest events that fit into `out`, oldest first among those.
    ///
    /// Returns how many were written.
    pub fn snapshot(&self, out: &mut [Event]) -> usize {
        let count = self.events.len().min(out.len());
        let start = self.events.len() - count;
        out[..count].clone_from_slice(&self.events[start..]);
        count
    }

    /// How many events are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether nothing has been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Forgets everything.
    pub fn clear(&mut self) {
        self.events.clear();
        self.total = 0;
    }
}

/// Where render breadcrumbs are written for `/trace`.
///
/// Shaped like [`crate::gateway_step::NetworkJournal`]: the seam a producer
/// holds without needing to know it is a [`crate::compaction_trace::SessionTraceJournal`]
/// underneath.
pub trait RenderJournal: Send + Sync {
    /// Records one render breadcrumb.
    fn record(&self, kind: Kind, timestamp_ms: i64, detail: &str);
}

fn clip_detail(detail: &str) -> (String, bool) {
    if detail.len() <= MAX_DETAIL_BYTES {
        return (detail.to_owned(), false);
    }
    (
        trogonai_harness_text::boundary::prefix_by_bytes(detail, MAX_DETAIL_BYTES).to_owned(),
        true,
    )
}

#[cfg(test)]
mod tests;
