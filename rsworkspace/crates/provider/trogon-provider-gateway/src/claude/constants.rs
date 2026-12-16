use std::time::Duration;

pub(super) const ORIGIN: &str = "https://api.anthropic.com";
pub(super) const MESSAGES: &str = "/v1/messages";
pub(super) const COUNT: &str = "/v1/messages/count_tokens";
pub(super) const MAX_BODY: usize = 32 * 1024 * 1024;
pub(super) const MAX_IN_FLIGHT: usize = 8;
pub(super) const BODY_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(300);
