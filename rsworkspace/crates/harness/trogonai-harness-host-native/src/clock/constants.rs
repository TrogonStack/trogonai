use std::time::Duration;

/// Longest one blocking sleep occupies the executor before yielding.
pub(super) const SLEEP_SLICE: Duration = Duration::from_millis(10);
