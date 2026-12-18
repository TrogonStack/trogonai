//! The removals this worker is waiting on, so each absence wait allows for the
//! others the engine has to get through first.
//!
//! Rootless Podman removes containers one at a time and in no fixed order, so
//! a flat [`CONTAINER_DISPOSAL_TIMEOUT`] reported the late removals of a burst
//! as unconfirmed although the engine finished them. A wait gets
//! [`QUEUED_REMOVAL_ALLOWANCE`] more for each removal in flight alongside it,
//! counting the most it has seen at once (see
//! [`disposal_deadline::removal_deadline`]). Inside a targeted cleanup the
//! shared cleanup budget stays the limit.
//!
//! [`CONTAINER_DISPOSAL_TIMEOUT`]: super::CONTAINER_DISPOSAL_TIMEOUT
//! [`QUEUED_REMOVAL_ALLOWANCE`]: super::QUEUED_REMOVAL_ALLOWANCE

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::time::Instant;

use super::{STOP_POLL, disposal_deadline};

#[derive(Debug, Default)]
pub(super) struct RemovalQueue {
    waiting: AtomicUsize,
}

impl RemovalQueue {
    /// Polls `absent` until it reports `container_id` gone, for as long as the
    /// removals in flight alongside this one allow.
    pub(super) async fn wait_until_absent<F, Fut>(&self, container_id: &str, mut absent: F) -> anyhow::Result<()>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = anyhow::Result<bool>>,
    {
        let _place = self.enter();
        let started = Instant::now();
        let mut alongside = 0;
        loop {
            alongside = alongside.max(self.waiting.load(Ordering::SeqCst).saturating_sub(1));
            let deadline = disposal_deadline::removal_deadline(started, alongside);
            // Checked before an inspection starts, so a spent deadline never cuts one off mid-request.
            if Instant::now() >= deadline {
                anyhow::bail!(
                    "container {container_id} cleanup was accepted, but exact resource absence is unconfirmed"
                );
            }
            match tokio::time::timeout_at(deadline, absent()).await {
                Ok(Ok(true)) => return Ok(()),
                Ok(Ok(false)) | Err(_) => {}
                Ok(Err(error)) => return Err(error),
            }
            tokio::time::sleep(STOP_POLL).await;
        }
    }

    fn enter(&self) -> Place<'_> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        Place(self)
    }
}

/// One wait's place in the queue; leaving it, even by cancellation, frees it.
struct Place<'a>(&'a RemovalQueue);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests;
