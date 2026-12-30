use std::time::Duration;

use super::JournalLeaseTimeoutError;
use super::constants::{DEFAULT_JOURNAL_LEASE_TIMEOUT, MAX_JOURNAL_LEASE_TIMEOUT};

/// How long one journal lease call waits for its answer, from send to reply.
///
/// Defaults to [`DEFAULT_JOURNAL_LEASE_TIMEOUT`]. A wait of zero or longer
/// than [`MAX_JOURNAL_LEASE_TIMEOUT`] is refused, never clamped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JournalLeaseTimeout(Duration);

impl JournalLeaseTimeout {
    pub fn new(timeout: Duration) -> Result<Self, JournalLeaseTimeoutError> {
        if timeout.is_zero() {
            return Err(JournalLeaseTimeoutError::Zero);
        }
        if timeout > MAX_JOURNAL_LEASE_TIMEOUT {
            return Err(JournalLeaseTimeoutError::TooLong {
                requested: timeout,
                max: MAX_JOURNAL_LEASE_TIMEOUT,
            });
        }
        Ok(Self(timeout))
    }

    pub const fn get(self) -> Duration {
        self.0
    }
}

impl Default for JournalLeaseTimeout {
    fn default() -> Self {
        Self(DEFAULT_JOURNAL_LEASE_TIMEOUT)
    }
}
