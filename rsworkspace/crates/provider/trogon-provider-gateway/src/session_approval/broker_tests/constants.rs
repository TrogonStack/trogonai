//! Shared bounds for live Session approval broker tests.

use std::time::Duration;

/// Absolute expiry far enough ahead that live watches stay open for the test.
pub(super) const FAR_FUTURE_MS: u64 = 4_102_444_800_000;

/// Bound for waiting on an irreversible live withdrawal.
pub(super) const LIVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Fixture Session namespace token.
pub(super) const NAMESPACE: &str = "workspace";

/// Fixture Session id.
pub(super) const SESSION_ID: &str = "session";

/// Fixture attempt id shared by launch and primary records.
pub(super) const ATTEMPT: &str = "attempt-1";
