#[derive(Debug, Clone, Copy)]
pub struct AttemptQuotaLimits {
    pub cpu: u32,
    pub wall: u32,
    pub active: u32,
    /// The broker's configured lease lifetime cap. An attempt can be held
    /// for as long as its lease may live, so the admission window scales
    /// with this rather than with the built-in one-day ceiling.
    pub max_lease_lifetime_seconds: u32,
}

#[cfg(test)]
impl AttemptQuotaLimits {
    /// Limits with these CPU and wall caps and the built-in active cap and lease lifetime.
    pub(crate) fn caps(cpu: u32, wall: u32) -> Self {
        Self {
            cpu,
            wall,
            active: crate::constants::DEFAULT_ACTIVE_LEASE_CAP,
            max_lease_lifetime_seconds: crate::constants::MAX_LEASE_TTL_SECONDS,
        }
    }

    /// The built-in caps, for tests that do not care which caps a new record gets.
    pub(crate) fn built_in() -> Self {
        Self::caps(
            crate::constants::DEFAULT_QUOTA_CPU_SECONDS,
            crate::constants::DEFAULT_QUOTA_WALL_SECONDS,
        )
    }
}
