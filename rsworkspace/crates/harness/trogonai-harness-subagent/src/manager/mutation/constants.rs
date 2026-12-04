/// How many times an authorized mutation re-reads a tree that moved under it.
pub(super) const AUTHORIZED_ATTEMPTS: usize = 2;

/// What is written against a turn the lifecycle stopped.
pub(super) const LIFECYCLE_CANCELLATION_REASON: &str = "cancelled by lifecycle command";
