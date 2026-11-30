//! One removal budget shared by every wait inside a targeted cleanup.
//!
//! A targeted cleanup can wait for a killed container to disappear more than
//! once (the workload, then its egress sidecar). Each wait used to get its own
//! [`CONTAINER_DISPOSAL_TIMEOUT`], so the total could pass the broker's
//! [`trogon_sandbox_protocol::WORKER_CLEANUP_REPLY_TIMEOUT`] and the broker
//! gave up on a cleanup the worker was still finishing. Inside
//! [`within_cleanup_budget`] every wait uses what is left of one deadline
//! instead. Waits outside a targeted cleanup keep the per-wait timeout.

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;

use super::{CONTAINER_DISPOSAL_TIMEOUT, MIN_REMOVAL_WAIT, TARGETED_CLEANUP_BUDGET};

tokio::task_local! {
    pub(super) static DEADLINE: Instant;
}

/// Runs `cleanup` with every removal wait inside it sharing one deadline,
/// [`TARGETED_CLEANUP_BUDGET`] from now.
pub(super) async fn within_cleanup_budget<F: Future>(cleanup: F) -> F::Output {
    DEADLINE.scope(Instant::now() + TARGETED_CLEANUP_BUDGET, cleanup).await
}

/// How long the next removal wait may take: what is left of the shared
/// deadline inside a targeted cleanup, otherwise the per-wait timeout. Never
/// less than [`MIN_REMOVAL_WAIT`], so a spent deadline does not fail a cleanup
/// whose container is already gone.
pub(super) fn removal_wait_limit() -> Duration {
    DEADLINE
        .try_with(|deadline| deadline.saturating_duration_since(Instant::now()).max(MIN_REMOVAL_WAIT))
        .unwrap_or(CONTAINER_DISPOSAL_TIMEOUT)
}

#[cfg(test)]
mod tests;
