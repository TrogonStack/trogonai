//! Worker-local guest checkpoints belong to the currently assigned lease.
use serde::{Serialize, de::DeserializeOwned};
use trogon_sandbox_contract::{
    CheckpointLeaseRequest, CheckpointLeaseResponse, ResetLeaseRequest, ResetLeaseResponse, SnapshotCapability,
    WorkerId,
};

use super::*;

impl BrokerCore {
    pub async fn handle_checkpoint_lease(&self, req: CheckpointLeaseRequest) -> CheckpointLeaseResponse {
        let result = self
            .local_checkpoint_owner(
                &req.tenant,
                &req.lease_id,
                |caps| caps.can_checkpoint.is_supported(),
                LeaseError::CheckpointUnsupported,
            )
            .await;
        let (provider, worker) = match result {
            Ok(owner) => owner,
            Err(error) => return CheckpointLeaseResponse::Denied(error),
        };
        let subject = subjects::worker_checkpoint(provider, &worker, &req.lease_id);
        self.request_checkpoint_operation("checkpoint", &subject, req)
            .await
            .unwrap_or_else(CheckpointLeaseResponse::Denied)
    }

    pub async fn handle_reset_lease(&self, req: ResetLeaseRequest) -> ResetLeaseResponse {
        let result = self
            .local_checkpoint_owner(
                &req.tenant,
                &req.lease_id,
                |caps| caps.can_reset.is_supported(),
                LeaseError::ResetUnsupported,
            )
            .await;
        let (provider, worker) = match result {
            Ok(owner) => owner,
            Err(error) => return ResetLeaseResponse::Denied(error),
        };
        let subject = subjects::worker_reset(provider, &worker, &req.lease_id);
        self.request_checkpoint_operation("reset", &subject, req)
            .await
            .unwrap_or_else(ResetLeaseResponse::Denied)
    }

    async fn local_checkpoint_owner(
        &self,
        tenant: &TenantId,
        lease: &LeaseId,
        supports: fn(&SnapshotCapability) -> bool,
        unsupported: LeaseError,
    ) -> Result<(ProviderKind, WorkerId), LeaseError> {
        let record = self.owned_lease(tenant, lease).await?;
        if record.status != LeaseStatus::Running {
            return Err(LeaseError::LeaseNotRunning {
                lease_id: lease.clone(),
            });
        }
        let Some(worker) = record.worker_id else {
            return Err(unsupported);
        };
        if self
            .worker_registry
            .current_worker(record.provider, &worker)
            .await
            .is_some_and(|heartbeat| supports(&heartbeat.profile.snapshot))
        {
            Ok((record.provider, worker))
        } else {
            Err(unsupported)
        }
    }

    async fn request_checkpoint_operation<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        operation: &str,
        subject: &str,
        request: Req,
    ) -> Result<Resp, LeaseError> {
        let body = serde_json::to_vec(&request).map_err(backend)?;
        let reply = self.bus.request(subject, body.into()).await.map_err(backend)?;
        decode_worker_reply(operation, &reply)
    }
}
