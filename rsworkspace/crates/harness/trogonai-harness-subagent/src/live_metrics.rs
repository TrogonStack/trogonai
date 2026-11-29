//! Live token metrics for one managed child run.

use std::sync::atomic::{AtomicU64, Ordering};

/// Atomic input-token counter for a running child.
#[derive(Debug, Default)]
pub struct LiveMetrics {
    input_tokens: AtomicU64,
}

impl LiveMetrics {
    /// Reads the counter without blocking the child.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            input_tokens: self.input_tokens.load(Ordering::Acquire),
        }
    }
}

/// One sample of live child metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Snapshot {
    /// Input tokens consumed so far.
    pub input_tokens: u64,
}
