use super::*;
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderCleanupResponse, ProviderKind, TenantId};
use trogon_sandbox_protocol::{AttemptLedger, TargetedHost};

/// The assignments addressed to this Docker worker alone, served through
/// [`serve_targeted`](trogon_sandbox_protocol::serve_targeted). A granted lease joins the worker's active leases and
/// counts toward its load; a cleaned one leaves them with its terminals and redispatch grant.
pub(super) struct DockerTargetedHost {
    pub(super) docker: Arc<DockerWorkerProvider>,
    pub(super) active: ActiveLeases,
    pub(super) grants: Arc<RedispatchGuard>,
    pub(super) terminals: Arc<DockerTerminals>,
    pub(super) current: Arc<AtomicU32>,
    pub(super) client: Client,
}

#[async_trait::async_trait]
impl TargetedHost for DockerTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::LocalDocker;
    type Error = anyhow::Error;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.docker.dispatch_ledger()
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> anyhow::Result<ProviderLease> {
        self.current.fetch_add(1, Ordering::Relaxed);
        let granted = self.docker.dispatch_targeted(&payload).await;
        self.current.fetch_sub(1, Ordering::Relaxed);
        let receipt = granted?;
        self.active
            .lock()
            .await
            .entry(payload.lease_id)
            .or_insert_with(CancellationToken::new);
        Ok(receipt)
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        let response = self.docker.cleanup_targeted(request, tenant).await;
        if matches!(response, ProviderCleanupResponse::Cleaned { .. }) {
            let lease_id = &request.identity.lease_id;
            self.terminals.close_lease(&self.client, lease_id).await;
            if let Some(token) = self.active.lock().await.remove(lease_id) {
                token.cancel();
            }
            self.grants.forget(lease_id);
        }
        response
    }
}
