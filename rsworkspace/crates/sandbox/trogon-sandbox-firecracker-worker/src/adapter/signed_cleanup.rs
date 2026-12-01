use tracing::warn;
use trogon_sandbox_contract::{CancelIntent, ProviderCleanupRequest, ProviderCleanupResponse, TenantId};
use trogon_sandbox_protocol::{AttemptLedger, VerifiedVerbScope, answer_signed_cleanup};

use super::FirecrackerProvider;

impl FirecrackerProvider {
    /// Answers a targeted cleanup that arrived on `subject` carrying `body`, with the scope its signature was
    /// verified for. It runs only when that scope names exactly the lease, worker, attempt and epoch the cleanup
    /// does, and the ledger then refuses one signed for another tenant; any other is refused and changes nothing.
    pub async fn answer_cleanup(
        &self,
        subject: &str,
        body: &[u8],
        scope: Option<VerifiedVerbScope>,
    ) -> Result<ProviderCleanupResponse, serde_json::Error> {
        let request: ProviderCleanupRequest = serde_json::from_slice(body)?;
        let request = &request;
        Ok(
            answer_signed_cleanup(scope, subject, body, request, |tenant| async move {
                self.cleanup_dispatch(request, Some(&tenant)).await
            })
            .await,
        )
    }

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
