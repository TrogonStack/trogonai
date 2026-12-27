use trogon_sandbox_contract::{SandboxIdError, TokenError};
use trogon_sandbox_protocol::AttemptLedgerError;

use crate::{Agent37ApiError, GuestCommandError, InstanceIdError, InstanceShapeError};

/// A lease or lease operation could not be carried out on Agent37.
#[derive(Debug, thiserror::Error)]
pub enum Agent37ProviderError {
    #[error(transparent)]
    Api(#[from] Agent37ApiError),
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
    #[error(transparent)]
    Shape(#[from] InstanceShapeError),
    #[error(transparent)]
    Command(#[from] GuestCommandError),
    #[error("Agent37 returned an unusable instance id: {0}")]
    InstanceId(#[from] InstanceIdError),
    #[error("the instance id is not a sandbox id: {0}")]
    SandboxId(#[from] SandboxIdError),
    #[error("the request is unavailable on this worker: {0}")]
    Rejected(&'static str),
    #[error(transparent)]
    VaultBindingUnsupported(#[from] trogon_sandbox_protocol::VaultBindingUnsupportedError),
    #[error("the guest capture wrapper exited with code {0}")]
    GuestCaptureFailed(i32),
    #[error("lease already active or worker full")]
    Capacity,
    #[error("lease is not held by this worker")]
    NotHeld,
    #[error("{0}")]
    Backend(&'static str),
    #[error("Agent37 could not save the instance memory; the instance is asleep without it and boots fresh")]
    MemoryNotSaved {
        #[source]
        cause: Option<Agent37ApiError>,
    },
    #[error("creating the instance failed ({create}) and reclaiming what it may have made failed too")]
    ReclaimFailed {
        create: Agent37ApiError,
        #[source]
        recovery: Box<Agent37ProviderError>,
    },
    #[error("{0} timed out")]
    TimedOut(&'static str),
    #[error("{0} does not belong to this worker")]
    Foreign(&'static str),
    #[error("cloud create outcome is ambiguous; backend recovery proof is required")]
    Ambiguous,
    #[error("lease is held by a different backend attempt")]
    DifferentAttempt,
}

impl trogon_sandbox_protocol::LedgerFailure for Agent37ProviderError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}
