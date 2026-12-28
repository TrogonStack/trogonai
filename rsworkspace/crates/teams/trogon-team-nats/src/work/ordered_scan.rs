//! Bounded ordered concurrent scans over independent validated work reads.
//!
//! `futures::stream::StreamExt::buffered` keeps input order without spawning tasks.

use std::future::Future;

use futures::{Stream, StreamExt as _, stream};

use super::constants::WORK_SCAN_CONCURRENCY;

/// Map `items` through `f` with at most eight futures polling at once.
///
/// Outputs arrive in the same order as `items`. Dropping the stream drops any
/// futures that were started but not yet yielded.
pub(super) fn map_ordered_bounded<I, F, Fut>(items: I, f: F) -> impl Stream<Item = Fut::Output>
where
    I: IntoIterator,
    F: FnMut(I::Item) -> Fut,
    Fut: Future,
{
    stream::iter(items).map(f).buffered(WORK_SCAN_CONCURRENCY)
}

#[cfg(test)]
mod tests;
