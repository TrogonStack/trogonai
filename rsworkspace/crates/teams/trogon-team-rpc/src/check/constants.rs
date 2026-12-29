use std::time::Duration;

/// Fixed innocuous status path shared with the Console listener.
pub(crate) const LIVENESS_PATH: &str = "/-/liveness";

pub(super) const BUDGET: Duration = Duration::from_secs(2);
pub(super) const RESPONSE_LIMIT: usize = 1024;
