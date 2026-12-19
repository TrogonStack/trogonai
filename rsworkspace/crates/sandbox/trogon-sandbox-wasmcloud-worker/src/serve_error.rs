use trogon_sandbox_contract::TokenError;
use trogon_sandbox_oci::OciError;
use trogon_sandbox_protocol::AttemptLedgerError;
use trogon_sandbox_protocol::NatsConnectError as ConnectError;

use crate::{
    ArgsError, HostControlError, ImageRetireError, InvokeError, ReconcileError, RunnerArtifactsError, WorkerError,
};

/// Why the worker process could not serve.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The flags do not make sense together.
    #[error(transparent)]
    Args(#[from] ArgsError),
    /// The registry cleanup client could not be built.
    #[error(transparent)]
    Images(#[from] ImageRetireError),
    /// The NATS server could not be reached.
    #[error("failed to connect to NATS at {url}: {source}")]
    Connect {
        url: String,
        #[source]
        source: ConnectError,
    },
    /// The worker id was rejected.
    #[error(transparent)]
    WorkerId(#[from] TokenError),
    /// The dispatch ledger could not be opened.
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error("could not prepare the wasmCloud attempt journal: {0}")]
    AttemptJournal(#[source] std::io::Error),
    /// The control plane could not be reached.
    #[error(transparent)]
    Host(#[from] HostControlError),
    /// The runner components could not be loaded.
    #[error(transparent)]
    Runner(#[from] RunnerArtifactsError),
    /// The invoker could not be built.
    #[error(transparent)]
    Invoker(#[from] InvokeError),
    /// The registry client could not be built.
    #[error(transparent)]
    Registry(#[from] OciError),
    /// Startup reconciliation failed, so the worker does not know what the namespace holds.
    #[error(transparent)]
    Reconcile(#[from] ReconcileError),
    /// The worker loop failed.
    #[error(transparent)]
    Worker(#[from] WorkerError),
}
