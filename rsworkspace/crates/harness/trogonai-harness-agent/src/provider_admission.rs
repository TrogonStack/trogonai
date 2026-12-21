//! What happens once a provider request is serialized and before it is sent.

use trogonai_harness_types::RouteRecoveryStatus;

use crate::assistant_stream::StreamChunkContext;
use crate::runtime_deps::RouteRecoverySink;

/// Admission state published before a provider request is delivered.
pub struct ProviderAdmission<'a> {
    /// Where streamed chunks land.
    pub stream: &'a mut StreamChunkContext<'a>,
    /// Where recovery status lines are shown.
    pub statuses: &'a dyn RouteRecoverySink,
    /// Recovery line held back until admission.
    pub pending_status: &'a mut Option<RouteRecoveryStatus>,
}

impl ProviderAdmission<'_> {
    /// Publishes the thinking phase and any pending recovery line.
    pub async fn admit(self) {
        admit_provider_request(self.stream, self.statuses, self.pending_status).await;
    }
}

/// Publishes the thinking phase and any pending recovery line at admission.
pub async fn admit_provider_request(
    stream: &mut StreamChunkContext<'_>,
    statuses: &dyn RouteRecoverySink,
    pending_status: &mut Option<RouteRecoveryStatus>,
) {
    stream.on_provider_admitted().await;
    if let Some(status) = pending_status.take() {
        statuses.show(status).await;
    }
}
