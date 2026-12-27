use trogon_sandbox_contract::{LeaseError, LeaseId, SandboxIdError};
use trogon_sandbox_protocol::{AttemptLedgerError, LedgerFailure, VaultBindingUnsupportedError};

use crate::vx::VxError;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProviderError {
    #[error(transparent)]
    Api(#[from] VxError),
    #[error(transparent)]
    Native(#[from] trogon_sandbox_protocol::NativeOptionsError),
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error("Virtax allocation evidence I/O failed")]
    Storage(#[from] std::io::Error),
    #[error("Virtax allocation evidence is invalid")]
    Evidence(#[from] serde_json::Error),
    #[error("invalid Virtax sandbox ID")]
    SandboxId(#[from] SandboxIdError),
    #[error(transparent)]
    VaultBindingUnsupported(#[from] VaultBindingUnsupportedError),
    #[error("{0}")]
    Rejected(&'static str),
    #[error("lease is not held by the Virtax worker")]
    NotHeld,
    #[error("Virtax receipt belongs to a different assignment or cluster")]
    AssignmentMismatch,
    #[error("Virtax create outcome is unknown and requires operator reconciliation")]
    UnconfirmedCreate,
    #[error("Virtax worker is shutting down")]
    PlacementClosed,
    #[error("lease already has a Virtax placement")]
    LeaseAlreadyActive,
    #[error("Virtax worker capacity is full")]
    Capacity,
    #[error("Virtax worker requires targeted dispatch with an epoch")]
    Untargeted,
    #[error("Virtax operation is not signed for the held assignment")]
    Unauthorized,
    #[error("Virtax cleanup exceeded its deadline")]
    Deadline,
}

impl LedgerFailure for ProviderError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}

impl ProviderError {
    pub(crate) fn denial(&self, lease: &LeaseId) -> LeaseError {
        match self {
            Self::Rejected(reason) => LeaseError::InvalidSpec {
                reason: (*reason).to_owned(),
            },
            Self::VaultBindingUnsupported(error) => LeaseError::InvalidSpec {
                reason: error.to_string(),
            },
            Self::NotHeld => LeaseError::LeaseNotFound {
                lease_id: lease.clone(),
            },
            Self::Unauthorized => LeaseError::Unauthorized {
                reason: self.to_string(),
            },
            _ => LeaseError::Backend {
                message: self.to_string(),
            },
        }
    }
}
