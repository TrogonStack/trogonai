use std::time::Duration;

use super::SessionLeaseTimeoutError;
use super::constants::{DEFAULT_SESSION_LEASE_TIMEOUT, MAX_SESSION_LEASE_TIMEOUT};

/// How long one Session lease call waits for its answer, from send to reply.
///
/// Defaults to [`DEFAULT_SESSION_LEASE_TIMEOUT`]. A wait of zero or longer
/// than [`MAX_SESSION_LEASE_TIMEOUT`] is refused, never clamped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionLeaseTimeout(Duration);

impl SessionLeaseTimeout {
    pub fn new(timeout: Duration) -> Result<Self, SessionLeaseTimeoutError> {
        if timeout.is_zero() {
            return Err(SessionLeaseTimeoutError::Zero);
        }
        if timeout > MAX_SESSION_LEASE_TIMEOUT {
            return Err(SessionLeaseTimeoutError::TooLong {
                requested: timeout,
                max: MAX_SESSION_LEASE_TIMEOUT,
            });
        }
        Ok(Self(timeout))
    }

    pub const fn get(self) -> Duration {
        self.0
    }
}

impl Default for SessionLeaseTimeout {
    fn default() -> Self {
        Self(DEFAULT_SESSION_LEASE_TIMEOUT)
    }
}
