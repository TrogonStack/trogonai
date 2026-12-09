use async_nats::jetstream::context::CreateStreamError;

/// Why the lease release stream could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum LeaseReleaseStreamError {
    #[error("lease release stream unavailable: {0}")]
    Create(#[from] CreateStreamError),
    #[error("lease release stream exists with a retention, storage or subject policy that loses releases")]
    Policy,
}
