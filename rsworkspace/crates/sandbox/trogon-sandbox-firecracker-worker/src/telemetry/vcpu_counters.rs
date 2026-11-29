//! Hardware counters on a lease's vCPU threads, opened from the host with
//! `perf_event_open`.
//!
//! A vCPU thread spends its time in guest mode, so counting it from the host measures the
//! guest's own work without anything running inside the guest. Counting is restricted to
//! user mode: the guest's applications are counted, while the guest kernel and the host
//! kernel's handling of VM exits are not.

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
    /// Threads whose counters could not be opened, so the failure is logged once.
    refused: HashSet<i32>,
}

impl VcpuCounters {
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
            state.counted.retain(|tid, _| threads.contains(tid));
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
            let mut total = VcpuCounts::default();
            for group in state.counted.values_mut() {
                if let Ok(values) = group.read() {
                    total.add(values);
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

/// The leader's event comes first: the group is read through it.
const EVENTS: [u64; 4] = [
    PERF_COUNT_HW_CPU_CYCLES,
    PERF_COUNT_HW_INSTRUCTIONS,
    PERF_COUNT_HW_CACHE_REFERENCES,
    PERF_COUNT_HW_CACHE_MISSES,
];

/// The four events on one thread, scheduled together so their ratios stay consistent.
struct CounterGroup {
    leader: File,
    _members: Vec<OwnedFd>,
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
        })
    }

    /// The group's values in [`EVENTS`] order, scaled by `time_enabled / time_running`.
    fn read(&mut self) -> io::Result<[u64; EVENTS.len()]> {
        // PERF_FORMAT_GROUP with both times: nr, time_enabled, time_running, then one value per event.
        let mut buffer = [0_u8; (3 + EVENTS.len()) * 8];
        self.leader.read_exact(&mut buffer)?;
        let mut words = buffer
            .chunks_exact(8)
            .map(|chunk| chunk.try_into().map(u64::from_ne_bytes).unwrap_or(0));
        let (_nr, enabled, running) = (words.next(), words.next().unwrap_or(0), words.next().unwrap_or(0));
        let mut values = [0_u64; EVENTS.len()];
        for (value, raw) in values.iter_mut().zip(words) {
            *value = scale(raw, enabled, running);
        }
        Ok(values)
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
        flags: ATTR_EXCLUDE_KERNEL | ATTR_EXCLUDE_HV | if leader.is_none() { ATTR_DISABLED } else { 0 },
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

const PERF_ATTR_SIZE_VER0: u32 = 64;
const _: () = assert!(std::mem::size_of::<PerfEventAttr>() == PERF_ATTR_SIZE_VER0 as usize);

const PERF_TYPE_HARDWARE: u32 = 0;
const PERF_COUNT_HW_CPU_CYCLES: u64 = 0;
const PERF_COUNT_HW_INSTRUCTIONS: u64 = 1;
const PERF_COUNT_HW_CACHE_REFERENCES: u64 = 2;
const PERF_COUNT_HW_CACHE_MISSES: u64 = 3;

const PERF_FORMAT_TOTAL_TIME_ENABLED: u64 = 1 << 0;
const PERF_FORMAT_TOTAL_TIME_RUNNING: u64 = 1 << 1;
const PERF_FORMAT_GROUP: u64 = 1 << 3;

const ATTR_DISABLED: u64 = 1 << 0;
const ATTR_EXCLUDE_KERNEL: u64 = 1 << 5;
const ATTR_EXCLUDE_HV: u64 = 1 << 6;

const PERF_FLAG_FD_CLOEXEC: libc::c_ulong = 1 << 3;
/// `_IO('$', 0)`.
const PERF_EVENT_IOC_ENABLE: libc::c_ulong = 0x2400;
const PERF_IOC_FLAG_GROUP: libc::c_ulong = 1;

#[cfg(test)]
mod tests;
