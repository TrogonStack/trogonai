use std::time::Duration;

use trogon_sandbox_contract::ProviderKind;

pub const DEFAULT_MAX_LEASES: u32 = 4;

pub(crate) const PROVIDER: ProviderKind = ProviderKind::DockerSandboxes;
pub(crate) const CLOUD_COMPUTE: [(u32, u32); 5] = [(1, 2048), (2, 4096), (4, 8192), (8, 16384), (16, 32768)];
/// The smallest vCPU request the worker accepts: a Docker Cloud compute size is chosen by rounding the request up.
pub(crate) const MIN_VCPU_MILLIS: u32 = 1;
/// The largest Docker Cloud compute size, in thousandths of a core.
pub(crate) const MAX_VCPU_MILLIS: u32 = 16_000;
pub(crate) const MAX_LEASE_TTL_SECONDS: u32 = 24 * 60 * 60;
pub(crate) const DEFAULT_WORKING_DIR: &str = "/";
pub(crate) const MAX_COMMAND_TIMEOUT_SECONDS: u32 = 600;
pub(crate) const MAX_OUTPUT_BYTES: usize = 512 * 1024;
pub(crate) const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_FILES: usize = 256;
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(500);
pub(crate) const STARTUP_CLEANUP_RETRY_INTERVAL: Duration = Duration::from_secs(5);
pub(crate) const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);
