use trogon_sandbox_contract::LeaseError;

use crate::active_lease::ActiveLeaseStoreError;
use crate::drive_store::DriveStoreError;
use crate::idempotency::IdempotencyStoreError;
use crate::operations::OperationsError;
use crate::quota::QuotaStoreError;
use crate::resolved_digest::ResolvedDigestError;
use crate::usage_store::UsageStoreError;

/// Why a step of a targeted dispatch, or of tearing one down, failed.
#[derive(Debug, thiserror::Error)]
pub enum DispatchTransactionError {
    #[error("lease has no dispatch attempt")]
    MissingAttempt,
    #[error("credential policy revoke: {0}")]
    CredentialPolicyRevoke(#[from] trogon_sandbox_credential_broker::PolicyStoreError),
    #[error("target worker missing")]
    MissingTargetWorker,
    #[error("lease changed during update")]
    LeaseChanged,
    #[error("dispatch preparation was fenced by cleanup")]
    PreparationFenced,
    #[error("credential policy commit failed: {message}")]
    CredentialPolicy { message: String },
    #[error("operation claim was taken over; the lease was left alone")]
    OperationClaimLost,
    #[error("cleanup attempt identity changed")]
    CleanupIdentityChanged,
    #[error("cleanup lost its attempt transition")]
    CleanupTransitionLost,
    #[error("cleanup completion lost its attempt transition")]
    CleanupCompletionLost,
    #[error("provider did not confirm exact attempt teardown and intent")]
    TeardownUnconfirmed,
    /// The worker refused the cleanup on authority grounds instead of answering it, so nothing was torn down. The
    /// lease stays Cancelling and the reconciler asks again with a fresh signature.
    #[error("worker refused the cleanup ({code}): {message}")]
    CleanupRefused { code: String, message: String },
    /// The worker answered the cleanup for this attempt with `outcome=failed`, so the sandbox may still be running.
    /// The lease stays Cancelling and the reconciler asks again.
    #[error("worker failed the cleanup: {message}")]
    CleanupFailed { message: String },
    #[error("{message}")]
    Bus { message: String },
    #[error("{message}")]
    SnapshotPin { message: String },
    #[error(transparent)]
    Lease(#[from] LeaseError),
    #[error(transparent)]
    ActiveLease(#[from] ActiveLeaseStoreError),
    #[error(transparent)]
    Idempotency(#[from] IdempotencyStoreError),
    #[error(transparent)]
    Drive(#[from] DriveStoreError),
    #[error(transparent)]
    Quota(#[from] QuotaStoreError),
    #[error(transparent)]
    ResolvedDigest(#[from] ResolvedDigestError),
    #[error(transparent)]
    Usage(#[from] UsageStoreError),
    #[error(transparent)]
    Operations(#[from] OperationsError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl DispatchTransactionError {
    pub(super) fn bus(error: impl std::fmt::Display) -> Self {
        Self::Bus {
            message: error.to_string(),
        }
    }

    pub(super) fn snapshot_pin(error: impl std::fmt::Display) -> Self {
        Self::SnapshotPin {
            message: error.to_string(),
        }
    }
}
