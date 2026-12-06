use std::time::Duration;

pub(super) const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const CONTROL_LIMIT: usize = 64 * 1024;
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(10);
