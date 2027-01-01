use crate::SnapshotDecodeError;

/// A snapshot failed before a session could be created. Keep the concrete state error
/// available to native callers until the guest serializes it.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotRestoreError<E> {
    /// The frame, schema, or encoded payload could not be read.
    #[error("failed to decode snapshot: {0}")]
    DecodeFailed(#[source] SnapshotDecodeError),
    /// The decoded payload violates a state invariant.
    #[error("invalid snapshot state: {0}")]
    InvalidState(#[source] E),
}

impl<E: std::error::Error + 'static> SnapshotRestoreError<E> {
    /// Render the message and ordered causes for the guest boundary.
    pub fn diagnostic(&self) -> crate::ErrorDetails {
        crate::ErrorDetails::from_error(self)
    }
}
