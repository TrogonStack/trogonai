//! One removal budget shared by every wait inside a targeted cleanup.
//!
//! A targeted cleanup can wait for a killed container to disappear more than
//! once (the workload, then its egress sidecar). Each wait used to get its own
//! [`CONTAINER_DISPOSAL_TIMEOUT`], so the total could pass the broker's
//! [`trogon_sandbox_protocol::WORKER_CLEANUP_REPLY_TIMEOUT`] and the broker
//! gave up on a cleanup the worker was still finishing. Inside
//! [`within_cleanup_budget`] every wait uses what is left of one deadline
//! instead. Waits outside a targeted cleanup get the per-wait timeout plus an
//! allowance for the removals in flight alongside them (see
//! [`super::removal_queue`]).

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;

use super::{CONTAINER_DISPOSAL_TIMEOUT, MIN_REMOVAL_WAIT, QUEUED_REMOVAL_ALLOWANCE, TARGETED_CLEANUP_BUDGET};

tokio::task_local! {
    pub(super) static DEADLINE: Instant;
}

/// Runs `cleanup` with every removal wait inside it sharing one deadline,
/// [`TARGETED_CLEANUP_BUDGET`] from now.
pub(super) async fn within_cleanup_budget<F: Future>(cleanup: F) -> F::Output {
    DEADLINE.scope(Instant::now() + TARGETED_CLEANUP_BUDGET, cleanup).await
}

/// How long a removal wait starting now may take when no other removal is in
/// flight alongside it. See [`removal_deadline`].
pub(super) fn removal_wait_limit() -> Duration {
    let now = Instant::now();
    removal_deadline(now, 0).saturating_duration_since(now)
}

/// When a removal wait that began at `started` gives up: the shared deadline
/// inside a targeted cleanup, otherwise the per-wait timeout plus
/// [`QUEUED_REMOVAL_ALLOWANCE`] for each of the `alongside` removals the worker
/// had in flight with it. Never less than [`MIN_REMOVAL_WAIT`] after `started`,
/// so a spent deadline does not fail a cleanup whose container is already gone.
pub(super) fn removal_deadline(started: Instant, alongside: usize) -> Instant {
    let floor = started + MIN_REMOVAL_WAIT;
    DEADLINE
        .try_with(|deadline| (*deadline).max(floor))
        .unwrap_or_else(|_| {
            // Capped so the sum cannot overflow; a worker holds far fewer containers.
            let alongside = u32::from(u16::try_from(alongside).unwrap_or(u16::MAX));
            started + CONTAINER_DISPOSAL_TIMEOUT + QUEUED_REMOVAL_ALLOWANCE * alongside
        })
}

#[cfg(test)]
mod tests;
