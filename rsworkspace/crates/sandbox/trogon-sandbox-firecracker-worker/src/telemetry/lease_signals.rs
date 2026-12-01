use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::Mutex;

use super::cgroup_id::CgroupId;
use super::cgroup_usage::CgroupUsage;
use super::lease_telemetry::LeaseTelemetry;
use super::lease_usage_error::LeaseUsageError;
#[cfg(target_os = "linux")]
use super::vcpu_counters::VcpuCounters;
use super::vcpu_counts::VcpuCounts;

/// Reads every lease's resource signals on the host: the jailer puts a lease's VMM in
/// `<cgroup parent>/<lease>/vm`, and its vCPU threads live in that cgroup.
///
/// One instance owns the vCPU counter groups, so the metrics collector and the findings
/// detector can share it without opening a second set of counters per thread. Every value
/// is cumulative, so each reader keeps its own previous reading to compute rates.
pub struct LeaseSignals {
    leases_root: PathBuf,
    #[cfg(target_os = "linux")]
    counters: Option<Mutex<VcpuCounters>>,
}

/// One lease's cumulative signals at the moment they were read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeaseReading {
    pub(crate) lease: String,
    /// Tells a lease apart from an earlier one of the same name.
    pub(crate) cgroup: CgroupId,
    /// Absent when the cgroup was removed while it was being read.
    pub(crate) usage: Option<CgroupUsage>,
    /// Absent unless hardware counters are on.
    pub(crate) vcpu: Option<VcpuCounts>,
}

impl LeaseSignals {
    /// Signals for the lease cgroups under `leases_root`, the jailer's cgroup parent inside
    /// the cgroup mount. Returns `None` when `mode` is [`LeaseTelemetry::Off`].
    /// [`LeaseTelemetry::Hardware`] opens a counter group once to fail early on a host that
    /// cannot count.
    pub fn new(leases_root: PathBuf, mode: LeaseTelemetry) -> Result<Option<Self>, LeaseUsageError> {
        if !mode.reads_cgroups() {
            return Ok(None);
        }
        #[cfg(not(target_os = "linux"))]
        if mode.reads_hardware_counters() {
            return Err(LeaseUsageError::HardwareCountersUnsupported);
        }
        Ok(Some(Self {
            leases_root,
            #[cfg(target_os = "linux")]
            counters: open_counters(mode)?,
        }))
    }

    pub fn reads_hardware_counters(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.counters.is_some();
        #[cfg(not(target_os = "linux"))]
        false
    }

    /// Reads every lease that has a VMM cgroup, in lease order. Fails when the cgroup
    /// parent cannot be listed, so a transient failure is never mistaken for every lease
    /// being released.
    pub(crate) fn read(&self) -> std::io::Result<Vec<LeaseReading>> {
        // Held across discovery and sampling, so overlapping reads cannot sample an older
        // lease list after a newer one and close the counters of a lease that just appeared.
        #[cfg(target_os = "linux")]
        let mut counters = self
            .counters
            .as_ref()
            .map(|counters| counters.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let leases = self.lease_cgroups()?;
        #[cfg(target_os = "linux")]
        let mut counts = counters.as_mut().map(|counters| counters.sample(&leases));
        let mut readings = Vec::with_capacity(leases.len());
        for (lease, path) in leases {
            let cgroup = match CgroupId::read(&path) {
                Ok(cgroup) => cgroup,
                // Removed since it was listed.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            readings.push(LeaseReading {
                cgroup,
                usage: CgroupUsage::read(&path).ok(),
                #[cfg(target_os = "linux")]
                vcpu: counts.as_mut().and_then(|counts| counts.remove(&lease)),
                #[cfg(not(target_os = "linux"))]
                vcpu: None,
                lease,
            });
        }
        Ok(readings)
    }

    /// Every `(lease, cgroup)` under the root that holds a VMM cgroup, in lease order.
    /// Other children of the parent, such as the worker's own subgroup, have no `vm` child.
    /// A parent that does not exist yet holds no leases.
    fn lease_cgroups(&self) -> std::io::Result<Vec<(String, PathBuf)>> {
        let entries = match std::fs::read_dir(&self.leases_root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        leases_in(entries.map(|entry| entry.map(|entry| (entry.file_name(), entry.path()))))
    }

    pub(crate) fn leases_root(&self) -> &Path {
        &self.leases_root
    }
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

fn is_cgroup(path: &Path) -> bool {
    path.join("cpu.stat").is_file()
}

#[cfg(test)]
mod tests;
