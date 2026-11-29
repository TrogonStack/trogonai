use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::Mutex;

use prometheus::core::{Collector, Desc};
use prometheus::proto::MetricFamily;
use prometheus::{CounterVec, Opts, Registry};
use tracing::warn;

use super::cgroup_usage::CgroupUsage;
use super::lease_telemetry::LeaseTelemetry;
#[cfg(target_os = "linux")]
use super::vcpu_counters::{VcpuCounters, VcpuCounts};

/// Exports per-lease resource signals, read from each lease's jailer cgroup when the
/// metrics endpoint is scraped.
///
/// The jailer puts a lease's VMM in `<cgroup parent>/<lease>/vm`. Nothing is sampled
/// between scrapes, and a released lease stops appearing as soon as its cgroup is removed,
/// so no per-lease state outlives the lease.
pub struct LeaseUsageCollector {
    leases_root: PathBuf,
    descs: Vec<Desc>,
    #[cfg(target_os = "linux")]
    counters: Option<Mutex<VcpuCounters>>,
}

/// Why lease telemetry could not be set up.
#[derive(Debug, thiserror::Error)]
pub enum LeaseUsageError {
    #[error("defining the lease telemetry metrics")]
    Metrics(#[source] prometheus::Error),
    #[error("hardware counters are unavailable on this host; use --lease-telemetry cgroup")]
    HardwareCountersUnavailable(#[source] std::io::Error),
    #[error("hardware counters are only supported on Linux")]
    HardwareCountersUnsupported,
    #[error(
        "hardware counters are only verified on x86_64 Intel, where the kernel's generic cache events count the \
         last-level cache; this host reports {vendor:?}; use --lease-telemetry cgroup"
    )]
    HardwareCountersUnverified { vendor: String },
}

impl LeaseUsageCollector {
    /// A collector over the lease cgroups under `leases_root`, the jailer's cgroup parent
    /// inside the cgroup mount. Returns `None` when `mode` is [`LeaseTelemetry::Off`].
    /// [`LeaseTelemetry::Hardware`] opens a counter group once to fail early on a host
    /// that cannot count.
    pub fn new(leases_root: PathBuf, mode: LeaseTelemetry) -> Result<Option<Self>, LeaseUsageError> {
        if !mode.reads_cgroups() {
            return Ok(None);
        }
        #[cfg(not(target_os = "linux"))]
        if mode.reads_hardware_counters() {
            return Err(LeaseUsageError::HardwareCountersUnsupported);
        }
        let descs = Families::new(mode.reads_hardware_counters())
            .map_err(LeaseUsageError::Metrics)?
            .descs();
        Ok(Some(Self {
            leases_root,
            descs,
            #[cfg(target_os = "linux")]
            counters: open_counters(mode)?,
        }))
    }

    /// Registers a collector for `mode` in `registry`; does nothing for [`LeaseTelemetry::Off`].
    pub fn register(registry: &Registry, leases_root: PathBuf, mode: LeaseTelemetry) -> Result<(), LeaseUsageError> {
        if let Some(collector) = Self::new(leases_root, mode)? {
            registry
                .register(Box::new(collector))
                .map_err(LeaseUsageError::Metrics)?;
        }
        Ok(())
    }

    fn reads_hardware_counters(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.counters.is_some();
        #[cfg(not(target_os = "linux"))]
        false
    }

    /// Every `(lease, cgroup)` under the root that holds a VMM cgroup, in lease order.
    /// Other children of the parent, such as the worker's own subgroup, have no `vm` child.
    /// A parent that does not exist yet holds no leases; any other failure to list it is an
    /// error, so a transient failure is not mistaken for every lease being released.
    fn lease_cgroups(&self) -> std::io::Result<Vec<(String, PathBuf)>> {
        let entries = match std::fs::read_dir(&self.leases_root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        leases_in(entries.map(|entry| entry.map(|entry| (entry.file_name(), entry.path()))))
    }
}

/// The `(lease, vm cgroup)` pairs among a parent's `(name, path)` children, in lease order.
/// An error while listing fails the whole list, so a partial listing is never taken for
/// the set of live leases.
fn leases_in(
    children: impl Iterator<Item = std::io::Result<(std::ffi::OsString, PathBuf)>>,
) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut leases = Vec::new();
    for child in children {
        let (name, path) = child?;
        let cgroup = path.join("vm");
        if let Ok(lease) = name.into_string()
            && is_cgroup(&cgroup)
        {
            leases.push((lease, cgroup));
        }
    }
    leases.sort();
    Ok(leases)
}

#[cfg(target_os = "linux")]
fn open_counters(mode: LeaseTelemetry) -> Result<Option<Mutex<VcpuCounters>>, LeaseUsageError> {
    if !mode.reads_hardware_counters() {
        return Ok(None);
    }
    VcpuCounters::verify_llc_events().map_err(|vendor| LeaseUsageError::HardwareCountersUnverified { vendor })?;
    VcpuCounters::probe().map_err(LeaseUsageError::HardwareCountersUnavailable)?;
    Ok(Some(Mutex::new(VcpuCounters::default())))
}

fn is_cgroup(path: &Path) -> bool {
    path.join("cpu.stat").is_file()
}

impl Collector for LeaseUsageCollector {
    fn desc(&self) -> Vec<&Desc> {
        self.descs.iter().collect()
    }

    fn collect(&self) -> Vec<MetricFamily> {
        let families = match Families::new(self.reads_hardware_counters()) {
            Ok(families) => families,
            Err(error) => {
                warn!(%error, "building lease telemetry metrics failed");
                return Vec::new();
            }
        };
        // Held across discovery and sampling, so overlapping scrapes cannot sample an older
        // lease list after a newer one and close the counters of a lease that just appeared.
        #[cfg(target_os = "linux")]
        let mut counters = self
            .counters
            .as_ref()
            .map(|counters| counters.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let leases = match self.lease_cgroups() {
            Ok(leases) => leases,
            Err(error) => {
                warn!(%error, root = %self.leases_root.display(), "listing lease cgroups failed");
                return Vec::new();
            }
        };
        for (lease, cgroup) in &leases {
            // A lease released during the scrape has no cgroup left to read.
            if let Ok(usage) = CgroupUsage::read(cgroup) {
                families.record_usage(lease, &usage);
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(counters) = counters.as_mut() {
            for (lease, counts) in counters.sample(&leases) {
                families.record_vcpu(&lease, &counts);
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

    #[cfg(target_os = "linux")]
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
