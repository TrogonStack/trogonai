use std::fmt::Display;
use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderDispatchReply, ProviderKind,
    ProviderLease, TenantId,
};

use crate::{AttemptLedger, LedgerFailure};

/// What [`serve_targeted`](crate::serve_targeted) acts on: the worker side of the assignments the broker addresses to
/// one worker alone. The serve loop owns the subjects, decoding, signature scope and replies; a host supplies only how
/// its provider leases and cleans up an assignment.
#[async_trait]
pub trait TargetedHost: Send + Sync + 'static {
    /// The provider whose worker subjects this host serves.
    const PROVIDER: ProviderKind;

    /// Why a dispatch could not be granted, answered as
    /// [`targeted_failure_reply`](crate::targeted_failure_reply) says.
    type Error: Display + LedgerFailure + Send;

    /// Preserve typed refusals when a provider validates native options before starting an attempt.
    fn dispatch_failure(error: &Self::Error) -> ProviderDispatchReply {
        crate::targeted_failure_reply(error)
    }

    /// The ledger the host keeps its assignments in. A host without one takes no assignments.
    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>>;

    /// Leases the sandbox a dispatch addressed to this worker names. The dispatch is already verified as signed for
    /// this worker; the host still checks its target against the ledger.
    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, Self::Error>;

    /// Cleans up the assignment `request` names, for `tenant`. Runs only for a request signed for exactly that
    /// assignment, so the host may destroy what its receipt names.
    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse;
}
