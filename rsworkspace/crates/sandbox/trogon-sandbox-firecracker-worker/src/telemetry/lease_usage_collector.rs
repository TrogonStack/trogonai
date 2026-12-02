use std::path::PathBuf;
use std::sync::Arc;

use prometheus::core::{Collector, Desc};
use prometheus::proto::MetricFamily;
use prometheus::{CounterVec, Opts, Registry};
use tracing::warn;

use super::cgroup_usage::CgroupUsage;
use super::lease_signals::LeaseSignals;
use super::lease_telemetry::LeaseTelemetry;
use super::lease_usage_error::LeaseUsageError;
use super::vcpu_counts::VcpuCounts;

/// Exports per-lease resource signals, read through [`LeaseSignals`] when the metrics
/// endpoint is scraped.
///
/// Nothing is sampled between scrapes, and a released lease stops appearing as soon as its
/// cgroup is removed, so no per-lease state outlives the lease.
pub struct LeaseUsageCollector {
    signals: Arc<LeaseSignals>,
    descs: Vec<Desc>,
}

impl LeaseUsageCollector {
    pub fn new(signals: Arc<LeaseSignals>) -> Result<Self, LeaseUsageError> {
        let descs = Families::new(signals.reads_hardware_counters())
            .map_err(LeaseUsageError::Metrics)?
            .descs();
        Ok(Self { signals, descs })
    }

    /// Registers a collector for `mode` in `registry` and returns the signals it reads, so
    /// other consumers can share them. Does nothing for [`LeaseTelemetry::Off`].
    pub fn register(
        registry: &Registry,
        leases_root: PathBuf,
        mode: LeaseTelemetry,
    ) -> Result<Option<Arc<LeaseSignals>>, LeaseUsageError> {
        let Some(signals) = LeaseSignals::new(leases_root, mode)?.map(Arc::new) else {
            return Ok(None);
        };
        registry
            .register(Box::new(Self::new(Arc::clone(&signals))?))
            .map_err(LeaseUsageError::Metrics)?;
        Ok(Some(signals))
    }
}

impl Collector for LeaseUsageCollector {
    fn desc(&self) -> Vec<&Desc> {
        self.descs.iter().collect()
    }

    fn collect(&self) -> Vec<MetricFamily> {
        let families = match Families::new(self.signals.reads_hardware_counters()) {
            Ok(families) => families,
            Err(error) => {
                warn!(%error, "building lease telemetry metrics failed");
                return Vec::new();
            }
        };
        let readings = match self.signals.read() {
            Ok(readings) => readings,
            Err(error) => {
                warn!(%error, root = %self.signals.leases_root().display(), "listing lease cgroups failed");
                return Vec::new();
            }
        };
        for reading in readings {
            if let Some(usage) = &reading.usage {
                families.record_usage(&reading.lease, usage);
            }
            if let Some(counts) = &reading.vcpu {
                families.record_vcpu(&reading.lease, counts);
            }
        }
        families.collect()
    }
}

/// The metric families of one scrape, built fresh so a lease that is gone leaves no series.
struct Families {
    cpu_usage: CounterVec,
    cpu_throttled: CounterVec,
    cpu_stalled: CounterVec,
    memory_stalled: CounterVec,
    vcpu: Option<VcpuFamilies>,
}

struct VcpuFamilies {
    cycles: CounterVec,
    instructions: CounterVec,
    llc_references: CounterVec,
    llc_misses: CounterVec,
}

fn counter(name: &str, help: &str, labels: &[&str]) -> prometheus::Result<CounterVec> {
    CounterVec::new(Opts::new(name, help), labels)
}

impl Families {
    fn new(hardware: bool) -> prometheus::Result<Self> {
        Ok(Self {
            cpu_usage: counter(
                "sandbox_firecracker_lease_cpu_usage_seconds_total",
                "CPU time used by the lease's VMM cgroup",
                &[LEASE],
            )?,
            cpu_throttled: counter(
                "sandbox_firecracker_lease_cpu_throttled_seconds_total",
                "Time the lease's VMM cgroup was held back by its cpu.max limit",
                &[LEASE],
            )?,
            cpu_stalled: counter(
                "sandbox_firecracker_lease_cpu_pressure_stalled_seconds_total",
                "Time some of the lease's threads waited for a CPU (PSI some)",
                &[LEASE],
            )?,
            memory_stalled: counter(
                "sandbox_firecracker_lease_memory_pressure_stalled_seconds_total",
                "Time the lease's threads stalled on memory (PSI), by share: some or full",
                &[LEASE, SHARE],
            )?,
            vcpu: hardware.then(VcpuFamilies::new).transpose()?,
        })
    }

    fn all(&self) -> Vec<&CounterVec> {
        let mut all = vec![
            &self.cpu_usage,
            &self.cpu_throttled,
            &self.cpu_stalled,
            &self.memory_stalled,
        ];
        if let Some(vcpu) = &self.vcpu {
            all.extend([&vcpu.cycles, &vcpu.instructions, &vcpu.llc_references, &vcpu.llc_misses]);
        }
        all
    }

    fn descs(&self) -> Vec<Desc> {
        self.all()
            .into_iter()
            .flat_map(|family| family.desc().into_iter().cloned())
            .collect()
    }

    fn record_usage(&self, lease: &str, usage: &CgroupUsage) {
        set(&self.cpu_usage, &[lease], Some(usage.cpu_usage_usec));
        set(&self.cpu_throttled, &[lease], Some(usage.cpu_throttled_usec));
        set(&self.cpu_stalled, &[lease], usage.cpu_some_stalled_usec);
        set(&self.memory_stalled, &[lease, "some"], usage.memory_some_stalled_usec);
        set(&self.memory_stalled, &[lease, "full"], usage.memory_full_stalled_usec);
    }

    fn record_vcpu(&self, lease: &str, counts: &VcpuCounts) {
        if let Some(vcpu) = &self.vcpu {
            vcpu.cycles.with_label_values(&[lease]).inc_by(counts.cycles as f64);
            vcpu.instructions
                .with_label_values(&[lease])
                .inc_by(counts.instructions as f64);
            vcpu.llc_references
                .with_label_values(&[lease])
                .inc_by(counts.llc_references as f64);
            vcpu.llc_misses
                .with_label_values(&[lease])
                .inc_by(counts.llc_misses as f64);
        }
    }

    fn collect(&self) -> Vec<MetricFamily> {
        self.all().into_iter().flat_map(|family| family.collect()).collect()
    }
}

impl VcpuFamilies {
    fn new() -> prometheus::Result<Self> {
        Ok(Self {
            cycles: counter(
                "sandbox_firecracker_lease_vcpu_cycles_total",
                "CPU cycles spent in guest user mode on the lease's vCPU threads",
                &[LEASE],
            )?,
            instructions: counter(
                "sandbox_firecracker_lease_vcpu_instructions_total",
                "Instructions retired in guest user mode on the lease's vCPU threads",
                &[LEASE],
            )?,
            llc_references: counter(
                "sandbox_firecracker_lease_vcpu_llc_references_total",
                "Last-level cache references from guest user mode on the lease's vCPU threads",
                &[LEASE],
            )?,
            llc_misses: counter(
                "sandbox_firecracker_lease_vcpu_llc_misses_total",
                "Last-level cache misses from guest user mode on the lease's vCPU threads",
                &[LEASE],
            )?,
        })
    }
}

/// Sets a fresh counter to a cumulative total in microseconds, as seconds.
fn set(family: &CounterVec, labels: &[&str], usec: Option<u64>) {
    if let Some(usec) = usec {
        family.with_label_values(labels).inc_by(usec as f64 / 1e6);
    }
}

#[cfg(test)]
mod tests;

mod constants;
use constants::{LEASE, SHARE};
