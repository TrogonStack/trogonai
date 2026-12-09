//! Bounded read of the queue events one process manager pass visits.

use std::time::Duration;

use anyhow::Result;
use futures_util::{Stream, StreamExt};

/// One queue event seen by a scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ScanEntry {
    pub(super) subject: String,
    pub(super) sequence: u64,
    /// Events still pending on the consumer after this one.
    pub(super) pending: u64,
}

/// Collects at most `limit` events. Stops early when the consumer reports
/// nothing pending, ends, or stays idle for `idle`, so events removed after
/// the pending count was taken cannot stall the pass.
pub(super) async fn collect<S>(events: S, limit: u64, idle: Duration) -> Result<Vec<ScanEntry>>
where
    S: Stream<Item = Result<ScanEntry>>,
{
    let mut events = std::pin::pin!(events);
    let mut seen = Vec::new();
    for _ in 0..limit {
        let Ok(Some(entry)) = tokio::time::timeout(idle, events.next()).await else {
            break;
        };
        let entry = entry?;
        let last = entry.pending == 0;
        seen.push(entry);
        if last {
            break;
        }
    }
    Ok(seen)
}

#[cfg(test)]
mod tests;
