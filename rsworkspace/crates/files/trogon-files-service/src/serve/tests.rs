#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use super::{admit, drain};

struct Running {
    now: AtomicUsize,
    peak: AtomicUsize,
    finished: AtomicUsize,
}

impl Running {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
        })
    }

    async fn run_for(&self, period: Duration) {
        let running = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(running, Ordering::SeqCst);
        tokio::time::sleep(period).await;
        self.now.fetch_sub(1, Ordering::SeqCst);
        self.finished.fetch_add(1, Ordering::SeqCst);
    }
}

/// Flags its task's end, including an abort.
struct Dropped(Arc<AtomicBool>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn admission_runs_at_most_the_limit_at_once() {
    let running = Running::new();
    let handle = |_: u32| {
        let running = Arc::clone(&running);
        async move { running.run_for(Duration::from_millis(30)).await }
    };

    let handlers = admit(futures::stream::iter(0..10), 3, std::future::pending(), handle).await;
    drain(Duration::from_secs(5), handlers, async { Ok::<(), Infallible>(()) }).await;

    assert_eq!(running.peak.load(Ordering::SeqCst), 3);
    assert_eq!(running.finished.load(Ordering::SeqCst), 10);
}

#[tokio::test]
async fn shutdown_stops_intake_and_the_drain_answers_admitted_requests() {
    let running = Running::new();
    let handle = |_: u32| {
        let running = Arc::clone(&running);
        async move { running.run_for(Duration::from_millis(100)).await }
    };
    let flushed = Arc::new(AtomicBool::new(false));
    let flush = {
        let flushed = Arc::clone(&flushed);
        async move {
            flushed.store(true, Ordering::SeqCst);
            Ok::<(), Infallible>(())
        }
    };

    let handlers = admit(
        futures::stream::iter(0..),
        2,
        tokio::time::sleep(Duration::from_millis(20)),
        handle,
    )
    .await;
    let admitted = handlers.len();
    drain(Duration::from_secs(5), handlers, flush).await;

    assert_eq!(admitted, 2);
    assert_eq!(running.finished.load(Ordering::SeqCst), 2);
    assert!(flushed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn the_drain_abandons_requests_that_outlive_it() {
    let mut handlers = tokio::task::JoinSet::new();
    let finished = Arc::new(AtomicBool::new(false));
    let abandoned = Arc::new(AtomicBool::new(false));
    let quick = Arc::clone(&finished);
    handlers.spawn(async move { quick.store(true, Ordering::SeqCst) });
    let hanging = Dropped(Arc::clone(&abandoned));
    handlers.spawn(async move {
        let _hanging = hanging;
        std::future::pending::<()>().await;
    });

    let drained = tokio::time::timeout(
        Duration::from_secs(5),
        drain(Duration::from_millis(50), handlers, async { Ok::<(), Infallible>(()) }),
    )
    .await;
    tokio::task::yield_now().await;

    assert!(drained.is_ok(), "the drain outlived its period");
    assert!(finished.load(Ordering::SeqCst));
    assert!(abandoned.load(Ordering::SeqCst));
}
