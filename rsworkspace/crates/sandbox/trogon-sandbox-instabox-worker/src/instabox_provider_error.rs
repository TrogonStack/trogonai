use trogon_sandbox_contract::{SandboxIdError, TokenError};
use trogon_sandbox_protocol::AttemptLedgerError;

use crate::{InstaboxApiError, MachineIdError};

/// A lease or lease operation could not be carried out on InstaBox.
#[derive(Debug, thiserror::Error)]
pub enum InstaboxProviderError {
    #[error(transparent)]
    Api(#[from] InstaboxApiError),
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error("the worker state directory is unusable: {0}")]
    State(#[from] std::io::Error),
    #[error("another worker owns this state directory")]
    StateLocked,
    #[error("invalid worker ownership record: {0}")]
    OwnerRecord(#[from] uuid::Error),
    #[error("invalid worker id: {0}")]
    WorkerId(#[from] TokenError),
    #[error("InstaBox returned an unusable machine id: {0}")]
    MachineId(#[from] MachineIdError),
    #[error("the machine id is not a sandbox id: {0}")]
    SandboxId(#[from] SandboxIdError),
    #[error("the request is unavailable on this worker: {0}")]
    Rejected(&'static str),
    #[error(transparent)]
    VaultBindingUnsupported(#[from] trogon_sandbox_protocol::VaultBindingUnsupportedError),
    #[error("lease already active or worker full")]
    Capacity,
    #[error("lease is not held by this worker")]
    NotHeld,
    #[error("{0}")]
    Backend(&'static str),
    #[error("the machine could not be allocated ({allocation}) or reclaimed")]
    ReclaimFailed {
        allocation: Box<InstaboxProviderError>,
        #[source]
        recovery: Box<InstaboxProviderError>,
    },
    #[error("InstaBox returned an unusable public port URL")]
    PublicPortUrl(#[source] url::ParseError),
    #[error("{0} timed out")]
    TimedOut(&'static str),
    #[error("{0} does not belong to this worker")]
    Foreign(&'static str),
    #[error("cloud create outcome is ambiguous; backend recovery proof is required")]
    Ambiguous,
    #[error("lease is held by a different backend attempt")]
    DifferentAttempt,
}

impl trogon_sandbox_protocol::LedgerFailure for InstaboxProviderError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}
