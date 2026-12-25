use std::time::Duration;

pub(super) const CONSUMER: &str = "connector-onboarding-continuation";
pub(super) const ACK_WAIT: Duration = Duration::from_secs(120);
pub(super) const RETRY_DELAY: Duration = Duration::from_secs(5);
