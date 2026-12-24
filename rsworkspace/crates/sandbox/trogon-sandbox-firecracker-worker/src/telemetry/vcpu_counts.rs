/// Cumulative hardware counts across a lease's vCPU threads, in guest user mode, scaled up
/// when the kernel had to multiplex the counters with other events.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VcpuCounts {
    pub(crate) cycles: u64,
    pub(crate) instructions: u64,
    pub(crate) llc_references: u64,
    pub(crate) llc_misses: u64,
}
