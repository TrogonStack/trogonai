//! The removals this worker is waiting on, and when the engine last finished
//! removing a container.
//!
//! Rootless Podman removes containers one at a time and in no fixed order, so
//! a wait whose container is late in the engine's queue can run long although
//! the engine keeps working. The queue may hold removals of other workers or
//! processes on the same engine too. A wait therefore fails only once
//! [`CONTAINER_DISPOSAL_TIMEOUT`] passes with no progress: none of this
//! worker's removals confirmed, and no container removal reported on the
//! engine's event stream. [`REMOVAL_WAIT_CEILING`] bounds a wait whose own
//! container is stuck on an engine that keeps removing others. Inside a
//! targeted cleanup the shared cleanup budget stays the limit (see
//! [`disposal_deadline::removal_deadline`]).
//!
//! Progress comes from the event stream, not from listing containers: under
//! load, rootless Podman took longer to list every container than the whole
//! per-wait timeout, while its removal events kept arriving within a second.
//!
//! A removal event for the exact full container ID also confirms that wait
//! (#3632). The engines emit it after removing the container from their state
//! and releasing its name: Docker's `daemon/delete.go` logs `destroy` after the
//! container is stopped, its layer and root directory are released and its
//! names are released; Podman's `libpod/runtime_ctr.go` logs `remove` after
//! network, runtime and storage cleanup, removal from state and lock release
//! (checked in 5.8.11 and 4.9.3). Podman emits it before removing anonymous
//! volumes, as it answers an inspect-by-ID miss, and reports cleanup errors
//! without suppressing the event. Sequential probes on rootless Podman 4.9.3
//! and Docker 29.10.1 saw inspect-by-ID, inspect-by-name, name reuse, process
//! exit and host port release already true when each event arrived, but those
//! probes alone do not prove the order; the source does. The one reader shares
//! those confirmations with every simultaneous waiter. Other containers'
//! removal events still count only as progress, an event without an ID
//! confirms nothing, and inspection stays the fallback when events are missed.
//!
//! A wait that gives up says what it saw, because the fix differs (#3552): an
//! engine that stopped removing containers, or events this worker did not
//! follow. Both happen on a busy engine. Rootless Podman was measured sending
//! no event at all for 7.5 s, and answering an inspection 7 s after it had
//! reported that container removed.
//!
//! [`CONTAINER_DISPOSAL_TIMEOUT`]: super::CONTAINER_DISPOSAL_TIMEOUT
//! [`REMOVAL_WAIT_CEILING`]: super::REMOVAL_WAIT_CEILING

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::{Stream, StreamExt};
use tokio::sync::Notify;
use tokio::time::Instant;

use super::{CONTAINER_DISPOSAL_TIMEOUT, ENGINE_EVENTS_HANDOVER, ENGINE_EVENTS_RETRY, STOP_POLL, disposal_deadline};

/// What the engine's event stream reported about one container.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum EngineEvent {
    /// The engine removed a container, with its exact full ID when the event carried one. Without an ID it still
    /// shows progress, but confirms no wait.
    Removed(Option<String>),
    /// Anything else. Not progress, but it shows the engine is alive and its events arrive.
    Other,
}

/// The waits on one container ID, sharing the notification that its removal event arrived.
#[derive(Debug)]
struct Waiters {
    count: usize,
    notify: Arc<Notify>,
}

/// What this worker last saw of the engine.
#[derive(Debug, Default)]
struct Seen {
    /// When a removal was last seen to finish.
    progressed: Option<Instant>,
    /// When the last event of any kind arrived.
    heard: Option<Instant>,
    /// Since when the events have been followed. Handing them from one wait to
    /// the next keeps it; a broken stream clears it.
    followed_since: Option<Instant>,
    /// When a wait last stopped following them.
    left: Option<Instant>,
    /// Containers a wait is waiting on, with the number of waits on each.
    waiting: HashMap<String, Waiters>,
    /// Exact full IDs reported removed while a wait was waiting on them.
    removed: HashSet<String>,
}

#[derive(Debug, Default)]
pub(super) struct RemovalQueue {
    seen: Mutex<Seen>,
    /// Held by the one wait reading the engine's removal events for all of
    /// them; dropping it, even by cancellation, lets another wait read them.
    watching: tokio::sync::Mutex<()>,
}

impl RemovalQueue {
    /// Polls `absent` until it reports `container_id` gone, for as long as the
    /// engine keeps removing containers. `events` subscribes to the engine's
    /// container events, from now on.
    pub(super) async fn wait_until_absent<F, Fut, R, S>(
        &self,
        container_id: &str,
        mut absent: F,
        mut events: R,
    ) -> anyhow::Result<()>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = anyhow::Result<bool>>,
        R: FnMut() -> S,
        S: Stream<Item = anyhow::Result<EngineEvent>>,
    {
        let started = Instant::now();
        let waiting = Waiting::new(&self.seen, container_id);
        let confirm = async {
            let mut unanswered = None;
            loop {
                if self.confirmed(container_id) {
                    self.progress();
                    return Ok(());
                }
                let progressed = locked(&self.seen).progressed;
                let deadline = disposal_deadline::removal_deadline(started, progressed);
                // A spent deadline starts no new inspection; one in flight is cut off at the deadline, which drops
                // its request, so the wait stays inside the cleanup budget.
                if Instant::now() >= deadline {
                    anyhow::bail!(
                        "container {container_id} cleanup was accepted, but exact resource absence is unconfirmed after \
                         {:.1?}: {}; {}",
                        started.elapsed(),
                        locked(&self.seen).describe(started),
                        unanswered.map_or_else(
                            || "the last inspection still found the container".to_owned(),
                            |took: Duration| format!("the last inspection got no answer for {took:.1?}"),
                        ),
                    );
                }
                let asked = Instant::now();
                let notified = waiting.notify.notified();
                tokio::pin!(notified);
                // Register before the last check, so an event between the check and the wait still wakes it.
                notified.as_mut().enable();
                if self.confirmed(container_id) {
                    self.progress();
                    return Ok(());
                }
                let outcome = tokio::select! {
                    biased;
                    _ = &mut notified => continue,
                    outcome = tokio::time::timeout_at(deadline, absent()) => outcome,
                };
                match outcome {
                    Ok(Ok(true)) => {
                        self.progress();
                        return Ok(());
                    }
                    Ok(Ok(false)) => unanswered = None,
                    Err(_) => unanswered = Some(asked.elapsed()),
                    Ok(Err(error)) => return Err(error),
                }
                tokio::select! {
                    biased;
                    _ = &mut notified => {}
                    _ = tokio::time::sleep(STOP_POLL) => {}
                }
            }
        };
        // One wait at a time reads the events; when it ends, another takes over.
        let watch = async {
            loop {
                if let Ok(_watcher) = self.watching.try_lock() {
                    let _following = Following::start(&self.seen);
                    let mut events = std::pin::pin!(events());
                    while let Some(Ok(event)) = events.next().await {
                        match event {
                            EngineEvent::Removed(id) => self.record_removal(id),
                            EngineEvent::Other => locked(&self.seen).heard = Some(Instant::now()),
                        }
                    }
                    locked(&self.seen).followed_since = None;
                }
                tokio::time::sleep(ENGINE_EVENTS_RETRY).await;
            }
        };
        tokio::select! {
            outcome = confirm => outcome,
            _ = watch => unreachable!("the engine watch never ends"),
        }
    }

    fn confirmed(&self, container_id: &str) -> bool {
        locked(&self.seen).removed.contains(container_id)
    }

    fn progress(&self) {
        locked(&self.seen).progressed = Some(Instant::now());
    }

    /// Records a container removal: any removal shows progress, and one matching a waiting container's exact full ID
    /// confirms that container's wait and wakes only its waiters.
    fn record_removal(&self, id: Option<String>) {
        let mut seen = locked(&self.seen);
        seen.progressed = Some(Instant::now());
        let Some(id) = id else { return };
        let Some(waiters) = seen.waiting.get(&id) else {
            return;
        };
        let notify = Arc::clone(&waiters.notify);
        seen.removed.insert(id);
        drop(seen);
        notify.notify_waiters();
    }
}

/// Registers a wait on its container ID for as long as it runs, even if cancelled.
struct Waiting<'a> {
    seen: &'a Mutex<Seen>,
    container_id: &'a str,
    notify: Arc<Notify>,
}

impl<'a> Waiting<'a> {
    fn new(seen: &'a Mutex<Seen>, container_id: &'a str) -> Self {
        let notify = {
            let mut seen = locked(seen);
            let waiters = seen.waiting.entry(container_id.to_owned()).or_insert_with(|| Waiters {
                count: 0,
                notify: Arc::new(Notify::new()),
            });
            waiters.count += 1;
            Arc::clone(&waiters.notify)
        };
        Self {
            seen,
            container_id,
            notify,
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut seen = locked(self.seen);
        let last = match seen.waiting.get_mut(self.container_id) {
            Some(waiters) => {
                waiters.count -= 1;
                waiters.count == 0
            }
            None => false,
        };
        if last {
            seen.waiting.remove(self.container_id);
            seen.removed.remove(self.container_id);
        }
    }
}

impl Seen {
    /// Says, for a wait that began at `started` and now gives up, whether the
    /// engine stopped removing containers or its events were not followed.
    fn describe(&self, started: Instant) -> String {
        let idle_since = self.progressed.map_or(started, |progressed| progressed.max(started));
        let idle = idle_since.elapsed();
        if idle_since > started && idle < CONTAINER_DISPOSAL_TIMEOUT {
            return format!("the engine was still removing other containers, the last {idle:.1?} ago");
        }
        let Some(followed_since) = self.followed_since else {
            return format!(
                "no container removal was seen for {idle:.1?}, but the engine's events were not being followed, so \
                 removals may have been missed"
            );
        };
        let followed = followed_since.elapsed().min(idle);
        if idle - followed > ENGINE_EVENTS_HANDOVER {
            return format!(
                "no container removal was seen for {idle:.1?}, but the engine's events were followed only for the last \
                 {followed:.1?}, so earlier removals may have been missed"
            );
        }
        match self.heard.filter(|heard| *heard > idle_since) {
            Some(heard) => format!(
                "the engine removed no container for {followed:.1?} while its other events kept arriving, the last \
                 {:.1?} ago",
                heard.elapsed()
            ),
            None => format!("the engine sent no event at all for {followed:.1?}"),
        }
    }
}

/// Marks the engine's events as followed until it is dropped, even by cancellation.
struct Following<'a>(&'a Mutex<Seen>);

impl<'a> Following<'a> {
    fn start(seen: &'a Mutex<Seen>) -> Self {
        let mut last = locked(seen);
        if last.left.is_none_or(|left| left.elapsed() > ENGINE_EVENTS_HANDOVER) {
            last.followed_since = None;
        }
        last.followed_since.get_or_insert_with(Instant::now);
        drop(last);
        Self(seen)
    }
}

impl Drop for Following<'_> {
    fn drop(&mut self) {
        locked(self.0).left = Some(Instant::now());
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
