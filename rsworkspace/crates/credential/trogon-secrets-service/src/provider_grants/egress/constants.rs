use std::time::Duration;

pub(crate) const MAX_CONTROL_RESPONSE_BYTES: usize = 16 * 1024;

pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) const TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
