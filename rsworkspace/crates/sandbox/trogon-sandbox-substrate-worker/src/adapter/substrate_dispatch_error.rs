use trogon_sandbox_protocol::AttemptLedgerError;

use super::SubstrateError;

/// Why a targeted dispatch or cleanup could not be served.
#[derive(Debug, thiserror::Error)]
pub enum SubstrateDispatchError {
    #[error("this worker keeps no dispatch ledger, so it takes no targeted dispatch")]
    NotConfigured,
    #[error("the worker already keeps a dispatch ledger")]
    AlreadyConfigured,
    #[error("the dispatch ledger belongs to another worker id")]
    ForeignLedger,
    #[error("a targeted dispatch must name its attempt")]
    Untargeted,
    #[error("the dispatch is addressed to another worker or provider")]
    TargetMismatch,
    #[error("the attempt's actor is not held by this worker")]
    NotHeld,
    #[error("the attempt's receipt does not name an actor address")]
    UnreadableReceipt,
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error(transparent)]
    Provider(#[from] SubstrateError),
}

impl trogon_sandbox_protocol::LedgerFailure for SubstrateDispatchError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}
