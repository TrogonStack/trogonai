/// Default output size when `GUEST_BYTES` is unset (1 MiB).
pub(crate) const DEFAULT_BYTES: usize = 1 << 20;

/// Memory growth ceiling for `mem` mode, in MiB.
pub(crate) const MEM_LIMIT_MIB: usize = 512;

/// Monotonic nanoseconds `spin8` mode spins for.
pub(crate) const SPIN_NANOS: u64 = 8_000_000_000;
