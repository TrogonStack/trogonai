use serde::{Deserialize, Serialize};

/// The broker's verdict on one attempt a worker reported lost.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LostLeaseOutcome {
    /// The lease is durably cancelling; the broker's signed cleanup will reach the worker.
    Releasing,
    /// The broker records this attempt as finished, or the lease now runs another attempt.
    Ended,
    /// The broker has no record of the lease or its attempt.
    Unknown,
    /// The broker could not decide now; report it again.
    Retry,
}
