use std::time::Duration;

/// How often a cancellation flag nobody can wake on is looked at.
pub const CANCELLATION_POLL: Duration = Duration::from_millis(5);
