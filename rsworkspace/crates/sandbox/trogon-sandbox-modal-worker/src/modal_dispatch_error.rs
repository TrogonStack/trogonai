use trogon_sandbox_protocol::{AttemptLedgerError, ProviderError};

use crate::{ModalApiError, ModalProviderError};

/// Why a targeted dispatch or cleanup could not be served.
#[derive(Debug, thiserror::Error)]
pub enum ModalDispatchError {
    #[error("this worker keeps no dispatch ledger, so it takes no targeted dispatch")]
    NotConfigured,
    #[error("the worker already keeps a dispatch ledger")]
    AlreadyConfigured,
    #[error("a targeted dispatch must name its attempt")]
    Untargeted,
    #[error("the dispatch is addressed to another worker or provider")]
    TargetMismatch,
    #[error("this worker holds another sandbox for the lease")]
    ForeignSandbox,
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error(transparent)]
    Launch(#[from] ProviderError),
    #[error(transparent)]
    Provider(#[from] ModalProviderError),
    #[error(transparent)]
    Api(#[from] ModalApiError),
}

impl trogon_sandbox_protocol::LedgerFailure for ModalDispatchError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}
