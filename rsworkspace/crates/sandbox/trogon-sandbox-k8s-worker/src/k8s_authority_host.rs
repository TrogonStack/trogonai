use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_protocol::{
    AuthorityHost, AuthorityHostError, FreezeOutcome, HeldLease, PurgeOutcome, RedispatchGuard, ThawOutcome,
};

use crate::{K8sTerminals, K8sWorkerProvider};

/// Lets the authority guard inspect, and purge, the leases this worker holds in the cluster.
pub struct K8sAuthorityHost {
    provider: Arc<K8sWorkerProvider>,
    grants: Arc<RedispatchGuard>,
    terminals: Arc<K8sTerminals>,
    targeted: Option<Arc<dyn AuthorityHost>>,
}

impl K8sAuthorityHost {
    pub fn new(provider: Arc<K8sWorkerProvider>, grants: Arc<RedispatchGuard>, terminals: Arc<K8sTerminals>) -> Self {
        let targeted = provider.dispatch_store.as_ref().map(|store| {
            let endpoint = Arc::new(crate::k8s_worker_provider::K8sTargetedHost {
                provider: provider.clone(),
                terminals: terminals.clone(),
                store: store.clone(),
            });
            Arc::new(trogon_sandbox_protocol::LedgerAuthorityHost::new(
                store.ledger.clone(),
                move |request| {
                    let endpoint = endpoint.clone();
                    async move { Ok(endpoint.cleanup_assignment(&request, None).await) }
                },
            )) as Arc<dyn AuthorityHost>
        });
        Self {
            targeted,
            provider,
            grants,
            terminals,
        }
    }
}

fn failed(error: crate::K8sWorkerError) -> AuthorityHostError {
    AuthorityHostError::Failed(Box::new(error))
}

#[async_trait]
impl AuthorityHost for K8sAuthorityHost {
    fn loss_ledger(&self) -> Option<std::sync::Arc<trogon_sandbox_protocol::AttemptLedger>> {
        self.targeted.as_ref().and_then(|targeted| targeted.loss_ledger())
    }

    async fn held_leases(&self) -> Result<Vec<HeldLease>, AuthorityHostError> {
        let mut held = self.provider.authority_held_leases().await.map_err(failed)?;
        if let Some(targeted) = &self.targeted {
            let assignments = targeted.held_leases().await?;
            held.retain(|legacy| {
                !assignments
                    .iter()
                    .any(|assignment| assignment.lease_id() == legacy.lease_id())
            });
            held.extend(assignments);
        }
        Ok(held)
    }

    async fn freeze(&self, lease: &HeldLease) -> Result<FreezeOutcome, AuthorityHostError> {
        if matches!(lease, HeldLease::Targeted(_))
            && let Some(targeted) = &self.targeted
        {
            return targeted.freeze(lease).await;
        }
        self.provider.authority_freeze(lease).await.map_err(failed)
    }

    async fn thaw(&self, lease: &HeldLease) -> Result<ThawOutcome, AuthorityHostError> {
        if matches!(lease, HeldLease::Targeted(_))
            && let Some(targeted) = &self.targeted
        {
            return targeted.thaw(lease).await;
        }
        self.provider.authority_thaw(lease).await.map_err(failed)
    }

    async fn purge(&self, lease: &HeldLease) -> Result<PurgeOutcome, AuthorityHostError> {
        if matches!(lease, HeldLease::Targeted(_))
            && let Some(targeted) = &self.targeted
        {
            return targeted.purge(lease).await;
        }
        self.provider
            .authority_purge(lease, || async {
                self.terminals.close_lease(lease.lease_id()).await;
                self.grants.forget(lease.lease_id());
            })
            .await
            .map_err(failed)
    }
}
