use super::{ReplayLimitExceededError, SnapshotAheadOfStreamError};
use crate::ReadAfterOverflowError;

/// Why recorded history could not be replayed.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError<EvolveError, DecodeError, RestoreError = std::convert::Infallible> {
    /// The snapshot decoded, but could not represent a valid state.
    #[error("invalid command snapshot: {0}")]
    InvalidSnapshot(#[source] RestoreError),
    /// A stored event could not be decoded.
    #[error("command event decoding failed: {0}")]
    Decode(#[source] DecodeError),
    /// A stored event could not be applied to the replayed state.
    #[error("command replay evolution failed: {0}")]
    Evolve(#[source] EvolveError),
    /// The snapshot claims a position newer than the stream can prove.
    #[error("{0}")]
    SnapshotAheadOfStream(#[source] SnapshotAheadOfStreamError),
    /// The next stream position cannot be represented.
    #[error("{0}")]
    ReadAfterOverflow(#[source] ReadAfterOverflowError),
    /// The history exceeded the configured [`crate::ReplayLimit`].
    #[error("{0}")]
    LimitExceeded(#[source] ReplayLimitExceededError),
}
