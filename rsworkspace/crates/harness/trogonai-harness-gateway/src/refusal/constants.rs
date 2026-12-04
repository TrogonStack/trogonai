use std::time::Duration;

pub(super) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

pub(super) const ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(30);
