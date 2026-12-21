use std::time::Duration;

pub(super) const MAX_AUTH_RESPONSE_BYTES: usize = 64 * 1024;
pub(super) const TOKEN_REFRESH_SKEW: Duration = Duration::from_secs(1);
