use std::time::Duration;

use super::shape::Shape;
use crate::telemetry::lease_signals::LeaseReading;

/// What a lease did between two readings of its signals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SampleWindow {
    /// CPU time the lease's cgroup used during the window.
    pub(crate) cpu_seconds: f64,
    /// CPUs' worth of time used on average: 2.0 is two vCPUs kept busy.
    pub(crate) cpu_rate: f64,
    pub(crate) instructions: u64,
    pub(crate) ipc: f64,
    /// Last-level cache misses per thousand instructions.
    pub(crate) llc_mpki: f64,
}

impl SampleWindow {
    /// The window between two readings of one lease taken `elapsed` apart. `None` when either
    /// reading lacks cgroup usage or hardware counts, or a cumulative value went backwards,
    /// as it does when a vCPU thread's counters were closed.
    pub(crate) fn between(before: &LeaseReading, after: &LeaseReading, elapsed: Duration) -> Option<Self> {
        let wall = elapsed.as_secs_f64();
        let (usage_before, usage_after) = (before.usage?, after.usage?);
        let (vcpu_before, vcpu_after) = (before.vcpu?, after.vcpu?);
        let cpu_usec = usage_after.cpu_usage_usec.checked_sub(usage_before.cpu_usage_usec)?;
        let cycles = vcpu_after.cycles.checked_sub(vcpu_before.cycles)?;
        let instructions = vcpu_after.instructions.checked_sub(vcpu_before.instructions)?;
        let llc_misses = vcpu_after.llc_misses.checked_sub(vcpu_before.llc_misses)?;
        if wall <= 0.0 {
            return None;
        }
        let cpu_seconds = cpu_usec as f64 / 1e6;
        Some(Self {
            cpu_seconds,
            cpu_rate: cpu_seconds / wall,
            instructions,
            ipc: ratio(instructions, cycles),
            llc_mpki: ratio(llc_misses, instructions) * 1000.0,
        })
    }

    /// The proof-of-work shape this window matches, if any. A window that used little CPU
    /// matches nothing, so an idle or sleeping lease never accumulates.
    pub(crate) fn shape(&self) -> Option<Shape> {
        if self.cpu_rate < MIN_CPU_RATE || self.instructions == 0 {
            return None;
        }
        if self.ipc < CACHE_BOUND_MAX_IPC && self.llc_mpki < CACHE_BOUND_MAX_LLC_MPKI {
            return Some(Shape::CacheBoundPow);
        }
        if self.ipc < MEMORY_HARD_MAX_IPC && self.llc_mpki > MEMORY_HARD_MIN_LLC_MPKI {
            return Some(Shape::MemoryHardPow);
        }
        None
    }
}

fn ratio(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

#[cfg(test)]
mod tests;

mod constants;
use constants::{
    CACHE_BOUND_MAX_IPC, CACHE_BOUND_MAX_LLC_MPKI, MEMORY_HARD_MAX_IPC, MEMORY_HARD_MIN_LLC_MPKI, MIN_CPU_RATE,
};
