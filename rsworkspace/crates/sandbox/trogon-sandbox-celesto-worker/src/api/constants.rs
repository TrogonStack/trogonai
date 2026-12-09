use std::time::Duration;

pub(super) const BASE: &str = "https://api.celesto.ai/v1/computers";
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const MAX_RESPONSE: usize = 4 * 1024 * 1024;
