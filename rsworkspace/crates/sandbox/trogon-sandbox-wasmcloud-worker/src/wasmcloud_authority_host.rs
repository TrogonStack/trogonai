use async_trait::async_trait;
use trogon_sandbox_contract::ProviderKind;
use trogon_sandbox_protocol::{
    AttemptLedger, AuthorityHost, AuthorityHostError, FreezeOutcome, HeldLease, PurgeOutcome, ThawOutcome,
};

use crate::WasmcloudProvider;
use crate::retire_outcome::RetireOutcome;

#[async_trait]
impl AuthorityHost for WasmcloudProvider {
    fn loss_ledger(&self) -> Option<std::sync::Arc<AttemptLedger>> {
        Some(self.state.ledger.clone())
    }

    async fn held_leases(&self) -> Result<Vec<HeldLease>, AuthorityHostError> {
        Ok(self
            .state
            .admission
            .lock()
            .await
            .active
            .iter()
            .map(|(identity, held)| (identity.lease_id.clone(), held))
            .filter(|(lease, held)| !self.state.scope.is_completed(lease, &held.resource))
            .map(|(lease_id, held)| HeldLease::Provider {
                lease_id,
                provider: ProviderKind::Wasmcloud,
                resource_id: held.resource.clone(),
            })
            .collect())
    }

    async fn freeze(&self, lease: &HeldLease) -> Result<FreezeOutcome, AuthorityHostError> {
        let HeldLease::Provider {
            lease_id,
            provider: ProviderKind::Wasmcloud,
            resource_id,
        } = lease
        else {
            return Ok(FreezeOutcome::Stale);
        };
        Ok(if self.holds(lease_id, resource_id).await {
            FreezeOutcome::Unsupported
        } else {
            FreezeOutcome::Stale
        })
    }

    async fn thaw(&self, lease: &HeldLease) -> Result<ThawOutcome, AuthorityHostError> {
        let HeldLease::Provider {
            lease_id,
            provider: ProviderKind::Wasmcloud,
            resource_id,
        } = lease
        else {
            return Ok(ThawOutcome::Stale);
        };
        Ok(
            if self.holds(lease_id, resource_id).await || self.state.scope.is_completed(lease_id, resource_id) {
                ThawOutcome::NoLongerOwned
            } else {
                ThawOutcome::Stale
            },
        )
    }

    async fn purge(&self, lease: &HeldLease) -> Result<PurgeOutcome, AuthorityHostError> {
        let HeldLease::Provider {
            lease_id,
            provider: ProviderKind::Wasmcloud,
            resource_id,
        } = lease
        else {
            return Ok(PurgeOutcome::Stale);
        };
        let retired = self
            .state
            .retire(lease_id, resource_id)
            .await
            .map_err(|error| AuthorityHostError::Failed(Box::new(error)))?;
        Ok(match retired {
            RetireOutcome::Purged => PurgeOutcome::Purged,
            RetireOutcome::Settled => PurgeOutcome::Settled,
            RetireOutcome::Stale => PurgeOutcome::Stale,
        })
    }
}

impl WasmcloudProvider {
    async fn holds(
        &self,
        lease: &trogon_sandbox_contract::LeaseId,
        resource: &trogon_sandbox_protocol::AuthorityResourceId,
    ) -> bool {
        self.state
            .admission
            .lock()
            .await
            .active
            .iter()
            .any(|(identity, held)| &identity.lease_id == lease && &held.resource == resource)
    }
}
