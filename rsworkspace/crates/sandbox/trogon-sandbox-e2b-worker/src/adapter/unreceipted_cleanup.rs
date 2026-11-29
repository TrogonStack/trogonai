use trogon_sandbox_contract::{CancelOwnedLeaseRequest, LeaseAttemptIdentity, SandboxId, TenantId};

use super::attempt_metadata::attempt_filter;
use super::{E2bDispatchError, E2bProviderError, E2bWorkerProvider};

impl E2bWorkerProvider {
    /// Tears down whatever an attempt that recorded no receipt may have created, found by the metadata its create
    /// request carried. It succeeds only once E2B lists nothing for the attempt, so a sandbox whose delete keeps
    /// failing keeps the cleanup failing and the broker retrying.
    pub(super) async fn cleanup_unreceipted(
        &self,
        tenant: &TenantId,
        identity: &LeaseAttemptIdentity,
    ) -> Result<(), E2bDispatchError> {
        let filter = attempt_filter(identity);
        let gate = self.lease_gate(&identity.lease_id);
        let _held = gate.lock().await;
        let found = self.api.list_sandboxes_by_metadata(&filter).await?;
        if found.is_empty() {
            return Ok(());
        }
        for sandbox_id in found {
            let owned = CancelOwnedLeaseRequest {
                tenant: tenant.clone(),
                lease_id: identity.lease_id.clone(),
                sandbox_id: SandboxId::new(sandbox_id).map_err(E2bProviderError::from)?,
            };
            self.teardown_owned(&owned).await?;
        }
        if self.api.list_sandboxes_by_metadata(&filter).await?.is_empty() {
            Ok(())
        } else {
            Err(E2bDispatchError::CleanupMatchesRemain)
        }
    }
}
