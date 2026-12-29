use std::time::Duration;

/// Why a [`SessionLeaseTimeout`](crate::SessionLeaseTimeout) could not be built.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionLeaseTimeoutError {
    #[error("session lease timeout must be greater than zero")]
    Zero,
    #[error("session lease timeout of {requested:?} exceeds the {max:?} maximum")]
    TooLong { requested: Duration, max: Duration },
}
