//! Warm-pool refills requested by a release, run later by
//! [`crate::heartbeat::spawn_warm_pool_refiller`].
//!
//! A refill can start several containers. Running it inline held a release
//! until they had all started, and the lease's slot stayed taken meanwhile.
//! A release now only records what to refill. Requests for the same digest
//! merge, because one refill tops the digest's pool up to its limit.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use tokio::sync::Notify;
use trogon_sandbox_contract::{Digest, OciArtifactRef};

/// What a refill for one digest needs.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RefillRequest {
    pub(super) reference: OciArtifactRef,
    pub(super) memory_mib: u32,
    pub(super) cpu: f32,
}

/// Pending refills keyed by digest, with a wakeup for the task that runs them.
#[derive(Default)]
pub(super) struct RefillQueue {
    pending: Mutex<HashMap<Digest, RefillRequest>>,
    wakeup: Notify,
}

impl RefillQueue {
    /// Records a refill for `digest`, replacing any request still pending for it.
    pub(super) fn request(&self, digest: Digest, request: RefillRequest) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(digest, request);
        self.wakeup.notify_one();
    }

    /// Waits until a refill is requested, then takes every pending request.
    /// A request made before this is called is not missed.
    pub(super) async fn next_batch(&self) -> Vec<(Digest, RefillRequest)> {
        loop {
            let batch: Vec<_> = self
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .drain()
                .collect();
            if !batch.is_empty() {
                return batch;
            }
            self.wakeup.notified().await;
        }
    }
}

#[cfg(test)]
mod tests;
