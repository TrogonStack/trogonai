//! Thresholds measured on a 2-vCPU Firecracker guest (#1618): proof-of-work-shaped loops
//! sat at IPC 0.77–0.86 with LLC MPKI under 0.1 (cache-bound) or IPC 0.03 with LLC MPKI
//! above 220 (memory-hard), while integer, floating-point, sort, in-cache hash map and
//! database-style hash join workloads stayed outside both.

/// Below this many CPUs' worth of use, a window is too idle to classify.
pub(super) const MIN_CPU_RATE: f64 = 0.3;
pub(super) const CACHE_BOUND_MAX_IPC: f64 = 1.0;
pub(super) const CACHE_BOUND_MAX_LLC_MPKI: f64 = 1.0;
pub(super) const MEMORY_HARD_MAX_IPC: f64 = 0.1;
pub(super) const MEMORY_HARD_MIN_LLC_MPKI: f64 = 100.0;
