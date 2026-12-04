use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{LeaseId, ProviderCapabilityProfile};
use trogon_sandbox_protocol::{AttemptLedger, ProviderError};
use trogon_sandbox_ssh_gateway::TerminalHub;

use crate::{KubeVirtProvider, KubeVirtProviderError, WarmPoolManager, WorkerProvider};

#[async_trait]
impl WorkerProvider for KubeVirtProvider {
    fn targeted_dispatch(&self) -> Option<crate::KubeVirtDispatch<'_>> {
        Some(crate::KubeVirtDispatch {
            provider: self,
            ledger: self.ledger.as_deref()?,
        })
    }

    fn dispatch_ledger(&self) -> Option<Arc<AttemptLedger>> {
        self.ledger.clone()
    }

    async fn cancel_legacy(&self, lease: &LeaseId, terminals: &TerminalHub) -> Result<(), ProviderError> {
        let _gate = self.authority_gate(lease).lock_owned().await;
        if self
            .journal
            .get(lease)
            .map_err(ProviderError::backend)?
            .is_some_and(|record| record.target.is_some())
        {
            return Err(ProviderError::backend(KubeVirtProviderError::ForeignResource));
        }
        terminals.close_lease(lease).await;
        self.cancel_locked(lease).await.map_err(ProviderError::backend)
    }

    fn profile(&self) -> ProviderCapabilityProfile {
        self.profile.clone()
    }

    fn warm_pool(&self) -> Arc<WarmPoolManager> {
        self.warm_pool.clone()
    }

    fn max_concurrent_leases(&self) -> u32 {
        self.max_concurrent_leases
    }

    async fn current_leases(&self) -> u32 {
        let mut held: Vec<_> = self.active.lock().await.keys().cloned().collect();
        held.extend(self.retained.lock().await.keys().cloned());
        u32::try_from(trogon_sandbox_protocol::held_lease_count(self.ledger.as_deref(), held).await).unwrap_or(u32::MAX)
    }
}
