use trogon_sandbox_contract::{LeaseError, LeaseId, SandboxIdError};
use trogon_sandbox_protocol::{
    AttemptLedgerError, LedgerFailure, ResourceUnsupportedError, VaultBindingUnsupportedError,
};

use crate::api::ApiError;
use crate::evidence_error::EvidenceError;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProviderError {
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error(transparent)]
    Evidence(#[from] EvidenceError),
    #[error("invalid Celesto sandbox ID")]
    SandboxId(#[from] SandboxIdError),
    #[error("{0}")]
    Rejected(&'static str),
    #[error(transparent)]
    ResourceUnsupported(#[from] ResourceUnsupportedError),
    #[error(transparent)]
    VaultBindingUnsupported(#[from] VaultBindingUnsupportedError),
    #[error("lease is not held by the Celesto worker")]
    NotHeld,
    #[error("provider receipt belongs to a different assignment")]
    AssignmentMismatch,
    #[error("Celesto returned a computer with different launch settings")]
    WrongSettings,
    #[error("Celesto computer did not reach the requested state")]
    Lifecycle,
    #[error("Celesto allocation has no exact computer receipt and needs operator reconciliation")]
    UnboundAllocation,
    #[error(
        "Celesto create outcome is unconfirmed for idempotency key {idempotency_key}; exact computer ownership needs operator reconciliation using the worker's durable evidence"
    )]
    UnconfirmedCreate { idempotency_key: String },
    #[error("Celesto hid the exact computer without confirming deletion")]
    UnconfirmedDeletion,
    #[allow(dead_code)]
    #[error("Celesto accepted the lifecycle transition but its resulting state was not confirmed")]
    TransitionUnconfirmed,
    #[error("Celesto worker is shutting down and no longer accepts placements")]
    PlacementClosed,
    #[error("lease already has an active Celesto placement")]
    LeaseAlreadyActive,
    #[error("Celesto worker capacity is full")]
    Capacity,
    #[error("Celesto worker requires targeted dispatch")]
    Untargeted,
    #[error("Celesto operation is not signed for the held assignment")]
    Unauthorized,
    #[error("Celesto lifecycle operation did not settle before its deadline")]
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
    pub(crate) fn is_transition_unconfirmed(&self) -> bool {
        matches!(self, Self::TransitionUnconfirmed)
    }

    pub(crate) fn denial(&self, lease: &LeaseId) -> LeaseError {
        match self {
            Self::Rejected(reason) => LeaseError::InvalidSpec {
                reason: (*reason).to_owned(),
            },
            Self::ResourceUnsupported(_) => LeaseError::InvalidSpec {
                reason: self.to_string(),
            },
            Self::NotHeld => LeaseError::LeaseNotFound {
                lease_id: lease.clone(),
            },
            Self::Unauthorized => LeaseError::Unauthorized {
                reason: self.to_string(),
            },
            Self::TransitionUnconfirmed => LeaseError::Backend {
                message: self.to_string(),
            },
            _ => LeaseError::Backend {
                message: self.to_string(),
            },
        }
    }
}
