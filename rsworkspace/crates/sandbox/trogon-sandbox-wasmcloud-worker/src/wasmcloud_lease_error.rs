use std::time::Duration;

use trogon_sandbox_contract::SandboxIdError;
use trogon_sandbox_protocol::{AttemptLedgerError, AuthorityResourceIdError};

use crate::ComposeError;
use crate::{
    GuestAdmissionError, GuestSourceError, HostControlError, InvokeError, MemoryCapError, PublishError, ReclaimError,
    SpecAdmissionError,
};

/// Why a lease could not be run to completion.
#[derive(Debug, thiserror::Error)]
pub enum WasmcloudLeaseError {
    #[error(transparent)]
    SandboxId(#[from] SandboxIdError),
    #[error(transparent)]
    Resource(#[from] AuthorityResourceIdError),
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error("this lease still retains a workload from an earlier allocation; settle cleanup before reallocating")]
    StillRetained,
    #[error("this worker already holds {max} leases")]
    AtCapacity { max: u32 },
    #[error("worker admission is closed")]
    ShuttingDown,
    #[error("lease TTL elapsed before the run completed")]
    AttemptDeadline,
    #[error("persisting the attempt image retirement marker failed: {0}")]
    ImageJournal(#[source] std::io::Error),
    #[error(transparent)]
    Spec(#[from] SpecAdmissionError),
    #[error(transparent)]
    Pull(#[from] GuestSourceError),
    #[error(transparent)]
    Guest(#[from] GuestAdmissionError),
    #[error(transparent)]
    MemoryCap(#[from] MemoryCapError),
    #[error(transparent)]
    Compose(#[from] ComposeError),
    #[error(transparent)]
    Publish(#[from] PublishError),
    #[error(transparent)]
    Host(#[from] HostControlError),
    /// The name is held by a workload another attempt owns.
    #[error("workload {0} belongs to another attempt")]
    ForeignWorkload(String),
    #[error("the rendered workload names no ingress host")]
    NoIngressHost,
    #[error("the workload did not run: it is {state}")]
    NotRunning { state: String },
    #[error("the workload did not reach running within {0:?}")]
    StartTimeout(Duration),
    #[error("{0}")]
    Invoke(InvokeError),
    /// The connection failed after the request may have been sent, so the guest may have run. The
    /// run is never repeated.
    #[error("the outcome of the run is unknown and it was not retried: {0}")]
    Ambiguous(InvokeError),
    /// The guest's `run` returned an error.
    #[error("the guest exited with an error")]
    GuestFailed,
    #[error("execution timed out after {0:?}")]
    TimedOut(Duration),
    #[error("lease execution was cancelled")]
    Cancelled,
    #[error("the task that runs the lease ended without an answer")]
    TaskEnded,
    /// The workload could not be confirmed gone, so it still counts against capacity.
    #[error("{cause}{}", .earlier.as_ref().map(|e| format!(" (after: {e})")).unwrap_or_default())]
    Reclaim {
        cause: ReclaimError,
        earlier: Option<String>,
    },
}
