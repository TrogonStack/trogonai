use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, TargetedHost};

use crate::{WasmcloudDispatchError, WasmcloudProvider};

/// The assignments addressed to this wasmCloud worker alone, served through
/// [`serve_targeted`](trogon_sandbox_protocol::serve_targeted).
pub(crate) struct WasmcloudTargetedHost {
    pub(crate) provider: Arc<WasmcloudProvider>,
}

#[async_trait]
impl TargetedHost for WasmcloudTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::Wasmcloud;
    type Error = WasmcloudDispatchError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        Some(self.provider.dispatch_ledger())
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, WasmcloudDispatchError> {
        self.provider.lease_dispatch(&payload).await
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.provider.cleanup_dispatch(request, tenant).await
    }
}
