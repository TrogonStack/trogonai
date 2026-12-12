use std::num::{NonZeroU64, NonZeroUsize};

#[derive(Clone, Copy, Debug)]
pub struct MachineLimits {
    pub memory_bytes: NonZeroUsize,
    pub fuel_per_operation: NonZeroU64,
}
