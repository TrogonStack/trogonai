use trogon_sandbox_protocol::AttemptLedgerError;

use crate::{DaytonaApiError, DaytonaProviderError};

/// Why a targeted dispatch or cleanup could not be served.
#[derive(Debug, thiserror::Error)]
pub enum DaytonaDispatchError {
    #[error("this worker keeps no dispatch ledger, so it takes no targeted dispatch")]
    NotConfigured,
    #[error("the worker already keeps a dispatch ledger")]
    AlreadyConfigured,
    #[error("a targeted dispatch must name its attempt")]
    Untargeted,
    #[error("the dispatch is addressed to another worker or provider")]
    TargetMismatch,
    #[error("a sandbox labelled with the attempt is still there after its deletion")]
    SandboxesRemain,
    #[error("this worker holds another sandbox for the lease")]
    ForeignSandbox,
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error(transparent)]
    Provider(#[from] DaytonaProviderError),
    #[error(transparent)]
    Api(#[from] DaytonaApiError),
}

impl trogon_sandbox_protocol::LedgerFailure for DaytonaDispatchError {
    fn ledger_failure(&self) -> Option<&trogon_sandbox_protocol::AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}
