use std::time::Duration;

pub(super) const LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(90);
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(750);
pub(super) const VERSION: u32 = 1;
