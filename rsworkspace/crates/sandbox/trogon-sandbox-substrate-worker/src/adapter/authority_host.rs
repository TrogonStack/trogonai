//! The authority guard's view of the actors this provider holds.

use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{CancelIntent, ProviderKind};
use trogon_sandbox_protocol::{
    AttemptLedger, AuthorityHost, AuthorityHostError, HeldLease, PurgeOutcome as AuthorityPurgeOutcome,
};

use super::{ActorPhase, SubstrateProvider};

#[async_trait]
impl AuthorityHost for SubstrateProvider {
    fn loss_ledger(&self) -> Option<Arc<AttemptLedger>> {
        self.dispatch_ledger().cloned()
    }

    async fn held_leases(&self) -> Result<Vec<HeldLease>, AuthorityHostError> {
        Ok(self
            .custody
            .lock()
            .await
            .values()
            .filter(|held| held.phase.get() != ActorPhase::Preparing)
            .map(|held| HeldLease::Provider {
                lease_id: held.entry.lease_id.clone(),
                provider: ProviderKind::Substrate,
                resource_id: held.resource.clone(),
            })
            .collect())
    }

    async fn purge(&self, lease: &HeldLease) -> Result<AuthorityPurgeOutcome, AuthorityHostError> {
        let HeldLease::Provider {
            lease_id,
            provider: ProviderKind::Substrate,
            resource_id,
        } = lease
        else {
            return Ok(AuthorityPurgeOutcome::Stale);
        };
        if self.completion.is_completed(lease_id, resource_id) {
            return Ok(AuthorityPurgeOutcome::Settled);
        }
        match self
            .cancel_expected(lease_id, CancelIntent::Purge, Some(resource_id))
            .await
        {
            Ok(true) => Ok(AuthorityPurgeOutcome::Purged),
            Ok(false) => Ok(AuthorityPurgeOutcome::Stale),
            Err(error) => Err(AuthorityHostError::Failed(Box::new(error))),
        }
    }
}
