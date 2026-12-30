use std::time::Duration;

/// Why a [`JournalLeaseTimeout`](crate::JournalLeaseTimeout) could not be built.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum JournalLeaseTimeoutError {
    #[error("journal lease timeout must be greater than zero")]
    Zero,
    #[error("journal lease timeout of {requested:?} exceeds the {max:?} maximum")]
    TooLong { requested: Duration, max: Duration },
}
