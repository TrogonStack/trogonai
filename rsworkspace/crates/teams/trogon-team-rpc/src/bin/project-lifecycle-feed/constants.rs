//! Bounds for the hierarchy owner's Project lifecycle feed driver.

use std::time::Duration;

/// How long the driver waits for the operator NATS connection.
pub const NATS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Shortest allowed poll interval between catch-up passes.
pub const MIN_POLL_INTERVAL_MS: u64 = 100;

/// Longest allowed poll interval between catch-up passes.
pub const MAX_POLL_INTERVAL_MS: u64 = 60_000;

/// Default poll interval when the operator omits `--poll-interval-ms`.
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 1_000;
