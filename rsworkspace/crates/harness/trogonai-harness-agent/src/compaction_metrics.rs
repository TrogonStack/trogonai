//! Bounded context-compaction breadcrumbs for the user-initiated `/trace` report.

use crate::constants::MAX_NAME_BYTES;
pub use crate::constants::{MAX_DETAIL_BYTES, RING_CAPACITY};

/// One breadcrumb, as `/trace` remembers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    sequence: u64,
    timestamp_ms: i64,
    turn_id: u64,
    step_id: u64,
    subagent_id: u64,
    failed: bool,
    name: String,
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

    /// Turn id, or zero when no turn context was available.
    #[must_use]
    pub const fn turn_id(&self) -> u64 {
        self.turn_id
    }

    /// Step id, or zero when no step context was available.
    #[must_use]
    pub const fn step_id(&self) -> u64 {
        self.step_id
    }

    /// Subagent id, or zero when the work belonged to the parent.
    #[must_use]
    pub const fn subagent_id(&self) -> u64 {
        self.subagent_id
    }

    /// Whether the event represents a failure surfaced under Problems.
    #[must_use]
    pub const fn failed(&self) -> bool {
        self.failed
    }

    /// The event name, held to [`MAX_NAME_BYTES`].
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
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

/// The last [`RING_CAPACITY`] compaction events, oldest first.
#[derive(Debug, Default)]
pub struct CompactionTrace {
    events: Vec<Event>,
    total: u64,
}

impl CompactionTrace {
    /// An empty trace.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a breadcrumb, dropping the oldest once the ring is full.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        name: &str,
        turn_id: u64,
        step_id: u64,
        subagent_id: u64,
        failed: bool,
        timestamp_ms: i64,
        detail: &str,
    ) {
        let (name, _) = clip_name(name);
        let (detail, truncated) = clip_detail(detail);
        self.total = self.total.saturating_add(1);
        if self.events.len() >= RING_CAPACITY {
            self.events.remove(0);
        }
        self.events.push(Event {
            sequence: self.total,
            timestamp_ms,
            turn_id,
            step_id,
            subagent_id,
            failed,
            name,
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

fn clip_name(name: &str) -> (String, bool) {
    if name.len() <= MAX_NAME_BYTES {
        return (name.to_owned(), false);
    }
    (
        trogonai_harness_text::boundary::prefix_by_bytes(name, MAX_NAME_BYTES).to_owned(),
        true,
    )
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
