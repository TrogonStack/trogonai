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
    pub(super) current: Arc<AtomicU32>,
}

/// A failed Docker dispatch, told apart by the ledger failure behind it.
#[derive(Debug)]
pub(super) struct DockerDispatchError(anyhow::Error);

impl std::fmt::Display for DockerDispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl trogon_sandbox_protocol::LedgerFailure for DockerDispatchError {
    fn ledger_failure(&self) -> Option<&trogon_sandbox_protocol::AttemptLedgerError> {
        self.0.downcast_ref()
    }
}

#[async_trait::async_trait]
impl TargetedHost for DockerTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::LocalDocker;
    type Error = DockerDispatchError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.docker.dispatch_ledger()
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, DockerDispatchError> {
        self.current.fetch_add(1, Ordering::Relaxed);
        let granted = self.docker.dispatch_targeted(&payload).await;
        self.current.fetch_sub(1, Ordering::Relaxed);
        let receipt = granted.map_err(DockerDispatchError)?;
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
            if let Some(token) = self.active.lock().await.remove(lease_id) {
                token.cancel();
            }
            self.grants.forget(lease_id);
        }
        response
    }
}
