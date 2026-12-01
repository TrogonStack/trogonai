use std::sync::Arc;

use async_nats::jetstream;
use async_trait::async_trait;
use trogon_sandbox_contract::{
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, TargetedHost};

use crate::{VercelDispatchError, VercelWorkerProvider};

/// The assignments addressed to this Vercel worker alone, served through
/// [`serve_targeted`](trogon_sandbox_protocol::serve_targeted). Lifecycle events of a dispatched lease go to `js`.
pub(crate) struct VercelTargetedHost {
    pub(crate) vercel: Arc<VercelWorkerProvider>,
    pub(crate) js: jetstream::Context,
}

#[async_trait]
impl TargetedHost for VercelTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::Vercel;
    type Error = VercelDispatchError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.vercel.dispatch_ledger()
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, VercelDispatchError> {
        self.vercel.lease_dispatch(&payload, Some(&self.js)).await
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.vercel.cleanup_dispatch(request, Some(tenant)).await
    }
}
