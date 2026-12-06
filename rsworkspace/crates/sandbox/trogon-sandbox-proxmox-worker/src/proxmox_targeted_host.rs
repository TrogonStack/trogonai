use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, TargetedHost};

use crate::{ProxmoxProvider, ProxmoxProviderError};

/// The assignments addressed to this Proxmox worker alone, served through
/// [`serve_targeted`](trogon_sandbox_protocol::serve_targeted).
pub(crate) struct ProxmoxTargetedHost {
    pub(crate) provider: Arc<ProxmoxProvider>,
}

#[async_trait]
impl TargetedHost for ProxmoxTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::Proxmox;
    type Error = ProxmoxProviderError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        Some(self.provider.dispatch_ledger())
    }

    /// Leases a dispatch through the ledger. One without a target would launch outside the ledger, so it is refused.
    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, ProxmoxProviderError> {
        if payload.target.is_none() {
            return Err(ProxmoxProviderError::Rejected("targeted dispatch identity is required"));
        }
        self.provider.lease_dispatch(&payload).await
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.provider.cleanup_dispatch(request, Some(tenant)).await
    }
}
