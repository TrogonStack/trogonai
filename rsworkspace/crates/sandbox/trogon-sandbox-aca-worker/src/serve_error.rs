use trogon_sandbox_contract::TokenError;
use trogon_sandbox_protocol::AttemptLedgerError;
use trogon_sandbox_protocol::NatsConnectError as ConnectError;

use crate::{AcaDispatchError, WorkerError};

/// Why the worker process could not serve.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The NATS server could not be reached.
    #[error("failed to connect to NATS at {url}: {source}")]
    Connect {
        url: String,
        #[source]
        source: ConnectError,
    },
    /// The generated worker id was rejected.
    #[error(transparent)]
    WorkerId(#[from] TokenError),
    /// The dispatch ledger could not be opened.
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    /// The dispatch ledger could not be attached to the provider.
    #[error(transparent)]
    Dispatch(#[from] AcaDispatchError),
    /// The worker loop failed.
    #[error(transparent)]
    Worker(#[from] WorkerError),
}
