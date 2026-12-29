use trogon_decider_nats::{EnsureBucketError, EnsureStreamError, ProtectedHistoryError, SubjectScopeError};

#[derive(Debug, thiserror::Error)]
pub enum RolePolicyStoreError {
    #[error("a role-policy store requires a non-empty tenant")]
    EmptyTenant,
    #[error("invalid role-policy event scope")]
    Scope(#[from] SubjectScopeError),
    #[error("role-policy event stream provisioning failed")]
    Stream(#[from] EnsureStreamError),
    #[error("role-policy snapshot bucket provisioning failed")]
    Bucket(#[from] EnsureBucketError),
    #[error("unsafe role-policy history configuration: {0}")]
    History(#[from] ProtectedHistoryError),
    #[error("role-policy event stream settings do not match the tenant and capacity")]
    StreamMismatch,
    #[error("role-policy snapshot settings do not match the tenant, capacity or retention")]
    SnapshotMismatch,
}
