//! Bounded ordered concurrent scans over independent validated work reads.
//!
//! `futures::stream::StreamExt::buffered` keeps input order without spawning tasks.

use std::future::Future;

use futures::{Stream, StreamExt as _, stream};

/// Narrow in-flight bound for validated per-stream replays during team scans.
const WORK_SCAN_CONCURRENCY: usize = 8;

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
mod tests {
    use std::cell::Cell;

    use futures::{FutureExt as _, StreamExt as _, channel::oneshot};

    use super::{WORK_SCAN_CONCURRENCY, map_ordered_bounded};

    #[tokio::test]
    async fn slow_first_read_bounds_the_window_and_preserves_order_across_errors() {
        let started = Cell::new(0usize);
        let (release, blocked) = oneshot::channel::<()>();
        let mut first = Some(blocked);
        let total = WORK_SCAN_CONCURRENCY * 2;
        let mut reads = map_ordered_bounded(0..total, |index| {
            started.set(started.get() + 1);
            let gate = first.take();
            async move {
                if let Some(gate) = gate {
                    assert_eq!(gate.await, Ok(()));
                }
                if index == 1 { Err(index) } else { Ok(index) }
            }
        });

        // Later results are ready, but cannot pass the first or expand the window.
        assert!(reads.next().now_or_never().is_none());
        assert_eq!(started.get(), WORK_SCAN_CONCURRENCY);
        assert_eq!(release.send(()), Ok(()));
        assert_eq!(reads.next().await, Some(Ok(0)));
        assert_eq!(reads.next().await, Some(Err(1)));
        assert_eq!(reads.collect::<Vec<_>>().await, (2..total).map(Ok).collect::<Vec<_>>());
    }
}
