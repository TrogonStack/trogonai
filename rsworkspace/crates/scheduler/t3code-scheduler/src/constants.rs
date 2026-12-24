use std::time::Duration;

pub(super) const PREFIX: &str = "t3code.scheduler.v1";
pub(super) const DELIVERY_STREAM: &str = "T3CODE_DUE";
pub(super) const DELIVERY_FILTER: &str = "t3code.due.v1.*.*.*";
pub(super) const LEASE_BUCKET: &str = "T3CODE_SCHEDULER_LEASE";
pub(super) const LEASE_KEY: &str = "active";
pub(super) const LEASE_SECONDS: u64 = 30;
pub(super) const RENEW_SECONDS: u64 = 5;
pub(super) const IO_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const READY: &[u8] = b"ready\n";
