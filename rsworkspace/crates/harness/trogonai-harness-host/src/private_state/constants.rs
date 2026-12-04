use std::time::Duration;

/// How long to wait between attempts at a busy lock.
pub(super) const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(10);
