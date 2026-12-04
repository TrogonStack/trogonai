//! How a store is configured to run, and what a test may ask it to inject.

use super::failure::FailurePoint;
use super::{DEFAULT_SEGMENT_BYTES, PER_SESSION_PAYLOAD_LIMIT, PROFILE_PAYLOAD_LIMIT};

/// An [`Options`] whose limits or counts do not make sense together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("store options must have nonzero limits with the per-session limit at or under the profile limit")]
pub struct InvalidStoreOptionsError;

/// The name [`InvalidStoreOptionsError`] had before every error type ended in `Error`.
pub type InvalidStoreOptions = InvalidStoreOptionsError;

/// How a store is configured to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Options {
    /// The most one session's own payload may be.
    pub per_session_limit: u64,
    /// The most every session in a profile may add up to.
    pub profile_limit: u64,
    /// How large one journal segment is.
    pub segment_bytes: u64,
    /// Where a test asks the store to fail, if anywhere.
    pub fail_at: Option<FailurePoint>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            per_session_limit: PER_SESSION_PAYLOAD_LIMIT,
            profile_limit: PROFILE_PAYLOAD_LIMIT,
            segment_bytes: DEFAULT_SEGMENT_BYTES,
            fail_at: None,
        }
    }
}

impl Options {
    /// Whether these options make sense together.
    ///
    /// # Errors
    ///
    /// [`InvalidStoreOptionsError`] when a limit is zero, or the per-session limit
    /// is over the profile limit.
    pub const fn validate(&self) -> Result<(), InvalidStoreOptionsError> {
        if self.per_session_limit == 0
            || self.profile_limit == 0
            || self.segment_bytes == 0
            || self.per_session_limit > self.profile_limit
        {
            Err(InvalidStoreOptionsError)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
