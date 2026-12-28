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
