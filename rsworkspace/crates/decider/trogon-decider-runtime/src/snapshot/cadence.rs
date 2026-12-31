use std::num::NonZeroU64;

use super::{DecideSnapshot, SnapshotDecision, SnapshotPolicy};
use crate::Decider;

/// A reusable snapshot policy based on the number of replayed and appended events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotCadence {
    /// Read existing snapshots but never write or repair them.
    Never,
    /// Snapshot once at least this many events have been read or appended since the last snapshot.
    EveryEvents(NonZeroU64),
}

impl SnapshotCadence {
    /// Builds a cadence from a configured event count. Zero disables writes.
    pub const fn every_events(events: u64) -> Self {
        match NonZeroU64::new(events) {
            Some(events) => Self::EveryEvents(events),
            None => Self::Never,
        }
    }

    /// Returns the configured frequency, or `None` when this cadence never snapshots.
    pub const fn frequency(self) -> Option<NonZeroU64> {
        match self {
            Self::Never => None,
            Self::EveryEvents(frequency) => Some(frequency),
        }
    }

    /// Returns whether `events_since_snapshot` events are enough to make a snapshot due.
    pub const fn is_due(self, events_since_snapshot: u64) -> bool {
        match self {
            Self::Never => false,
            Self::EveryEvents(frequency) => events_since_snapshot >= frequency.get(),
        }
    }

    /// Enabled policies replace a discarded snapshot on the next successful append
    /// even when the event count is below the usual threshold.
    pub const fn should_write(self, events_since_snapshot: u64, repair: bool) -> bool {
        if self.frequency().is_none() {
            return false;
        }
        repair || self.is_due(events_since_snapshot)
    }
}

impl<C: Decider> SnapshotPolicy<C> for SnapshotCadence {
    fn decide_snapshot(&self, context: DecideSnapshot<'_, C>) -> SnapshotDecision {
        let count = context.replayed_event_count.saturating_add(context.events.len() as u64);
        if self.should_write(count, context.discarded_snapshot) {
            SnapshotDecision::Take
        } else {
            SnapshotDecision::Skip
        }
    }
}

#[cfg(test)]
mod tests;
