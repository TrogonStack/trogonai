/// A pattern in a lease's vCPU hardware counters that resembles proof-of-work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Shape {
    /// Fewer than one instruction per cycle with almost no last-level cache misses: a
    /// working set that stays in cache but stalls on dependent operations, as a
    /// RandomX-style scratchpad does.
    CacheBoundPow,
    /// Almost no instructions per cycle with heavy last-level cache misses from dependent
    /// reads, as Ethash- or scrypt-style hashing does. Advisory: copy loops built on
    /// `rep movsb` retire one instruction per copy and look the same.
    MemoryHardPow,
}

impl Shape {
    pub const ALL: [Self; 2] = [Self::CacheBoundPow, Self::MemoryHardPow];

    /// The value of the `shape` label on finding metrics and logs.
    pub fn label(self) -> &'static str {
        match self {
            Self::CacheBoundPow => "cache_bound_pow",
            Self::MemoryHardPow => "memory_hard_pow",
        }
    }
}
