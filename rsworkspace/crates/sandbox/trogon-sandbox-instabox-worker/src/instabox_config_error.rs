use crate::constants::MAX_LEASES_LIMIT;

/// A worker's settings contradict each other or the platform's limits.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum InstaboxConfigError {
    #[error("max leases must be from 1 to {MAX_LEASES_LIMIT}, not {0}")]
    MaxLeases(usize),
    #[error("the boot timeout must be non-zero")]
    BootTimeout,
}
