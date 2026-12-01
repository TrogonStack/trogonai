use tracing::warn;
use trogon_sandbox_contract::{CancelIntent, ProviderCleanupRequest, ProviderCleanupResponse, TenantId};
use trogon_sandbox_protocol::AttemptLedger;

use super::FirecrackerProvider;

impl FirecrackerProvider {
    /// Tears down the attempt a cleanup request names. `tenant` is the tenant a broker cleanup was signed for, which
    /// the ledger refuses for a lease another tenant holds. An authority purge from the worker's own ledger has none.
    pub async fn cleanup_dispatch(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let ledger = match self.dispatch_ledger().await {
            Ok(ledger) => ledger,
            Err(error) => {
                return ProviderCleanupResponse::Failed {
                    identity: request.identity.clone(),
                    message: error.to_string(),
                };
            }
        };
        let response = AttemptLedger::cleanup(ledger, request, tenant, |s| self.cleanup_resource(s)).await;
        if matches!(response, ProviderCleanupResponse::Cleaned { .. }) {
            let keep = if request.intent == CancelIntent::Release {
                self.has_retained_record(&request.identity.lease_id)
                    .await
                    .unwrap_or(true)
            } else {
                false
            };
            if !keep && let Err(error) = self.resources.forget(&request.identity).await {
                warn!(%error, "completed VM resource proof remains pending removal");
            }
        }
        response
    }
}

#[cfg(test)]
mod tests;
