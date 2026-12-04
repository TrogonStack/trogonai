use std::time::Duration;

pub(super) const CONTROL_ORIGIN: &str = "https://api.vercel.com";
pub(super) const PROTECTION_HEADER: &str = "x-vercel-protection-bypass";
pub(super) const WATCHERS_HEADER: &str = "x-board-watchers";
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
pub(super) const WAKE_TIMEOUT: Duration = Duration::from_millis(4_500);
pub(super) const CONTROL_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
pub(super) const DEPLOYMENT_PAGE_LIMIT: usize = 8;
