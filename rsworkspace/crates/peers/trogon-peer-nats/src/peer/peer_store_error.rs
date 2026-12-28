use async_nats::jetstream;
use trogon_decider_nats::{EnsureBucketError, EnsureStreamError, ProtectedHistoryError};
use trogon_decider_nats::{StreamStoreError, SubjectScopeError};

use super::{PeerSnapshotConfigMismatchError, PeerStreamConfigMismatchError};

#[derive(Debug, thiserror::Error)]
pub enum PeerStoreError {
    #[error("peer store tenant identity is invalid")]
    Tenant(#[from] trogon_peer::PeerValueError),
    #[error("peer event stream provisioning failed: {0}")]
    Stream(#[from] EnsureStreamError),
    #[error("peer snapshot bucket provisioning failed: {0}")]
    Bucket(#[from] EnsureBucketError),
    #[error("peer event stream has unsafe existing configuration: {0}")]
    UnsafeConfig(#[from] PeerStreamConfigMismatchError),
    #[error("peer snapshot bucket has unsafe existing configuration: {0}")]
    UnsafeSnapshotConfig(#[from] PeerSnapshotConfigMismatchError),
    #[error("unsafe peer history configuration: {0}")]
    History(#[from] ProtectedHistoryError),
    #[error("peer event stream settings do not match the tenant and capacity")]
    StreamMismatch,
    #[error("peer snapshot settings do not match the tenant, capacity or retention")]
    SnapshotMismatch,
    #[error("peer event subject configuration failed: {0}")]
    Subject(#[from] PeerSubjectError),
}

#[derive(Debug, thiserror::Error)]
pub enum PeerSubjectError {
    #[error("peer event scope is invalid: {0}")]
    Scope(#[from] SubjectScopeError),
    #[error("peer event subject is invalid: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("cannot inspect peer event history")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("peer event history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<PeerStoreError>),
    #[error("peer event position lookup failed: {0}")]
    Position(#[from] StreamStoreError),
}
