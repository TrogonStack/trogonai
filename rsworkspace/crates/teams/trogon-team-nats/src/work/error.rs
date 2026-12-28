use trogon_decider_nats::{EnsureBucketError, EnsureStreamError, ProtectedHistoryError, SubjectScopeError};

#[derive(Debug, thiserror::Error)]
pub enum WorkStoreError {
    #[error("a work store requires a non-empty tenant")]
    EmptyTenant,
    #[error("invalid work event scope")]
    Scope(#[from] SubjectScopeError),
    #[error("work event stream provisioning failed")]
    Stream(#[from] EnsureStreamError),
    #[error("work snapshot bucket provisioning failed")]
    Bucket(#[from] EnsureBucketError),
    #[error("unsafe work history configuration: {0}")]
    History(#[from] ProtectedHistoryError),
    #[error("work event stream settings do not match the tenant and capacity")]
    StreamMismatch,
    #[error("work snapshot settings do not match the tenant, capacity or retention")]
    SnapshotMismatch,
}
