use trogon_sandbox_contract::{LeaseError, LeaseId, SandboxIdError, SandboxSpecError, TokenError};
use trogon_sandbox_cosign::SnapshotPullError;
use trogon_sandbox_protocol::{AuthorityResourceIdError, GuestUnsupportedError, PrivilegedUnsupportedError};
use trogon_sandbox_providers::{K8sOpsError, K8sProviderError, LeaseSpecError};

use crate::{SnapshotTransferError, VolumeSyncError, WarmPoolError};

/// Why the Kubernetes worker could not carry out a lease operation.
#[derive(Debug, thiserror::Error)]
pub enum K8sWorkerError {
    #[error(transparent)]
    Dispatch(#[from] crate::K8sDispatchError),
    #[error(transparent)]
    Provider(#[from] K8sProviderError),
    #[error(transparent)]
    Ops(#[from] K8sOpsError),
    #[error(transparent)]
    Snapshot(#[from] SnapshotTransferError),
    #[error(transparent)]
    Pull(#[from] SnapshotPullError),
    #[error(transparent)]
    Volume(#[from] VolumeSyncError),
    /// Boxed because `WarmPoolError` alone would push every `K8sWorkerError` past clippy's large-error limit.
    #[error(transparent)]
    WarmPool(Box<WarmPoolError>),
    #[error(transparent)]
    Lease(#[from] LeaseError),
    #[error(transparent)]
    LeaseSpec(#[from] LeaseSpecError),
    #[error(transparent)]
    PrivilegedUnsupported(#[from] PrivilegedUnsupportedError),
    #[error(transparent)]
    GuestUnsupported(#[from] GuestUnsupportedError),
    #[error(transparent)]
    VaultBindingUnsupported(#[from] trogon_sandbox_protocol::VaultBindingUnsupportedError),
    #[error(transparent)]
    Spec(#[from] SandboxSpecError),
    #[error(transparent)]
    SandboxId(#[from] SandboxIdError),
    #[error(transparent)]
    WorkerId(#[from] TokenError),
    #[error(transparent)]
    ResourceId(#[from] AuthorityResourceIdError),
    #[error("no active lease for {0}")]
    NoActiveLease(LeaseId),
    #[error("Kubernetes lease ID is already held by this worker")]
    LeaseAlreadyHeld,
    #[error("Kubernetes cleanup must settle before this lease can be launched again")]
    CleanupPending,
    #[error("warm claim has no confirmed Kubernetes pod UID")]
    WarmClaimWithoutReceipt,
    #[error("a snapshot image names no parent image to restore onto")]
    SnapshotWithoutParentImage,
    #[error("created Kubernetes Job has no ownership receipt")]
    JobWithoutReceipt,
    #[error("command exceeded its deadline; termination is unconfirmed")]
    TerminationUnconfirmed,
    #[error("timeout signal was accepted, but native command completion is unconfirmed")]
    CompletionUnconfirmed,
    #[error("{action} failed (exit {exit_code}): {stderr}")]
    CommandFailed {
        action: &'static str,
        exit_code: i32,
        stderr: String,
    },
}

impl From<WarmPoolError> for K8sWorkerError {
    fn from(error: WarmPoolError) -> Self {
        Self::WarmPool(Box::new(error))
    }
}

impl From<trogon_sandbox_protocol::AttemptLedgerError> for K8sWorkerError {
    fn from(error: trogon_sandbox_protocol::AttemptLedgerError) -> Self {
        Self::Dispatch(crate::K8sDispatchError::Ledger(error))
    }
}

impl trogon_sandbox_protocol::LedgerFailure for K8sWorkerError {
    fn ledger_failure(&self) -> Option<&trogon_sandbox_protocol::AttemptLedgerError> {
        match self {
            Self::Dispatch(crate::K8sDispatchError::Ledger(error)) => Some(error),
            _ => None,
        }
    }
}
