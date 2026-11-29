//! What a session store answers with, apart from the stores that answer with it.
//!
//! Two stores share these, and neither can own them without the other depending on it.

use trogonai_harness_host::private_state::{DurableError, HostFailureError, LockError};

mod constants;
pub use constants::MUTATION_LOCK_WAIT;

/// What deleting the session file found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The file was there and is gone.
    Deleted,
    /// There was nothing to delete.
    Missing,
    /// The name is gone but the removal may not survive a crash.
    ///
    /// Reported rather than treated as success: signing out has to be something
    /// a person can rely on, and a directory whose names have not reached
    /// storage can come back with the session still in it.
    DeletedNotDurable,
}

/// Why the stored session could not be read or changed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The subscription account cannot be represented safely on the wire.
    #[error("the session account is invalid: {0}")]
    InvalidAccountId(trogonai_harness_types::CredentialAccountIdError),
    /// The profile directory is not one a session can be kept in.
    #[error("the profile directory cannot hold a session: {0}")]
    Profile(DurableError),
    /// The auth file is there but could not be read.
    #[error("the stored session could not be read: {0}")]
    Unreadable(HostFailureError),
    /// The auth file was not replaced, so the old session is still stored.
    #[error("the session was not saved: {0}")]
    NotSaved(DurableError),
    /// Somebody else is signing in.
    #[error("another trogonai is changing the stored session: {0}")]
    Locked(LockError),
    /// The auth file could not be removed.
    #[error("the stored session was not removed: {0}")]
    NotRemoved(HostFailureError),
}

impl StoreError {
    /// One word for a trace line.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::InvalidAccountId(_) => "InvalidAccountId",
            Self::Profile(error) | Self::NotSaved(error) => error.name(),
            Self::Unreadable(failure) | Self::NotRemoved(failure) => failure.name(),
            Self::Locked(_) => "Locked",
        }
    }
}
