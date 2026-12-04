use std::time::Duration;

/// How long a reader whose watch broke waits before watching again, so a
/// server that keeps ending watches is not asked for one in a tight loop.
pub(super) const REWATCH_PAUSE: Duration = Duration::from_millis(250);
