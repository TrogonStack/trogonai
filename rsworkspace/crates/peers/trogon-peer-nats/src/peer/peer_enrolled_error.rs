use async_nats::jetstream::stream::InfoError;
use trogon_peer::PeerValueError;

use super::PeerStoreError;

#[derive(Debug, thiserror::Error)]
pub enum PeerEnrolledError {
    #[error("cannot inspect peer enrollment subjects")]
    StreamInfo(#[from] InfoError),
    #[error("peer event history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<PeerStoreError>),
    #[error("peer enrollment subject is invalid")]
    Subject,
    #[error("peer enrollment identity is invalid")]
    PeerId(#[from] PeerValueError),
    #[error("peer enrollment listing exceeds the caller bound")]
    Overflow,
}
