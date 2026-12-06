use std::sync::Arc;

use async_nats::jetstream;
use async_trait::async_trait;
use trogon_sandbox_contract::{
    LeaseAttemptIdentity, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind,
    ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, TargetedHost};

use crate::{E2bDispatchError, E2bWorkerProvider};

/// The assignments addressed to this E2B worker alone, served through
/// [`serve_targeted`](trogon_sandbox_protocol::serve_targeted). A dispatched lease is recorded through `js`.
pub(crate) struct E2bTargetedHost {
    pub(crate) e2b: Arc<E2bWorkerProvider>,
    pub(crate) js: jetstream::Context,
}

#[async_trait]
impl TargetedHost for E2bTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::E2b;
    type Error = E2bDispatchError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.e2b.dispatch_ledger()
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, E2bDispatchError> {
        let target = payload.target.ok_or(E2bDispatchError::Untargeted)?;
        let identity = LeaseAttemptIdentity {
            lease_id: payload.lease_id,
            provider: ProviderKind::E2b,
            target,
        };
        self.e2b.dispatch_targeted(&payload.request, &identity, &self.js).await
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.e2b.cleanup_targeted(request, tenant).await
    }
}
