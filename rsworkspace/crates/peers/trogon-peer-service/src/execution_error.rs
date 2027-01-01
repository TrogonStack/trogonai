use std::convert::Infallible;
use trogon_decider_runtime::CommandError;
use trogon_peer::EvolveError;
use trogonai_peers_proto::PeerEventPayloadError;

pub type ExecutionError<DecideError, ReadError, AppendError> = CommandError<
    DecideError,
    EvolveError,
    Infallible,
    ReadError,
    AppendError,
    PeerEventPayloadError,
    PeerEventPayloadError,
    PeerEventPayloadError,
    Infallible,
>;
