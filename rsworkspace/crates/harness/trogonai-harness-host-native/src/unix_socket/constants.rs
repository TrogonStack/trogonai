use std::time::Duration;

/// Longest one blocking read occupies the executor before yielding.
pub(crate) const READ_POLL_INTERVAL: Duration = Duration::from_millis(10);
