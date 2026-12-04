/// The leader's event comes first: the group is read through it.
pub(super) const EVENTS: [u64; 4] = [
    PERF_COUNT_HW_CPU_CYCLES,
    PERF_COUNT_HW_INSTRUCTIONS,
    PERF_COUNT_HW_CACHE_REFERENCES,
    PERF_COUNT_HW_CACHE_MISSES,
];

pub(super) const PERF_ATTR_SIZE_VER0: u32 = 64;
const _: () = assert!(std::mem::size_of::<super::PerfEventAttr>() == PERF_ATTR_SIZE_VER0 as usize);

pub(super) const PERF_TYPE_HARDWARE: u32 = 0;
pub(super) const PERF_COUNT_HW_CPU_CYCLES: u64 = 0;
pub(super) const PERF_COUNT_HW_INSTRUCTIONS: u64 = 1;
pub(super) const PERF_COUNT_HW_CACHE_REFERENCES: u64 = 2;
pub(super) const PERF_COUNT_HW_CACHE_MISSES: u64 = 3;

pub(super) const PERF_FORMAT_TOTAL_TIME_ENABLED: u64 = 1 << 0;
pub(super) const PERF_FORMAT_TOTAL_TIME_RUNNING: u64 = 1 << 1;
pub(super) const PERF_FORMAT_GROUP: u64 = 1 << 3;

pub(super) const ATTR_DISABLED: u64 = 1 << 0;
pub(super) const ATTR_EXCLUDE_KERNEL: u64 = 1 << 5;
pub(super) const ATTR_EXCLUDE_HV: u64 = 1 << 6;
pub(super) const ATTR_EXCLUDE_HOST: u64 = 1 << 19;

pub(super) const PERF_FLAG_FD_CLOEXEC: libc::c_ulong = 1 << 3;
/// `_IO('$', 0)`.
pub(super) const PERF_EVENT_IOC_ENABLE: libc::c_ulong = 0x2400;
pub(super) const PERF_IOC_FLAG_GROUP: libc::c_ulong = 1;
