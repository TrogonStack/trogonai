use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderCleanupResponse};
use trogon_sandbox_protocol::{VerifiedVerbScope, answer_signed_cleanup};

use crate::ProxmoxProvider;

impl ProxmoxProvider {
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
}
