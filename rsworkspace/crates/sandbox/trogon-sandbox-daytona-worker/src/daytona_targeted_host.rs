use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, TargetedHost};

use crate::{DaytonaDispatchError, DaytonaTerminals, DaytonaWorkerProvider};

/// The assignments addressed to this Daytona worker alone, served through
/// [`serve_targeted`](trogon_sandbox_protocol::serve_targeted).
pub(crate) struct DaytonaTargetedHost {
    pub(crate) daytona: Arc<DaytonaWorkerProvider>,
    pub(crate) terminals: Arc<DaytonaTerminals>,
}

#[async_trait]
impl TargetedHost for DaytonaTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::Daytona;
    type Error = DaytonaDispatchError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.daytona.dispatch_ledger()
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, DaytonaDispatchError> {
        self.daytona.lease_dispatch(&payload).await
    }

    /// Like a legacy cancel, first ends the lease's terminals and guest session, so no client is left on a hung
    /// terminal once the sandbox is gone.
    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.terminals.close_lease(&request.identity.lease_id).await;
        self.daytona.cleanup_dispatch(request, Some(tenant)).await
    }
}
