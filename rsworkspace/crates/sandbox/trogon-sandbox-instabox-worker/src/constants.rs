use std::time::Duration;

pub(crate) const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(35);
pub(crate) const CREATE_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const EXEC_GRACE: Duration = Duration::from_secs(10);
pub(crate) const EXEC_STREAM_LIMIT: usize = 512 * 1024;
pub(crate) const POLL: Duration = Duration::from_millis(250);

pub(crate) const LEDGER_FILE: &str = "dispatch.db";
pub(crate) const OWNER_FILE: &str = "owner";
pub(crate) const STATE_LOCK_FILE: &str = "worker.lock";

pub(crate) const META_ATTEMPT: &str = "trogon_dispatch_attempt";
pub(crate) const META_LEASE: &str = "trogon_lease";
pub(crate) const META_NAME: &str = "trogon_name";
pub(crate) const META_OWNER: &str = "trogon_owner";

pub(crate) const DEFAULT_FILE_MODE: u32 = 0o644;
pub(crate) const MAX_FILES: usize = 256;
pub(crate) const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_ERROR_RESPONSE_BYTES: usize = 16 * 1024;
pub(crate) const MAX_FILE_MODE: u32 = 0o7777;
pub(crate) const MAX_LEASES_LIMIT: u8 = 128;
pub(crate) const MAX_TIMEOUT_SECONDS: u32 = 600;
pub(crate) const MIN_VCPU_MILLIS: u32 = 2000;
pub(crate) const MAX_VCPU_MILLIS: u32 = 32_000;

/// The sizes InstaBox offers, as (vCPUs, MiB), smallest first.
pub(crate) const SIZES: [(u32, u32); 5] = [(2, 4096), (4, 8192), (8, 16384), (16, 32768), (32, 65536)];

pub(crate) const OPERATIONS_SUBJECT: &str = "sandbox.provider.instabox.*.*";
