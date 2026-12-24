use std::collections::HashMap;
use std::time::Duration;

use futures::future::join_all;
use futures::stream::{self, BoxStream};
use tokio::time::Instant;

use super::*;
use crate::adapter::{CONTAINER_DISPOSAL_TIMEOUT, REMOVAL_WAIT_CEILING};

/// A slow engine that removes one container every 3 s, more than three times
/// the serial removal time measured for rootless Podman on a shared Linux bench box.
const SERIAL_REMOVAL: Duration = Duration::from_secs(3);

/// How many containers a burst tears down. The last is removed 72 s after the
/// burst, far past the per-wait timeout.
const BURST: u32 = 24;

/// An engine that removes each container at a fixed time and reports each removal as an event.
struct Engine {
    gone_at: HashMap<String, Instant>,
}

impl Engine {
    /// An engine that removes `containers` one every [`SERIAL_REMOVAL`] from
    /// now, in the order given.
    fn serial<'a>(containers: impl IntoIterator<Item = &'a str>) -> Self {
        let start = Instant::now();
        let gone_at = (1..)
            .zip(containers)
            .map(|(slot, id)| (id.to_owned(), start + SERIAL_REMOVAL * slot))
            .collect();
        Self { gone_at }
    }

    /// Adds a container the engine never removes.
    fn with_stuck(mut self, id: &str) -> Self {
        self.gone_at
            .insert(id.to_owned(), Instant::now() + Duration::from_secs(86_400));
        self
    }

    fn absent(&self, id: &str) -> std::future::Ready<anyhow::Result<bool>> {
        std::future::ready(Ok(self.gone_at.get(id).is_none_or(|at| Instant::now() >= *at)))
    }

    /// The removal events from now on, one as each container goes.
    fn removals(&self) -> BoxStream<'static, anyhow::Result<EngineEvent>> {
        let now = Instant::now();
        let mut upcoming: Vec<(Instant, String)> = self
            .gone_at
            .iter()
            .filter(|(_, at)| **at > now)
            .map(|(id, at)| (*at, id.clone()))
            .collect();
        upcoming.sort();
        stream::iter(upcoming)
            .then(|(at, id)| async move {
                tokio::time::sleep_until(at).await;
                Ok(EngineEvent::Removed(Some(id)))
            })
            .boxed()
    }

    async fn wait(&self, queue: &RemovalQueue, id: &str) -> anyhow::Result<()> {
        queue
            .wait_until_absent(id, || self.absent(id), || self.removals())
            .await
    }
}

fn unconfirmed(outcome: &anyhow::Result<()>) -> bool {
    outcome
        .as_ref()
        .is_err_and(|error| error.to_string().contains("absence is unconfirmed"))
}

/// The message of a wait whose container never goes, on an engine that sends `events`.
async fn failure<S: Stream<Item = anyhow::Result<EngineEvent>>>(events: impl FnMut() -> S) -> String {
    let queue = RemovalQueue::default();
    let outcome = queue
        .wait_until_absent("stuck", || std::future::ready(Ok(false)), events)
        .await;
    outcome.err().map(|error| error.to_string()).unwrap_or_default()
}

/// Starts a wait for each of [`BURST`] containers at once on a [`SERIAL_REMOVAL`]
/// engine that removes them in `order`. Returns the waits that failed.
async fn serial_burst(order: impl Fn(u32) -> u32) -> Vec<String> {
    assert!(SERIAL_REMOVAL * BURST > CONTAINER_DISPOSAL_TIMEOUT * 4);
    let ids: Vec<String> = (0..BURST).map(|n| format!("c{}", order(n))).collect();
    let engine = Engine::serial(ids.iter().map(String::as_str));
    let queue = RemovalQueue::default();
    let waits = (0..BURST).map(|n| {
        let (engine, queue) = (&engine, &queue);
        async move { engine.wait(queue, &format!("c{n}")).await }
    });
    let failed = join_all(waits)
        .await
        .into_iter()
        .filter_map(|outcome| outcome.err().map(|error| error.to_string()))
        .collect();
    assert!(queue.watching.try_lock().is_ok());
    failed
}

#[tokio::test(start_paused = true)]
async fn a_burst_on_a_slow_engine_that_removes_one_at_a_time_confirms_every_removal() {
    let failed = serial_burst(|n| n).await;
    assert!(failed.is_empty(), "{failed:#?}");
}

#[tokio::test(start_paused = true)]
async fn an_engine_that_removes_the_last_wait_first_still_confirms_every_removal() {
    // Podman does not remove in kill order: here the first wait to start is the last container gone.
    let failed = serial_burst(|n| BURST - 1 - n).await;
    assert!(failed.is_empty(), "{failed:#?}");
}

#[tokio::test(start_paused = true)]
async fn a_wait_queued_behind_other_processes_removals_confirms_its_own() {
    // Twelve removals this worker never waits on are ahead of its own: 39 s of steady progress.
    let others: Vec<String> = (0..12).map(|n| format!("other-{n}")).collect();
    let engine = Engine::serial(others.iter().map(String::as_str).chain(["mine"]));
    let queue = RemovalQueue::default();
    let started = Instant::now();
    let outcome = engine.wait(&queue, "mine").await;
    assert!(outcome.is_ok(), "{outcome:?}");
    assert!(started.elapsed() > CONTAINER_DISPOSAL_TIMEOUT * 2);
}

#[tokio::test(start_paused = true)]
async fn a_container_that_never_disappears_fails_once_the_engine_stops_making_progress() {
    let engine = Engine::serial(["other", "another"]).with_stuck("stuck");
    let queue = RemovalQueue::default();
    let started = Instant::now();
    let outcome = engine.wait(&queue, "stuck").await;
    assert!(unconfirmed(&outcome), "{outcome:?}");
    // The last progress was the second removal, at 6 s.
    let idle_after = SERIAL_REMOVAL * 2 + CONTAINER_DISPOSAL_TIMEOUT;
    assert!(started.elapsed() >= idle_after, "{:?}", started.elapsed());
    assert!(
        started.elapsed() < idle_after + Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn an_idle_engine_fails_a_stuck_wait_at_the_per_wait_timeout() {
    let queue = RemovalQueue::default();
    let started = Instant::now();
    let outcome = queue
        .wait_until_absent("stuck", || std::future::ready(Ok(false)), stream::empty)
        .await;
    assert!(unconfirmed(&outcome), "{outcome:?}");
    assert!(started.elapsed() >= CONTAINER_DISPOSAL_TIMEOUT);
    assert!(started.elapsed() < CONTAINER_DISPOSAL_TIMEOUT + Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn a_stuck_container_on_an_engine_that_keeps_removing_others_fails_at_the_ceiling() {
    let others: Vec<String> = (0..REMOVAL_WAIT_CEILING.as_secs())
        .map(|n| format!("other-{n}"))
        .collect();
    let engine = Engine::serial(others.iter().map(String::as_str)).with_stuck("stuck");
    let queue = RemovalQueue::default();
    let started = Instant::now();
    let outcome = engine.wait(&queue, "stuck").await;
    assert!(unconfirmed(&outcome), "{outcome:?}");
    let message = outcome.err().map(|error| error.to_string()).unwrap_or_default();
    assert!(
        message.contains("the engine was still removing other containers"),
        "{message}"
    );
    assert!(started.elapsed() >= REMOVAL_WAIT_CEILING);
    assert!(started.elapsed() < REMOVAL_WAIT_CEILING + Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn removals_before_a_wait_are_not_progress_for_it() {
    let engine = Engine::serial(["first", "other"]).with_stuck("stuck");
    let queue = RemovalQueue::default();
    let first = engine.wait(&queue, "first").await;
    assert!(first.is_ok(), "{first:?}");
    // "other" goes while no wait runs; a later wait must not count it.
    tokio::time::sleep(SERIAL_REMOVAL * 2).await;
    let started = Instant::now();
    let outcome = engine.wait(&queue, "stuck").await;
    assert!(unconfirmed(&outcome), "{outcome:?}");
    assert!(started.elapsed() < CONTAINER_DISPOSAL_TIMEOUT + Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn a_failed_event_stream_is_not_progress() {
    let queue = RemovalQueue::default();
    let started = Instant::now();
    let outcome = queue
        .wait_until_absent(
            "stuck",
            || std::future::ready(Ok(false)),
            || {
                stream::iter([
                    Err(anyhow::anyhow!("events refused")),
                    Ok(EngineEvent::Removed(Some("other".to_owned()))),
                ])
            },
        )
        .await;
    assert!(unconfirmed(&outcome), "{outcome:?}");
    assert!(started.elapsed() < CONTAINER_DISPOSAL_TIMEOUT + Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_watcher_lets_the_next_wait_watch() {
    let queue = RemovalQueue::default();
    let cancelled = tokio::time::timeout(
        Duration::from_secs(1),
        queue.wait_until_absent("cancelled", || std::future::ready(Ok(false)), stream::pending),
    )
    .await;
    assert!(cancelled.is_err());
    assert!(queue.watching.try_lock().is_ok());
    // "mine" goes at 21 s, so the wait needs the events of the six removals before it.
    let others: Vec<String> = (0..6).map(|n| format!("other-{n}")).collect();
    let engine = Engine::serial(others.iter().map(String::as_str).chain(["mine"]));
    let outcome = engine.wait(&queue, "mine").await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

#[tokio::test(start_paused = true)]
async fn an_inspection_error_ends_the_wait() {
    let queue = RemovalQueue::default();
    let outcome = queue
        .wait_until_absent(
            "broken",
            || std::future::ready(Err(anyhow::anyhow!("engine refused"))),
            stream::empty,
        )
        .await;
    assert_eq!(
        outcome.map_err(|error| error.to_string()),
        Err("engine refused".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_wait_says_the_engine_was_busy_but_removed_nothing() {
    let message = failure(|| {
        stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Some((Ok(EngineEvent::Other), ()))
        })
    })
    .await;
    assert!(
        message.contains("the engine removed no container for 15.0s while its other events kept arriving"),
        "{message}"
    );
    assert!(
        message.contains("the last inspection still found the container"),
        "{message}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_wait_says_the_engine_sent_nothing() {
    let message = failure(stream::pending).await;
    assert!(
        message.contains("the engine sent no event at all for 15.0s"),
        "{message}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_wait_says_its_events_were_not_followed() {
    // The first subscription breaks after 9 s and the next one, a second later, stays open.
    let mut first = true;
    let message = failure(|| {
        let breaks = std::mem::take(&mut first);
        stream::once(async move {
            if !breaks {
                std::future::pending::<()>().await;
            }
            tokio::time::sleep(Duration::from_secs(9)).await;
            Err(anyhow::anyhow!("connection reset"))
        })
    })
    .await;
    assert!(
        message.contains("followed only for the last 5.0s, so earlier removals may have been missed"),
        "{message}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_short_wait_with_refused_events_does_not_blame_the_engine() {
    let budget = Instant::now() + Duration::from_millis(1500);
    let refused = || stream::iter([Err(anyhow::anyhow!("events refused"))]);
    let message = disposal_deadline::DEADLINE.scope(budget, failure(refused)).await;
    assert!(
        message.contains("the engine's events were not being followed"),
        "{message}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_takes_over_the_events_counts_them_as_followed() {
    let queue = RemovalQueue::default();
    // The first wait reads the events and is dropped after 9 s; the second then reads them.
    let first = tokio::time::timeout(
        Duration::from_secs(9),
        queue.wait_until_absent("first", || std::future::ready(Ok(false)), stream::pending),
    );
    let second = queue.wait_until_absent("second", || std::future::ready(Ok(false)), stream::pending);
    let (first, second) = futures::future::join(first, second).await;
    assert!(first.is_err(), "{first:?}");
    let message = second.err().map(|error| error.to_string()).unwrap_or_default();
    assert!(
        message.contains("the engine sent no event at all for 15.0s"),
        "{message}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_wait_says_its_inspection_was_never_answered() {
    let queue = RemovalQueue::default();
    let outcome = queue
        .wait_until_absent("stuck", std::future::pending, stream::pending)
        .await;
    let message = outcome.err().map(|error| error.to_string()).unwrap_or_default();
    assert!(
        message.contains("the last inspection got no answer for 15.0s"),
        "{message}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_removal_event_for_the_exact_id_confirms_while_inspection_hangs() {
    let queue = RemovalQueue::default();
    let started = Instant::now();
    let events = || {
        stream::once(async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(EngineEvent::Removed(Some("c1".to_owned())))
        })
        .chain(stream::pending())
    };
    let outcome = queue.wait_until_absent("c1", std::future::pending, events).await;
    assert!(outcome.is_ok(), "{outcome:?}");
    assert!(started.elapsed() >= Duration::from_secs(2), "{:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

#[tokio::test(start_paused = true)]
async fn removal_events_for_other_or_inexact_ids_do_not_confirm() {
    let target = "a".repeat(64);
    for unrelated in [Some("b".repeat(64)), Some(target[..12].to_owned()), None] {
        let queue = RemovalQueue::default();
        let started = Instant::now();
        let events = move || {
            let unrelated = unrelated.clone();
            stream::once(async move {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Ok(EngineEvent::Removed(unrelated))
            })
            .chain(stream::pending())
        };
        let outcome = queue.wait_until_absent(&target, std::future::pending, events).await;
        assert!(unconfirmed(&outcome), "{outcome:?}");
        // The unrelated removal counted only as engine progress, so the idle deadline moved to 2 s + 15 s.
        assert!(started.elapsed() >= Duration::from_secs(17), "{:?}", started.elapsed());
        assert!(started.elapsed() < Duration::from_secs(18), "{:?}", started.elapsed());
    }
}

#[tokio::test(start_paused = true)]
async fn one_event_reader_confirms_simultaneous_waiters_for_their_exact_ids() {
    let queue = RemovalQueue::default();
    let start = Instant::now();
    let events_at = [
        (start + Duration::from_secs(2), "second"),
        (start + Duration::from_secs(3), "first"),
    ];
    let subscriptions = std::sync::atomic::AtomicUsize::new(0);
    let events = || {
        subscriptions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let now = Instant::now();
        let upcoming: Vec<(Instant, &'static str)> = events_at.iter().copied().filter(|(at, _)| *at > now).collect();
        stream::iter(upcoming)
            .then(|(at, id)| async move {
                tokio::time::sleep_until(at).await;
                Ok(EngineEvent::Removed(Some(id.to_owned())))
            })
            .chain(stream::pending())
    };
    let first = queue.wait_until_absent("first", std::future::pending, events);
    let second = queue.wait_until_absent("second", std::future::pending, events);
    let (first, second) = futures::future::join(first, second).await;
    assert!(first.is_ok(), "{first:?}");
    assert!(second.is_ok(), "{second:?}");
    assert!(start.elapsed() >= Duration::from_secs(3), "{:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    // The first wait held the only reader while the second wait, which never read events, was confirmed.
    assert_eq!(subscriptions.load(std::sync::atomic::Ordering::SeqCst), 1);
}
