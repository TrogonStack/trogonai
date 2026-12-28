use trogon_decider_nats::{EnsureBucketError, EnsureStreamError, ProtectedHistoryError, SubjectScopeError};
use trogon_team::ChannelError;

#[derive(Debug, thiserror::Error)]
pub enum ChannelStoreError {
    #[error("a channel store requires a non-empty tenant")]
    EmptyTenant,
    #[error("invalid channel event scope")]
    Scope(#[from] SubjectScopeError),
    #[error("channel event stream provisioning failed")]
    Stream(#[from] EnsureStreamError),
    #[error("channel snapshot bucket provisioning failed")]
    Bucket(#[from] EnsureBucketError),
    #[error("unsafe channel history configuration: {0}")]
    History(#[from] ProtectedHistoryError),
    #[error("channel event stream settings do not match the tenant and capacity")]
    StreamMismatch,
    #[error("channel snapshot settings do not match the tenant, capacity or retention")]
    SnapshotMismatch,
    #[error(transparent)]
    Channel(#[from] ChannelError),
}
