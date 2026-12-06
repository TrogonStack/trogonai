//! Builds cumulative lease readings whose windows have a chosen CPU rate, IPC and LLC MPKI.

use crate::telemetry::cgroup_id::CgroupId;
use crate::telemetry::cgroup_usage::CgroupUsage;
use crate::telemetry::lease_signals::LeaseReading;
use crate::telemetry::vcpu_counts::VcpuCounts;

/// A cumulative reading for `lease` that starts at zero.
pub(crate) fn start(lease: &str) -> LeaseReading {
    LeaseReading {
        lease: lease.to_owned(),
        cgroup: CgroupId(1),
        usage: Some(CgroupUsage::default()),
        vcpu: Some(VcpuCounts::default()),
    }
}

/// The reading `seconds` after `before` for a lease that used `cpu_rate` CPUs at `ipc`
/// instructions per cycle and `llc_mpki` last-level misses per thousand instructions.
pub(crate) fn after(before: &LeaseReading, seconds: f64, cpu_rate: f64, ipc: f64, llc_mpki: f64) -> LeaseReading {
    let usage = before.usage.unwrap_or_default();
    let vcpu = before.vcpu.unwrap_or_default();
    // Guest user-mode cycles per CPU-second in the fixtures.
    let cycles_per_cpu_second = 3.0e9;
    let cpu_seconds = cpu_rate * seconds;
    let cycles = cpu_seconds * cycles_per_cpu_second;
    let instructions = cycles * ipc;
    LeaseReading {
        lease: before.lease.clone(),
        cgroup: before.cgroup,
        usage: Some(CgroupUsage {
            cpu_usage_usec: usage.cpu_usage_usec + (cpu_seconds * 1e6) as u64,
            ..usage
        }),
        vcpu: Some(VcpuCounts {
            cycles: vcpu.cycles + cycles as u64,
            instructions: vcpu.instructions + instructions as u64,
            llc_references: vcpu.llc_references,
            llc_misses: vcpu.llc_misses + (instructions * llc_mpki / 1000.0) as u64,
        }),
    }
}
