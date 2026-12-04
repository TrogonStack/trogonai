use super::*;
use crate::quota::SnapshotCaps;

pub struct BrokerConfig {
    pub default_cpu_cap: u32,
    pub default_wall_cap: u32,
    pub enforce_image_allowlist: bool,
    pub enforce_worker_registry: bool,
    pub default_max_cpu_per_request: u32,
    pub default_max_memory_mib_per_request: u32,
    pub default_active_lease_cap: u32,
    pub default_snapshot_caps: SnapshotCaps,
    pub default_prewarm_count_cap: u32,
    pub default_prewarm_cpu_cap: u64,
    pub snapshot_registry: String,
    /// Deadline for the provider dispatch round trip. Providers such as the substrate
    /// worker can take far longer than a typical request-reply exchange on a cold
    /// golden-snapshot build, so this needs its own generous budget.
    pub provider_dispatch_timeout: Duration,
    /// How long a lease request waits for its sandbox to launch before the
    /// broker answers `LeaseLaunching` and lets the launch finish in the
    /// background. Applies once a targeted dispatch is journaled, so a repeat
    /// with the same idempotency key finds the same attempt on any replica.
    pub lease_acquire_wait: Duration,
}
