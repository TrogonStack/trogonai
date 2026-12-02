use std::sync::Arc;

use async_nats::Client;
use trogon_sandbox_contract::WorkerId;
use trogon_sandbox_protocol::{
    AuthorityConfig, AuthorityGuard, AuthorityHost, AuthorityHostError, AuthorityMode, FreezeOutcome, HeldLease,
    NatsAuthorityOracle, PurgeOutcome, RedispatchGuard, ThawOutcome,
};
use trogon_std::env::SystemEnv;

use super::ActiveLeases;
use crate::adapter::DockerWorkerProvider;

/// Builds the authority guard for this worker, in the mode the environment selects. With a dispatch ledger the
/// guard also reports the leases a restart lost, whose containers the startup sweep already removed.
pub(super) fn authority_guard(
    client: &Client,
    worker: &WorkerId,
    docker_provider: &Arc<DockerWorkerProvider>,
    active: &ActiveLeases,
    grants: &Arc<RedispatchGuard>,
) -> anyhow::Result<AuthorityGuard> {
    Ok(AuthorityGuard::new(
        AuthorityConfig::new(AuthorityMode::from_env(&SystemEnv)?),
        worker.clone(),
        Arc::new(NatsAuthorityOracle::new(client.clone(), worker.clone())),
        Arc::new(DockerAuthorityHost {
            docker_provider: Arc::clone(docker_provider),
            active: Arc::clone(active),
            grants: Arc::clone(grants),
        }),
    ))
}

/// What the authority guard needs from this worker.
pub(super) struct DockerAuthorityHost {
    pub(super) docker_provider: Arc<DockerWorkerProvider>,
    pub(super) active: ActiveLeases,
    pub(super) grants: Arc<RedispatchGuard>,
}

#[async_trait::async_trait]
impl AuthorityHost for DockerAuthorityHost {
    fn loss_ledger(&self) -> Option<std::sync::Arc<trogon_sandbox_protocol::AttemptLedger>> {
        self.docker_provider.dispatch_ledger().cloned()
    }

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
