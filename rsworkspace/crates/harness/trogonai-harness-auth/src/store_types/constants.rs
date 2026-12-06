use std::time::Duration;

/// How long to wait for another runtime that is already signing in.
pub const MUTATION_LOCK_WAIT: Duration = Duration::from_millis(2000);
