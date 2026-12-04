use std::time::Duration;

use super::HoldLimitsError;
use super::constants::{DEFAULT_HOLD_TIMEOUT, DEFAULT_MAX_HELD, DEFAULT_MAX_HELD_BYTES, MAX_HOLD_TIMEOUT};

/// How many requests may be held, with how much body kept in memory, and for
/// how long.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct HoldLimits {
    timeout: Duration,
    max_held: usize,
    max_held_bytes: usize,
}

impl Default for HoldLimits {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_HOLD_TIMEOUT,
            max_held: DEFAULT_MAX_HELD,
            max_held_bytes: DEFAULT_MAX_HELD_BYTES,
        }
    }
}

impl HoldLimits {
    pub fn new(timeout: Duration, max_held: usize, max_held_bytes: usize) -> Result<Self, HoldLimitsError> {
        if timeout.is_zero() || timeout > MAX_HOLD_TIMEOUT {
            return Err(HoldLimitsError::Timeout);
        }
        if max_held == 0 {
            return Err(HoldLimitsError::NoHolds);
        }
        Ok(Self {
            timeout,
            max_held,
            max_held_bytes,
        })
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn max_held(&self) -> usize {
        self.max_held
    }

    pub fn max_held_bytes(&self) -> usize {
        self.max_held_bytes
    }
}
