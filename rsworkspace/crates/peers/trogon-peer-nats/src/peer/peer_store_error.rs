use trogon_decider_nats::{EnsureBucketError, EnsureStreamError, ProtectedHistoryError};

#[derive(Debug, thiserror::Error)]
pub enum PeerStoreError {
    #[error("peer store tenant identity is invalid")]
    Tenant(#[from] trogon_peer::PeerValueError),
    #[error("peer event stream provisioning failed: {0}")]
    Stream(#[from] EnsureStreamError),
    #[error("peer snapshot bucket provisioning failed: {0}")]
    Bucket(#[from] EnsureBucketError),
    #[error("unsafe peer history configuration: {0}")]
    History(#[from] ProtectedHistoryError),
    #[error("peer event stream settings do not match the tenant and capacity")]
    StreamMismatch,
    #[error("peer snapshot settings do not match the tenant, capacity or retention")]
    SnapshotMismatch,
    #[error("peer event subject configuration failed: {0}")]
    Subject(#[from] super::PeerSubjectError),
}
