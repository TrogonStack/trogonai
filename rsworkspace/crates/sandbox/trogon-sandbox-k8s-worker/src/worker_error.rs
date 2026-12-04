use async_nats::SubscribeError;
use trogon_sandbox_protocol::{AuthorityModeError, TerminalReplayBytesError};

/// Why the worker loop could not start.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("could not confirm worker subscriptions: {0}")]
    Flush(#[from] async_nats::client::FlushError),
    /// The authority mode named in the environment is not valid.
    #[error(transparent)]
    Authority(#[from] AuthorityModeError),
    /// The terminal replay size named in the environment is not valid.
    #[error(transparent)]
    TerminalReplayBytes(#[from] TerminalReplayBytesError),
    /// A dispatch or verb subscription could not be created.
    #[error("failed to subscribe: {0}")]
    Subscribe(#[from] SubscribeError),
}
