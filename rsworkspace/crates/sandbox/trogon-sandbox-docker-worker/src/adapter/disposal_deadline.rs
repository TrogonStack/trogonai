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

use super::CONTAINER_DISPOSAL_TIMEOUT;

/// How much of the broker's reply window a targeted cleanup may spend. The
/// rest covers the reply itself and the ledger write after the teardown.
pub(super) const TARGETED_CLEANUP_BUDGET: Duration =
    Duration::from_secs(trogon_sandbox_protocol::WORKER_CLEANUP_REPLY_TIMEOUT.as_secs() - 5);

tokio::task_local! {
    static DEADLINE: Instant;
}

/// Runs `cleanup` with every removal wait inside it sharing one deadline,
/// [`TARGETED_CLEANUP_BUDGET`] from now.
pub(super) async fn within_cleanup_budget<F: Future>(cleanup: F) -> F::Output {
    DEADLINE.scope(Instant::now() + TARGETED_CLEANUP_BUDGET, cleanup).await
}

/// How long the next removal wait may take: what is left of the shared
/// deadline inside a targeted cleanup, otherwise the per-wait timeout.
pub(super) fn removal_wait_limit() -> Duration {
    DEADLINE
        .try_with(|deadline| deadline.saturating_duration_since(Instant::now()))
        .unwrap_or(CONTAINER_DISPOSAL_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_wait_outside_a_targeted_cleanup_keeps_the_per_wait_timeout() {
        assert_eq!(removal_wait_limit(), CONTAINER_DISPOSAL_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn waits_inside_a_targeted_cleanup_share_one_deadline() {
        let (first, second, spent) = within_cleanup_budget(async {
            let first = removal_wait_limit();
            tokio::time::sleep(Duration::from_secs(18)).await;
            let second = removal_wait_limit();
            tokio::time::sleep(Duration::from_secs(10)).await;
            (first, second, removal_wait_limit())
        })
        .await;
        assert_eq!(first, TARGETED_CLEANUP_BUDGET);
        assert_eq!(second, TARGETED_CLEANUP_BUDGET - Duration::from_secs(18));
        assert_eq!(spent, Duration::ZERO);
    }

    #[test]
    fn the_budget_leaves_room_inside_the_broker_reply_window() {
        assert!(TARGETED_CLEANUP_BUDGET < trogon_sandbox_protocol::WORKER_CLEANUP_REPLY_TIMEOUT);
        assert!(TARGETED_CLEANUP_BUDGET > CONTAINER_DISPOSAL_TIMEOUT);
    }
}
