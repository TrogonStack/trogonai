use async_nats::jetstream::context::CreateKeyValueError;
use async_nats::jetstream::kv::{
    CreateError, CreateErrorKind, EntryError, EntryErrorKind, HistoryError, UpdateError, UpdateErrorKind, WatcherError,
};

/// Why the snapshot metadata bucket could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotKvError {
    #[error("snapshot metadata bucket unavailable: {0}")]
    Bucket(#[from] CreateKeyValueError),
    #[error("snapshot metadata read failed: {0}")]
    Entry(#[from] EntryError),
    #[error("snapshot metadata create failed: {0}")]
    Create(#[from] CreateError),
    #[error("snapshot metadata update failed: {0}")]
    Update(#[from] UpdateError),
    #[error("snapshot metadata listing failed: {0}")]
    Listing(#[from] HistoryError),
    #[error("snapshot metadata listing failed: {0}")]
    Key(#[from] WatcherError),
    #[error("snapshot metadata is not valid JSON: {0}")]
    Encoding(#[from] serde_json::Error),
    #[error("snapshot metadata identity mismatch")]
    IdentityMismatch,
    #[error("conflicting snapshot metadata at one capture time")]
    ConflictingMetadata,
    #[error("snapshot metadata CAS retries exhausted")]
    RetriesExhausted,
    #[error("tenant required for shared snapshot metadata")]
    TenantRequired,
}

impl SnapshotKvError {
    /// Whether writing the record again can succeed: the bucket was unavailable or contended rather than the key or
    /// record refused. The client reports an unreachable bucket and a server-side rejection under the same kinds, so
    /// a rejection the server keeps repeating is bounded by the release's delivery limit instead.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Entry(error) => error.kind() != EntryErrorKind::InvalidKey,
            Self::Create(error) => error.kind() != CreateErrorKind::InvalidKey,
            Self::Update(error) => error.kind() != UpdateErrorKind::InvalidKey,
            Self::Bucket(_) | Self::Listing(_) | Self::Key(_) | Self::RetriesExhausted => true,
            Self::Encoding(_) | Self::IdentityMismatch | Self::ConflictingMetadata | Self::TenantRequired => false,
        }
    }
}

#[cfg(test)]
mod tests;
