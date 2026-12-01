use std::sync::Arc;

use async_nats::jetstream;
use async_trait::async_trait;
use tracing::{info, warn};
use trogon_sandbox_contract::{
    LifecycleEvent, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind,
    ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptLedgerError, LedgerFailure, TargetedHost, lifecycle_subject};

use super::{publish_lease_event, publish_lifecycle};
use crate::adapter::FirecrackerProvider;

/// The assignments addressed to this Firecracker worker alone, served through
/// [`serve_targeted`](trogon_sandbox_protocol::serve_targeted). A dispatched lease's lifecycle events go to `js`.
pub(super) struct FirecrackerTargetedHost {
    pub(super) provider: Arc<FirecrackerProvider>,
    /// The provider's dispatch ledger, opened before serving starts.
    pub(super) ledger: Arc<AttemptLedger>,
    pub(super) js: jetstream::Context,
}

/// Why a targeted dispatch was not granted. A ledger failure anywhere in the launch is answered as
/// [`targeted_failure_reply`](trogon_sandbox_protocol::targeted_failure_reply) says.
#[derive(Debug)]
pub(super) struct DispatchFailure(pub(super) anyhow::Error);

impl std::fmt::Display for DispatchFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for DispatchFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

impl LedgerFailure for DispatchFailure {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        let erased: &(dyn std::error::Error + Send + Sync) = self.0.as_ref();
        erased.ledger_failure()
    }
}

#[async_trait]
impl TargetedHost for FirecrackerTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::Firecracker;
    type Error = DispatchFailure;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        Some(&self.ledger)
    }

    /// Launches the lease, publishing that it started and then that it completed or failed. Every phase in between
    /// is emitted by the provider itself, which is the only thing that knows which of them a lease goes through.
    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, DispatchFailure> {
        let lease_id = &payload.lease_id;
        let tenant = &payload.request.tenant;
        info!(%lease_id, %tenant, "lease accepted");
        publish_lease_event(&self.js, lease_id, |sandbox_id| LifecycleEvent::Started { sandbox_id }).await;
        let result = self.provider.lease_dispatch(&payload).await;
        match &result {
            Ok(lease) => {
                info!(%lease_id, sandbox_id = %lease.sandbox_id, %tenant, "sandbox launched");
                let completed = LifecycleEvent::Completed {
                    sandbox_id: lease.sandbox_id.clone(),
                };
                publish_lifecycle(&self.js, &lifecycle_subject(lease_id), &completed).await;
            }
            Err(error) => {
                warn!(%lease_id, %tenant, %error, "sandbox launch failed");
                publish_lease_event(&self.js, lease_id, |sandbox_id| LifecycleEvent::Failed {
                    sandbox_id,
                    error: error.to_string(),
                })
                .await;
            }
        }
        result.map_err(DispatchFailure)
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.provider.cleanup_dispatch(request, Some(tenant)).await
    }
}
