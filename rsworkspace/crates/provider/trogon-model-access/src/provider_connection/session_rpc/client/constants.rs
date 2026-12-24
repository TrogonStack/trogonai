use std::time::Duration;

pub(super) const MESSAGES: &str = "/v1/messages";
pub(super) const RESPONSES: &str = "/v1/responses";
pub(super) const COUNT: &str = "/v1/messages/count_tokens";
pub(super) const READ_LIMIT: usize = 24 * 1024;
pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const MAX_READERS: usize = 16;
pub(super) const RECHECK: Duration = Duration::from_secs(1);
pub(super) const HISTORY_TIMEOUT: Duration = Duration::from_secs(5);
