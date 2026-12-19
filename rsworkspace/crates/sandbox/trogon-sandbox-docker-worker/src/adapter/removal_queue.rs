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
//! [`CONTAINER_DISPOSAL_TIMEOUT`]: super::CONTAINER_DISPOSAL_TIMEOUT
//! [`REMOVAL_WAIT_CEILING`]: super::REMOVAL_WAIT_CEILING

use std::future::Future;
use std::sync::{Mutex, MutexGuard};

use futures::{Stream, StreamExt};
use tokio::time::Instant;

use super::{ENGINE_EVENTS_RETRY, STOP_POLL, disposal_deadline};

#[derive(Debug, Default)]
pub(super) struct RemovalQueue {
    /// When a removal was last seen to finish.
    progressed: Mutex<Option<Instant>>,
    /// Held by the one wait reading the engine's removal events for all of
    /// them; dropping it, even by cancellation, lets another wait read them.
    watching: tokio::sync::Mutex<()>,
}

impl RemovalQueue {
    /// Polls `absent` until it reports `container_id` gone, for as long as the
    /// engine keeps removing containers. `removals` subscribes to the engine's
    /// events and yields one item per container the engine removes, from now on.
    pub(super) async fn wait_until_absent<F, Fut, R, S>(
        &self,
        container_id: &str,
        mut absent: F,
        mut removals: R,
    ) -> anyhow::Result<()>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = anyhow::Result<bool>>,
        R: FnMut() -> S,
        S: Stream<Item = anyhow::Result<()>>,
    {
        let started = Instant::now();
        let confirm = async {
            loop {
                let deadline = disposal_deadline::removal_deadline(started, *locked(&self.progressed));
                // A spent deadline starts no new inspection; one in flight is cut off at the deadline, which drops
                // its request, so the wait stays inside the cleanup budget.
                if Instant::now() >= deadline {
                    anyhow::bail!(
                        "container {container_id} cleanup was accepted, but exact resource absence is unconfirmed"
                    );
                }
                match tokio::time::timeout_at(deadline, absent()).await {
                    Ok(Ok(true)) => {
                        self.progress();
                        return Ok(());
                    }
                    Ok(Ok(false)) | Err(_) => {}
                    Ok(Err(error)) => return Err(error),
                }
                tokio::time::sleep(STOP_POLL).await;
            }
        };
        // One wait at a time reads the events; when it ends, another takes over.
        let watch = async {
            loop {
                if let Ok(_watcher) = self.watching.try_lock() {
                    let mut events = std::pin::pin!(removals());
                    while let Some(Ok(())) = events.next().await {
                        self.progress();
                    }
                }
                tokio::time::sleep(ENGINE_EVENTS_RETRY).await;
            }
        };
        tokio::select! {
            outcome = confirm => outcome,
            _ = watch => unreachable!("the engine watch never ends"),
        }
    }

    fn progress(&self) {
        *locked(&self.progressed) = Some(Instant::now());
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
