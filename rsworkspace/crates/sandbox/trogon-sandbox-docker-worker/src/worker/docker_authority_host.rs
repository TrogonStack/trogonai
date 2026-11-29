use std::sync::Arc;
use trogon_sandbox_protocol::{
    AuthorityHost, AuthorityHostError, FreezeOutcome, HeldLease, PurgeOutcome, RedispatchGuard, ThawOutcome,
};

use super::ActiveLeases;
use crate::adapter::DockerWorkerProvider;

/// What the authority guard needs from this worker.
pub(super) struct DockerAuthorityHost {
    pub(super) docker_provider: Arc<DockerWorkerProvider>,
    pub(super) active: ActiveLeases,
    pub(super) grants: Arc<RedispatchGuard>,
}

#[async_trait::async_trait]
impl AuthorityHost for DockerAuthorityHost {
    async fn held_leases(&self) -> Result<Vec<HeldLease>, AuthorityHostError> {
        self.docker_provider.authority_held_leases().await
    }

    async fn freeze(&self, lease: &HeldLease) -> Result<FreezeOutcome, AuthorityHostError> {
        self.docker_provider.authority_freeze(lease).await
    }

    async fn thaw(&self, lease: &HeldLease) -> Result<ThawOutcome, AuthorityHostError> {
        self.docker_provider.authority_thaw(lease).await
    }

    async fn purge(&self, lease: &HeldLease) -> Result<PurgeOutcome, AuthorityHostError> {
        self.docker_provider
            .authority_purge(lease, || async {
                if let Some(token) = self.active.lock().await.remove(lease.lease_id()) {
                    token.cancel();
                }
                self.grants.forget(lease.lease_id());
            })
            .await
    }
}
