//! Hardware counters on a lease's vCPU threads, opened from the host with
//! `perf_event_open`.
//!
//! A vCPU thread spends most of its time in guest mode, so counting it from the host
//! measures the guest's own work without anything running inside the guest. Counting is
//! restricted to guest user mode: the guest's applications are counted, while the guest
//! kernel and the host's handling of VM exits (in the VMM and the host kernel) are not.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use tracing::warn;

/// Cumulative counts across a lease's vCPU threads, scaled up when the kernel had to
/// multiplex the counters with other events.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VcpuCounts {
    pub(crate) cycles: u64,
    pub(crate) instructions: u64,
    pub(crate) llc_references: u64,
    pub(crate) llc_misses: u64,
}

impl VcpuCounts {
    fn add(&mut self, [cycles, instructions, llc_references, llc_misses]: [u64; EVENTS.len()]) {
        self.cycles = self.cycles.saturating_add(cycles);
        self.instructions = self.instructions.saturating_add(instructions);
        self.llc_references = self.llc_references.saturating_add(llc_references);
        self.llc_misses = self.llc_misses.saturating_add(llc_misses);
    }
}

/// Counter groups for every lease seen on the last sample, keyed by lease and thread id.
#[derive(Default)]
pub(crate) struct VcpuCounters {
    leases: HashMap<String, LeaseThreads>,
}

#[derive(Default)]
struct LeaseThreads {
    counted: HashMap<i32, CounterGroup>,
    /// Totals of threads that are gone, so the lease's sum never goes down.
    retired: VcpuCounts,
    /// Threads whose counters could not be opened, so the failure is logged once.
    refused: HashSet<i32>,
}

impl VcpuCounters {
    /// Whether the kernel's generic cache events count the last-level cache on this host,
    /// which is verified only for x86_64 Intel. On AMD Zen they count L2, and on ARM64 PMUv3
    /// L1D. Returns the CPU vendor otherwise.
    pub(crate) fn verify_llc_events() -> Result<(), String> {
        let vendor = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|cpuinfo| {
                cpuinfo.lines().find_map(|line| {
                    line.strip_prefix("vendor_id")
                        .map(|rest| rest.trim_start_matches([' ', '\t', ':']).to_owned())
                })
            })
            .unwrap_or_else(|| "unknown".to_owned());
        if cfg!(target_arch = "x86_64") && vendor == "GenuineIntel" {
            Ok(())
        } else {
            Err(vendor)
        }
    }

    /// Opens and reads one counter group on the calling thread, so a host without a usable
    /// PMU, or a kernel that forbids counting, is reported when the worker starts.
    pub(crate) fn probe() -> io::Result<()> {
        // SAFETY: gettid takes no arguments and cannot fail.
        let tid = unsafe { libc::gettid() };
        CounterGroup::open(tid)?.read().map(|_| ())
    }

    /// Reads the counters of every lease in `cgroups`, as `(lease, cgroup directory)`.
    /// vCPU threads seen for the first time get counters; leases no longer listed have
    /// theirs closed.
    pub(crate) fn sample(&mut self, cgroups: &[(String, PathBuf)]) -> HashMap<String, VcpuCounts> {
        self.leases
            .retain(|lease, _| cgroups.iter().any(|(listed, _)| listed == lease));
        let mut counts = HashMap::new();
        for (lease, cgroup) in cgroups {
            let Ok(threads) = cgroup_threads(cgroup) else {
                continue;
            };
            let state = self.leases.entry(lease.clone()).or_default();
            let gone: Vec<_> = state
                .counted
                .keys()
                .filter(|tid| !threads.contains(tid))
                .copied()
                .collect();
            for tid in gone {
                if let Some(group) = state.counted.remove(&tid) {
                    state.retired.add(group.totals.scaled);
                }
            }
            state.refused.retain(|tid| threads.contains(tid));
            for tid in threads {
                if state.counted.contains_key(&tid) || state.refused.contains(&tid) || !is_vcpu_thread(tid) {
                    continue;
                }
                match CounterGroup::open(tid) {
                    Ok(group) => {
                        state.counted.insert(tid, group);
                    }
                    Err(error) => {
                        warn!(%lease, tid, %error, "cannot open hardware counters on a vCPU thread");
                        state.refused.insert(tid);
                    }
                }
            }
            let mut total = state.retired;
            for group in state.counted.values_mut() {
                match group.read() {
                    Ok(values) => total.add(values),
                    // A failed read (grouped reads can fail with ENOMEM) keeps what the
                    // thread had counted, so the lease's total does not dip.
                    Err(_) => total.add(group.totals.scaled),
                }
            }
            counts.insert(lease.clone(), total);
        }
        counts
    }
}

fn cgroup_threads(cgroup: &Path) -> io::Result<Vec<i32>> {
    Ok(std::fs::read_to_string(cgroup.join("cgroup.threads"))?
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect())
}

/// Firecracker names each vCPU thread `fc_vcpu <index>`.
fn is_vcpu_thread(tid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{tid}/comm")).is_ok_and(|name| name.starts_with("fc_vcpu"))
}

/// The four events on one thread, scheduled together so their ratios stay consistent.
struct CounterGroup {
    leader: File,
    _members: Vec<OwnedFd>,
    totals: ScaledTotals,
}

impl CounterGroup {
    fn open(tid: i32) -> io::Result<Self> {
        let leader = File::from(open_event(tid, EVENTS[0], None)?);
        let members = EVENTS[1..]
            .iter()
            .map(|&config| open_event(tid, config, Some(&leader)))
            .collect::<io::Result<Vec<_>>>()?;
        // SAFETY: the descriptor is a perf event this group owns; the ioctl takes no pointer.
        let enabled = unsafe { libc::ioctl(leader.as_raw_fd(), PERF_EVENT_IOC_ENABLE as _, PERF_IOC_FLAG_GROUP) };
        if enabled == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            leader,
            _members: members,
            totals: ScaledTotals::default(),
        })
    }

    /// The group's cumulative values in [`EVENTS`] order, each interval scaled by its own
    /// `time_enabled / time_running`, so the totals never go down.
    fn read(&mut self) -> io::Result<[u64; EVENTS.len()]> {
        // PERF_FORMAT_GROUP with both times: nr, time_enabled, time_running, then one value per event.
        let mut buffer = [0_u8; (3 + EVENTS.len()) * 8];
        self.leader.read_exact(&mut buffer)?;
        let mut words = buffer
            .chunks_exact(8)
            .map(|chunk| chunk.try_into().map(u64::from_ne_bytes).unwrap_or(0));
        let (_nr, enabled, running) = (words.next(), words.next().unwrap_or(0), words.next().unwrap_or(0));
        let mut raw = [0_u64; EVENTS.len()];
        for (value, word) in raw.iter_mut().zip(words) {
            *value = word;
        }
        Ok(self.totals.advance(raw, enabled, running))
    }
}

/// Scaled running totals of one counter group.
///
/// Extrapolating the lifetime count as `raw * enabled / running` on every read re-estimates
/// the past: when multiplexing eases, that ratio falls and the total can drop, which a
/// Prometheus counter reads as a reset. Scaling each interval's increase by that interval's
/// own ratio and adding it up keeps the totals monotonic.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ScaledTotals {
    raw: [u64; EVENTS.len()],
    enabled: u64,
    running: u64,
    scaled: [u64; EVENTS.len()],
}

impl ScaledTotals {
    fn advance(&mut self, raw: [u64; EVENTS.len()], enabled: u64, running: u64) -> [u64; EVENTS.len()] {
        let enabled_delta = enabled.saturating_sub(self.enabled);
        let running_delta = running.saturating_sub(self.running);
        for ((scaled, last), now) in self.scaled.iter_mut().zip(&mut self.raw).zip(raw) {
            *scaled = scaled.saturating_add(scale(now.saturating_sub(*last), enabled_delta, running_delta));
            *last = now;
        }
        self.enabled = enabled;
        self.running = running;
        self.scaled
    }
}

/// Extrapolates a count to the whole enabled time when the event ran for only part of it.
fn scale(raw: u64, enabled: u64, running: u64) -> u64 {
    match running {
        0 => 0,
        running if running >= enabled => raw,
        running => u64::try_from(u128::from(raw) * u128::from(enabled) / u128::from(running)).unwrap_or(u64::MAX),
    }
}

fn open_event(tid: i32, config: u64, leader: Option<&File>) -> io::Result<OwnedFd> {
    let attr = PerfEventAttr {
        kind: PERF_TYPE_HARDWARE,
        size: PERF_ATTR_SIZE_VER0,
        config,
        read_format: PERF_FORMAT_TOTAL_TIME_ENABLED | PERF_FORMAT_TOTAL_TIME_RUNNING | PERF_FORMAT_GROUP,
        // Only the leader starts disabled; members follow it once the group is enabled.
        // Guest mode only: the vCPU thread's own host work (VM exit handling in the VMM and
        // the kernel) is excluded, and so is the guest kernel.
        flags: ATTR_EXCLUDE_KERNEL
            | ATTR_EXCLUDE_HV
            | ATTR_EXCLUDE_HOST
            | if leader.is_none() { ATTR_DISABLED } else { 0 },
        ..PerfEventAttr::default()
    };
    let group = leader.map_or(-1, |leader| leader.as_raw_fd());
    // SAFETY: `attr` is a fully initialised perf_event_attr of the size it declares and
    // outlives the call; the other arguments are plain integers.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_perf_event_open,
            &raw const attr,
            tid,
            -1 as libc::c_int,
            group,
            PERF_FLAG_FD_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd =
        libc::c_int::try_from(fd).map_err(|_| io::Error::other("perf_event_open returned an invalid descriptor"))?;
    // SAFETY: the kernel just returned this descriptor and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `struct perf_event_attr` up to `PERF_ATTR_SIZE_VER0`; the kernel treats the fields of
/// later versions as zero.
#[repr(C)]
#[derive(Default)]
struct PerfEventAttr {
    kind: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
}

#[cfg(test)]
mod tests;

mod constants;
use constants::{
    ATTR_DISABLED, ATTR_EXCLUDE_HOST, ATTR_EXCLUDE_HV, ATTR_EXCLUDE_KERNEL, EVENTS, PERF_ATTR_SIZE_VER0,
    PERF_EVENT_IOC_ENABLE, PERF_FLAG_FD_CLOEXEC, PERF_FORMAT_GROUP, PERF_FORMAT_TOTAL_TIME_ENABLED,
    PERF_FORMAT_TOTAL_TIME_RUNNING, PERF_IOC_FLAG_GROUP, PERF_TYPE_HARDWARE,
};
