use std::time::SystemTime;

use trogon_sandbox_contract::{
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderDispatchReply, ProviderKind,
    WorkerCapabilities, WorkerCapacity, WorkerHeartbeat,
};
use trogon_sandbox_protocol::{VerifiedVerbScope, answer_signed_cleanup, decode_verified};

use crate::SpaceProvider;

impl SpaceProvider {
    /// Answers one lease dispatch message. A message that cannot be verified or that does
    /// not name its target is answered with a refusal rather than dropped, so the sender
    /// does not wait out a timeout.
    pub async fn answer_dispatch(&self, payload: &[u8]) -> ProviderDispatchReply {
        let dispatch: ProviderDispatchPayload = match decode_verified(payload, Some(self.dispatch_ledger().worker_id()))
        {
            Ok(dispatch) => dispatch,
            Err(error) => {
                return ProviderDispatchReply::DispatchRejected {
                    decode_error: error.to_string(),
                };
            }
        };
        if dispatch.target.is_none() {
            return ProviderDispatchReply::LaunchFailed {
                provider_error: "targeted dispatch identity is required".into(),
            };
        }
        match self.lease_dispatch(&dispatch).await {
            Ok(lease) => ProviderDispatchReply::Granted(lease),
            Err(error) => trogon_sandbox_protocol::targeted_failure_reply(&error),
        }
    }

    /// Answers a targeted cleanup that arrived on `subject` carrying `payload`, with the scope its signature was
    /// verified for. It runs only when that scope names exactly the lease, worker, attempt and epoch the cleanup
    /// does, and the ledger then refuses one signed for another tenant; any other is refused and changes nothing.
    pub async fn answer_cleanup(
        &self,
        subject: &str,
        payload: &[u8],
        scope: Option<VerifiedVerbScope>,
    ) -> Result<ProviderCleanupResponse, serde_json::Error> {
        let request: ProviderCleanupRequest = serde_json::from_slice(payload)?;
        let request = &request;
        Ok(
            answer_signed_cleanup(scope, subject, payload, request, |tenant| async move {
                self.cleanup_dispatch(request, Some(&tenant)).await
            })
            .await,
        )
    }

    /// The heartbeat the worker publishes.
    pub async fn heartbeat(&self) -> WorkerHeartbeat {
        let profile = self.profile();
        WorkerHeartbeat {
            worker_id: self.dispatch_ledger().worker_id().clone(),
            dispatch_protocol: trogon_sandbox_protocol::announced_dispatch_protocol(true),
            native_volume_bindings: Vec::new(),
            provider: ProviderKind::Space,
            capacity: WorkerCapacity {
                max_concurrent_leases: self.config.max_leases.get(),
                current_leases: u32::try_from(self.current_leases().await).unwrap_or(u32::MAX),
                capabilities: WorkerCapabilities::from(&profile),
            },
            emitted_at: SystemTime::now(),
            cached_digests: Vec::new(),
            profile,
            warm_pool_population: Default::default(),
            supports_lease_epoch: Default::default(),
        }
    }
}
