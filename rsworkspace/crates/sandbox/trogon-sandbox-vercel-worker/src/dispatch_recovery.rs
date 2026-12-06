use std::collections::BTreeSet;

use trogon_sandbox_contract::{LeaseId, ProviderLease};
use trogon_sandbox_protocol::{Adoption, CleanupState, LostBackend};

use crate::active_lease::{ActiveLease, route_map};
use crate::{SandboxAndSession, VercelApiError, VercelDispatchError, VercelWorkerProvider};

impl VercelWorkerProvider {
    /// Takes back, after a restart, the sandboxes the dispatch ledger says this worker still serves, so their leases
    /// keep running. A sandbox Vercel no longer has, or one whose session can neither serve nor resume, is recorded
    /// lost, so the broker ends its lease and the cleanup deletes whatever is left. A lookup that fails stops the
    /// recovery with every row still ready for the next start, so an outage does not end leases. Returns the adopted
    /// leases.
    ///
    /// Run it once, before the worker serves anything.
    pub async fn recover_dispatch(&self) -> Result<BTreeSet<LeaseId>, VercelDispatchError> {
        match self.dispatch_ledger() {
            Some(ledger) => ledger.adopt_ready(|state, receipt| self.adopt(state, receipt)).await,
            None => Ok(BTreeSet::new()),
        }
    }

    /// Serves the sandbox `receipt` names for the attempt of `state` again, or says why it cannot. A stopped
    /// persistent sandbox is adopted stopped, so the next operation resumes it.
    async fn adopt(&self, state: CleanupState, receipt: ProviderLease) -> Result<Adoption, VercelDispatchError> {
        let SandboxAndSession {
            sandbox,
            session,
            routes,
        } = match self.api.get_sandbox(receipt.sandbox_id.as_str(), false).await {
            Ok(found) => found,
            Err(VercelApiError::NotFound(_)) => return Ok(Adoption::Lost(LostBackend::Gone)),
            Err(error) => return Err(error.into()),
        };
        if sandbox.name != receipt.sandbox_id.as_str() {
            return Ok(Adoption::Lost(LostBackend::Unknown));
        }
        let stopped = match session.status.as_str() {
            "pending" | "running" => false,
            "stopping" | "stopped" | "snapshotting" if sandbox.persistent => true,
            _ => return Ok(Adoption::Lost(LostBackend::Unknown)),
        };
        let lease_id = &state.identity.lease_id;
        self.active.lock().await.insert(
            lease_id.as_str().to_owned(),
            ActiveLease {
                name: sandbox.name,
                session_id: session.id,
                routes: route_map(&routes),
                persistent: sandbox.persistent,
                region: session.region,
                gate: self.lease_gate(lease_id),
                stopped,
            },
        );
        Ok(Adoption::Adopted)
    }
}
