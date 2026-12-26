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

pub(super) const ENV_READ_MODEL: &str = "TROGON_SCHEDULER_READ_MODEL";
pub(super) const ENV_POSTGRES_URL: &str = "TROGON_SCHEDULER_POSTGRES_URL";
pub(super) const POSTGRES_CONNECTIONS: u32 = 10;
/// Queries answer UNAVAILABLE after this wait while Postgres refuses connections.
pub(super) const POSTGRES_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(3);
pub(super) const PROJECTOR_MIN_BACKOFF: Duration = Duration::from_secs(1);
pub(super) const PROJECTOR_MAX_BACKOFF: Duration = Duration::from_secs(30);
