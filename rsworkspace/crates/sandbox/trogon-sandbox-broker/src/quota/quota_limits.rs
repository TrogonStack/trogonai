use super::snapshot_usage::SnapshotCaps;
use crate::constants::{
    DEFAULT_ACTIVE_LEASE_CAP, DEFAULT_PREWARM_COUNT_CAP, DEFAULT_PREWARM_CPU_CAP, DEFAULT_QUOTA_CPU_SECONDS,
    DEFAULT_QUOTA_WALL_SECONDS, MAX_LEASE_TTL_SECONDS,
};

/// The caps a tenant's monthly quota is checked against. Read from the broker's configuration at check time and never
/// stored, so a configuration change applies to the next check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaLimits {
    pub cpu: u32,
    pub wall: u32,
    pub active: u32,
    pub prewarm_count: u32,
    pub prewarm_cpu: u64,
    pub snapshot: SnapshotCaps,
    /// The broker's configured lease lifetime cap. An attempt can be held
    /// for as long as its lease may live, so the admission window scales
    /// with this rather than with the built-in one-day ceiling.
    pub max_lease_lifetime_seconds: u32,
}

impl QuotaLimits {
    /// The built-in caps. The broker checks against `BrokerCore::quota_limits()`, built from its configuration; these
    /// are for that and for tests.
    pub fn built_in() -> Self {
        Self::caps(DEFAULT_QUOTA_CPU_SECONDS, DEFAULT_QUOTA_WALL_SECONDS)
    }

    /// These CPU and wall caps, with the built-in caps for everything else.
    pub fn caps(cpu: u32, wall: u32) -> Self {
        Self {
            cpu,
            wall,
            active: DEFAULT_ACTIVE_LEASE_CAP,
            prewarm_count: DEFAULT_PREWARM_COUNT_CAP,
            prewarm_cpu: DEFAULT_PREWARM_CPU_CAP,
            snapshot: SnapshotCaps::default(),
            max_lease_lifetime_seconds: MAX_LEASE_TTL_SECONDS,
        }
    }
}
