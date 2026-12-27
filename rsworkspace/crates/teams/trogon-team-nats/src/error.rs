use trogon_decider_nats::{EnsureBucketError, EnsureStreamError, ProtectedHistoryError, SubjectScopeError};

#[derive(Debug, thiserror::Error)]
pub enum TeamStoreError {
    #[error("a team store requires a non-empty tenant")]
    EmptyTenant,
    #[error("invalid membership event scope")]
    Scope(#[from] SubjectScopeError),
    #[error("membership event stream provisioning failed")]
    Stream(#[from] EnsureStreamError),
    #[error("membership snapshot bucket provisioning failed")]
    Bucket(#[from] EnsureBucketError),
    #[error("unsafe membership history configuration: {0}")]
    History(#[from] ProtectedHistoryError),
    #[error("membership event stream settings do not match the tenant and capacity")]
    StreamMismatch,
    #[error("membership snapshot settings do not match the tenant, capacity or retention")]
    SnapshotMismatch,
}
