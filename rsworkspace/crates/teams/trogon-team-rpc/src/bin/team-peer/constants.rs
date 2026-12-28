use std::time::Duration;

/// Upper bound for `run-role --wait-seconds`, `send --wait-for-worker-seconds`,
/// and `send --queue-for-seconds`.
pub(super) const MAX_WAIT_SECONDS: u64 = 300;
pub(super) const MAX_OPAQUE_BYTES: usize = 128;
/// Upper bound for `send --require-capability` values on one private role target.
pub(super) const MAX_REQUIRED_CAPABILITIES: usize = 16;
/// Host message for an explicit empty private-role selection. The only send fault
/// `team-peer send --role --wait-for-worker-seconds` may retry.
pub(super) const NO_ELIGIBLE_WORKER: &str = "no eligible worker";
/// Delay between identical role-send retries while waiting for a worker.
pub(super) const WORKER_BACKOFF: Duration = Duration::from_secs(1);
/// Delay between status checks while a durable queue holds the request.
pub(super) const QUEUE_BACKOFF: Duration = Duration::from_secs(2);
/// How often a waiting sender renews its attachment lease.
pub(super) const SENDER_HEARTBEAT: Duration = Duration::from_secs(3);

/// Fixed non-model reply when the person declined or the request expired.
pub(super) const NO_REVIEW_REPLY: &str = "No review ran because the signed review choice was declined or expired.";

pub(super) const REVIEW_POLL: Duration = Duration::from_secs(1);
/// Local bound for waiting on a signed choice. Host `expires_at_ms` can end sooner.
pub(super) const REVIEW_WAIT: Duration = Duration::from_secs(35);
