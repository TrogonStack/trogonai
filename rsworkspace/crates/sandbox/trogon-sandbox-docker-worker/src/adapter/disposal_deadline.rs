//! One budget shared by every wait and container listing inside a targeted cleanup.
//!
//! A targeted cleanup can wait for a killed container to disappear more than
//! once (the workload, then its egress sidecar), and an unreceipted cleanup
//! lists containers before and after removal. Each wait used to get its own
//! [`CONTAINER_DISPOSAL_TIMEOUT`], so the total could pass the broker's
//! [`trogon_sandbox_protocol::WORKER_CLEANUP_REPLY_TIMEOUT`] and the broker
//! gave up on a cleanup the worker was still finishing. Inside
//! [`within_cleanup_budget`] every wait and listing uses what is left of one
//! deadline instead. Waits outside a targeted cleanup run while the engine
//! keeps removing containers (see [`super::removal_queue`]).

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;

use super::{CONTAINER_DISPOSAL_TIMEOUT, MIN_REMOVAL_WAIT, REMOVAL_WAIT_CEILING, TARGETED_CLEANUP_BUDGET};

tokio::task_local! {
    pub(super) static DEADLINE: Instant;
}

/// Runs `cleanup` with every removal wait inside it sharing one deadline,
/// [`TARGETED_CLEANUP_BUDGET`] from now.
pub(super) async fn within_cleanup_budget<F: Future>(cleanup: F) -> F::Output {
    DEADLINE.scope(Instant::now() + TARGETED_CLEANUP_BUDGET, cleanup).await
}

/// The shared deadline of the targeted cleanup now running, or a fresh [`TARGETED_CLEANUP_BUDGET`] outside one.
pub(super) fn cleanup_deadline() -> Instant {
    DEADLINE
        .try_with(|deadline| *deadline)
        .unwrap_or_else(|_| Instant::now() + TARGETED_CLEANUP_BUDGET)
}

/// How long a removal wait starting now may take when it sees no progress.
/// See [`removal_deadline`].
pub(super) fn removal_wait_limit() -> Duration {
    let now = Instant::now();
    removal_deadline(now, None).saturating_duration_since(now)
}

/// When a removal wait that began at `started` gives up: the shared deadline
/// inside a targeted cleanup, otherwise [`CONTAINER_DISPOSAL_TIMEOUT`] after
/// the later of `started` and the engine's last `progressed` removal, and no
/// later than [`REMOVAL_WAIT_CEILING`] after `started`. Never less than
/// [`MIN_REMOVAL_WAIT`] after `started`, so a spent deadline does not fail a
/// cleanup whose container is already gone.
pub(super) fn removal_deadline(started: Instant, progressed: Option<Instant>) -> Instant {
    let floor = started + MIN_REMOVAL_WAIT;
    DEADLINE
        .try_with(|deadline| (*deadline).max(floor))
        .unwrap_or_else(|_| {
            let idle_since = progressed.map_or(started, |progressed| progressed.max(started));
            (idle_since + CONTAINER_DISPOSAL_TIMEOUT).min(started + REMOVAL_WAIT_CEILING)
        })
}

#[cfg(test)]
mod tests;
