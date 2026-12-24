use super::Duration;

pub(super) const DURABLE: &str = "connector-relay-completion-audit-v1";
pub(super) const ACK_WAIT: Duration = Duration::from_secs(30);
pub(super) const RETRY_DELAY: Duration = Duration::from_secs(5);
