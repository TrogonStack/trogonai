use async_nats::{PublishError, SubscribeError, UnsubscribeError, client::FlushError};
use trogon_sandbox_protocol::NatsTransferError;

use crate::ProviderError;

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("the worker requires targeted dispatch with signature verification")]
    UnsignedDispatch,
    #[error("invalid lease operation subject")]
    Subject,
    #[error("lease operation does not match its signed body")]
    OperationSignature,
    #[error("lease operation payload and subject identify different leases")]
    LeaseMismatch,
    #[error(transparent)]
    Subscribe(#[from] SubscribeError),
    #[error(transparent)]
    Unsubscribe(#[from] UnsubscribeError),
    #[error(transparent)]
    Flush(#[from] FlushError),
    #[error(transparent)]
    Publish(#[from] PublishError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Transfer(#[from] NatsTransferError),
    #[error(transparent)]
    Provider(#[from] ProviderError),
}
