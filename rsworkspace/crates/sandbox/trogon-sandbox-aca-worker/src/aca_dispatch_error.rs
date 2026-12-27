use trogon_sandbox_contract::SandboxIdError;
use trogon_sandbox_protocol::{
    AttemptLedgerError, GuestUnsupportedError, PrivilegedUnsupportedError, VaultBindingUnsupportedError,
};

use crate::{AcaError, WorkerBindingError};

/// Why a targeted dispatch or cleanup could not be served.
#[derive(Debug, thiserror::Error)]
pub enum AcaDispatchError {
    #[error("this worker keeps no dispatch ledger, so it takes no targeted dispatch")]
    NotConfigured,
    #[error("the worker already keeps a dispatch ledger")]
    AlreadyConfigured,
    #[error("a targeted dispatch must name its attempt")]
    Untargeted,
    #[error("the dispatch is addressed to another worker or provider")]
    TargetMismatch,
    #[error("this worker holds another session for the lease")]
    ForeignSession,
    #[error("the cleanup is signed for another tenant than the one holding the session")]
    ForeignTenant,
    #[error(transparent)]
    Bind(#[from] WorkerBindingError),
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error(transparent)]
    Refused(#[from] PrivilegedUnsupportedError),
    #[error(transparent)]
    Guest(#[from] GuestUnsupportedError),
    #[error(transparent)]
    VaultBindingUnsupported(#[from] VaultBindingUnsupportedError),
    #[error(transparent)]
    SandboxId(#[from] SandboxIdError),
    #[error(transparent)]
    Aca(#[from] AcaError),
}

impl trogon_sandbox_protocol::LedgerFailure for AcaDispatchError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}
