use trogon_decider_nats::JetStreamStoreError;
use trogon_peer::EvolveError;
use trogonai_proto::peers::PeerEventPayloadError;

use super::PeerSubjectError;

#[derive(Debug, thiserror::Error)]
pub enum PeerHistoryError {
    #[error("peer history read failed")]
    Read(#[source] JetStreamStoreError<PeerSubjectError>),
    #[error("peer history exceeds the bounded replay limit")]
    Limit,
    #[error("peer history event decoding failed")]
    Decode(#[source] PeerEventPayloadError),
    #[error("peer history contains an unknown event")]
    UnknownEvent,
    #[error("peer history does not reach its announced high watermark")]
    Incomplete,
    #[error("peer history does not belong to this tenant and peer")]
    Scope,
    #[error("peer history replay failed")]
    Evolve(#[source] EvolveError),
}
