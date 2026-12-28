use trogon_decider_nats::{EnsureBucketError, EnsureStreamError, ProtectedHistoryError, SubjectScopeError};

#[derive(Debug, thiserror::Error)]
pub enum WorkflowStoreError {
    #[error("a workflow store requires a non-empty tenant")]
    EmptyTenant,
    #[error("invalid workflow event scope")]
    Scope(#[from] SubjectScopeError),
    #[error("workflow event stream provisioning failed")]
    Stream(#[from] EnsureStreamError),
    #[error("workflow snapshot bucket provisioning failed")]
    Bucket(#[from] EnsureBucketError),
    #[error("unsafe workflow history configuration: {0}")]
    History(#[from] ProtectedHistoryError),
    #[error("workflow event stream settings do not match the tenant and capacity")]
    StreamMismatch,
    #[error("workflow snapshot settings do not match the tenant, capacity or retention")]
    SnapshotMismatch,
}
