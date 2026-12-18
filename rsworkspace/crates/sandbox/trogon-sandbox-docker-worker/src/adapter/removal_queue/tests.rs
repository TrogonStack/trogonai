use std::time::Duration;

use futures::future::join_all;
use tokio::time::Instant;

use super::*;
use crate::adapter::{CONTAINER_DISPOSAL_TIMEOUT, QUEUED_REMOVAL_ALLOWANCE};

/// Podman's measured serial removal time on a shared Linux bench box.
const SERIAL_REMOVAL: Duration = Duration::from_millis(850);

/// How many containers a burst tears down. The last is removed 20.4 s after
/// the burst, past the per-wait timeout.
const BURST: u32 = 24;

/// Starts a wait for each of [`BURST`] containers at once on an engine that
/// removes one every [`SERIAL_REMOVAL`]; the container of wait `n` is the
/// `removal_slot(n)`-th removed. Returns the waits that failed.
async fn serial_burst(removal_slot: impl Fn(u32) -> u32) -> Vec<String> {
    assert!(SERIAL_REMOVAL * BURST > CONTAINER_DISPOSAL_TIMEOUT);
    let queue = RemovalQueue::default();
    let burst = Instant::now();
    let waits = (0..BURST).map(|n| {
        let gone_at = burst + SERIAL_REMOVAL * (removal_slot(n) + 1);
        let queue = &queue;
        async move {
            queue
                .wait_until_absent(&format!("c{n}"), || std::future::ready(Ok(Instant::now() >= gone_at)))
                .await
        }
    });
    let failed = join_all(waits)
        .await
        .into_iter()
        .filter_map(|outcome| outcome.err().map(|error| error.to_string()))
        .collect();
    assert_eq!(queue.waiting.load(Ordering::SeqCst), 0);
    failed
}

#[tokio::test(start_paused = true)]
async fn a_burst_on_an_engine_that_removes_one_at_a_time_confirms_every_removal() {
    let failed = serial_burst(|n| n).await;
    assert!(failed.is_empty(), "{failed:#?}");
}

#[tokio::test(start_paused = true)]
async fn a_container_that_never_disappears_still_fails_at_its_limit() {
    let queue = RemovalQueue::default();
    let started = Instant::now();
    let outcome = queue.wait_until_absent("stuck", || std::future::ready(Ok(false))).await;
    assert!(
        outcome
            .as_ref()
            .is_err_and(|error| error.to_string().contains("absence is unconfirmed")),
        "{outcome:?}"
    );
    assert!(started.elapsed() >= CONTAINER_DISPOSAL_TIMEOUT);
    assert!(started.elapsed() < CONTAINER_DISPOSAL_TIMEOUT + QUEUED_REMOVAL_ALLOWANCE);
}

#[tokio::test(start_paused = true)]
async fn an_engine_that_removes_the_last_wait_first_still_confirms_every_removal() {
    // Podman does not remove in kill order: here the first wait to start is the last container gone.
    let failed = serial_burst(|n| BURST - 1 - n).await;
    assert!(failed.is_empty(), "{failed:#?}");
}

#[tokio::test(start_paused = true)]
async fn a_wait_keeps_the_allowance_for_removals_that_finished_before_it() {
    let queue = RemovalQueue::default();
    let started = Instant::now();
    let alongside = queue.enter();
    let lone = queue.wait_until_absent("lone", || {
        std::future::ready(Ok(
            Instant::now() >= started + CONTAINER_DISPOSAL_TIMEOUT + Duration::from_secs(1)
        ))
    });
    let finish_alongside = async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        drop(alongside);
    };
    let (outcome, ()) = tokio::join!(lone, finish_alongside);
    assert!(outcome.is_ok(), "{outcome:?}");
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_wait_leaves_the_queue() {
    let queue = RemovalQueue::default();
    let cancelled = tokio::time::timeout(
        Duration::from_secs(1),
        queue.wait_until_absent("cancelled", || std::future::ready(Ok(false))),
    )
    .await;
    assert!(cancelled.is_err());
    assert_eq!(queue.waiting.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn an_inspection_error_ends_the_wait() {
    let queue = RemovalQueue::default();
    let outcome = queue
        .wait_until_absent("broken", || std::future::ready(Err(anyhow::anyhow!("engine refused"))))
        .await;
    assert_eq!(
        outcome.map_err(|error| error.to_string()),
        Err("engine refused".to_owned())
    );
}
