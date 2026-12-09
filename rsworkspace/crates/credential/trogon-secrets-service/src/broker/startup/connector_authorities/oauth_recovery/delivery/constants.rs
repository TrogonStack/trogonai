use std::time::Duration;

pub(super) const DURABLE: &str = "secrets-broker-oauth-recovery";
pub(super) const RECOVERY_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const ACK_WAIT: Duration = Duration::from_secs(60);
pub(super) const RETRY_DELAY: Duration = Duration::from_secs(2);
pub(super) const MAX_ACK_PENDING: i64 = 256;
