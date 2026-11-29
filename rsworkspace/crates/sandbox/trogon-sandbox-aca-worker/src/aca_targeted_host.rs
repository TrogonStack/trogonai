use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, TargetedHost};

use crate::{AcaDispatchError, AcaWorkerProvider};

/// The assignments addressed to this ACA worker alone, served through
/// [`serve_targeted`](trogon_sandbox_protocol::serve_targeted).
pub(crate) struct AcaTargetedHost {
    pub(crate) provider: Arc<AcaWorkerProvider>,
}

#[async_trait]
impl TargetedHost for AcaTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::AzureContainerApps;
    type Error = AcaDispatchError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.provider.dispatch_ledger()
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, AcaDispatchError> {
        self.provider.lease_dispatch(&payload).await
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.provider.cleanup_dispatch(request, tenant).await
    }
}
