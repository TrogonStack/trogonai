use serde::{Deserialize, Serialize};

use super::quota_limits::QuotaLimits;

/// Prewarm leases a tenant holds. Stored; carries no caps, which come from [`QuotaLimits`] when checking.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrewarmUsage {
    pub active_count: u32,
    pub total_cpu_seconds: u64,
}

impl PrewarmUsage {
    pub fn would_exceed_dispatch(&self, cpu_seconds: u32, limits: &QuotaLimits) -> bool {
        self.active_count.saturating_add(1) > limits.prewarm_count
            || self.total_cpu_seconds.saturating_add(u64::from(cpu_seconds)) > limits.prewarm_cpu
    }

    pub fn record_dispatch(&mut self, cpu_seconds: u32) {
        self.active_count = self.active_count.saturating_add(1);
        self.total_cpu_seconds = self.total_cpu_seconds.saturating_add(u64::from(cpu_seconds));
    }

    pub fn record_release(&mut self, cpu_seconds: u32) {
        self.active_count = self.active_count.saturating_sub(1);
        self.total_cpu_seconds = self.total_cpu_seconds.saturating_sub(u64::from(cpu_seconds));
    }
}
