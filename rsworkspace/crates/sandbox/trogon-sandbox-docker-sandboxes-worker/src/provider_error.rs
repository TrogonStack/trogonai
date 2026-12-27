use trogon_sandbox_contract::{SandboxIdError, TokenError};
use trogon_sandbox_protocol::{
    AttemptLedgerError, GuestUnsupportedError, LedgerFailure, PrivilegedUnsupportedError, ResourceUnsupportedError,
};

use crate::api::ApiError;

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error("Docker Sandboxes refused creation: {0}")]
    CreateRejected(ApiError),
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error(transparent)]
    SandboxId(#[from] SandboxIdError),
    #[error(transparent)]
    WorkerId(#[from] TokenError),
    #[error("Docker Sandboxes state is unavailable: {0}")]
    State(#[from] std::io::Error),
    #[error("Docker Sandboxes state belongs to a different configured account")]
    CustodyMismatch,
    #[error("this Docker Sandboxes worker cannot serve the request: {0}")]
    Unsupported(&'static str),
    #[error(transparent)]
    PrivilegedUnsupported(#[from] PrivilegedUnsupportedError),
    #[error(transparent)]
    GuestUnsupported(#[from] GuestUnsupportedError),
    #[error(transparent)]
    VaultBindingUnsupported(#[from] trogon_sandbox_protocol::VaultBindingUnsupportedError),
    #[error(transparent)]
    ResourceUnsupported(#[from] ResourceUnsupportedError),
    #[error("Docker Sandboxes cannot enforce a cumulative CPU budget of {cpu_seconds} seconds")]
    CpuBudgetUnsupported { cpu_seconds: u32 },
    #[error("a targeted Docker Sandboxes dispatch with a lease epoch is required")]
    NoTarget,
    #[error("this Docker Sandboxes worker is at capacity")]
    Capacity,
    #[error("a different attempt already holds this lease")]
    DifferentAttempt,
    #[error("lease operation does not name the current Docker Sandboxes assignment")]
    OperationScope,
    #[error("this Docker Sandboxes worker does not hold a ready lease")]
    NotRunning,
    #[error("the lease was cancelled before Docker Sandboxes creation")]
    CreateCancelled,
    #[error("Docker Sandboxes did not start the sandbox")]
    BootFailed,
    #[error("Docker Sandboxes did not start the sandbox before the boot deadline")]
    BootTimedOut,
    #[error("Docker Sandboxes create may have succeeded, but the sandbox could not yet be located")]
    AmbiguousCreate,
    #[error("Docker Sandboxes has not confirmed deletion")]
    DeletionUnconfirmed,
    #[error("Docker Sandboxes has unresolved cleanup work")]
    CleanupUnconfirmed,
}

impl LedgerFailure for ProviderError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}
