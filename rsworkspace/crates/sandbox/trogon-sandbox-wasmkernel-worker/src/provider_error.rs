use trogon_sandbox_contract::SandboxIdError;
use trogon_sandbox_protocol::{AttemptLedgerError, LedgerFailure};

use crate::commands::CommandError;
use crate::host::HostError;
use crate::lease_dirs_error::LeaseDirsError;
use crate::spec_admission_error::SpecAdmissionError;

/// Why a lease was not granted or not cleaned up.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProviderError {
    #[error(transparent)]
    Spec(#[from] SpecAdmissionError),
    #[error("the dispatch names no worker assignment with an epoch")]
    Untargeted,
    #[error("the worker already runs all the leases it may")]
    Full,
    #[error("the worker is shutting down")]
    ShuttingDown,
    #[error("the lease already belongs to another attempt")]
    LeaseTaken,
    /// The reason can name the operator's files, so a tenant only learns that there is one.
    #[error("the wasmkernel host did not start a sandbox")]
    HostStart(#[source] HostError),
    #[error(transparent)]
    Host(#[from] HostError),
    #[error("working_dir is not a folder and cannot be made one")]
    WorkingDir,
    #[error(transparent)]
    Command(#[from] CommandError),
    #[error(transparent)]
    LeaseDirs(#[from] LeaseDirsError),
    #[error(transparent)]
    SandboxId(#[from] SandboxIdError),
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
}

impl LedgerFailure for ProviderError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}
