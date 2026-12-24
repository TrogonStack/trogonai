use std::time::Duration;

/// How often the engine's epoch advances.
pub(super) const TICK: Duration = Duration::from_millis(10);

/// How long one review may take. A policy over a draft has nothing to wait on.
pub(super) const REVIEW_DEADLINE: Duration = Duration::from_secs(5);

/// Memory one instance may hold.
pub(super) const MEMORY_BYTES: usize = 32 * 1024 * 1024;
