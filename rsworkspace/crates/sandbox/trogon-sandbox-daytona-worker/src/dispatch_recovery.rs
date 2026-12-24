use std::collections::BTreeSet;

use trogon_sandbox_contract::{LeaseId, ProviderLease};
use trogon_sandbox_protocol::{Adoption, CleanupState, LostBackend};

use crate::active_lease::ActiveLease;
use crate::owner_labels::owner_labels;
use crate::{DaytonaApiError, DaytonaDispatchError, DaytonaWorkerProvider, SandboxState};

impl DaytonaWorkerProvider {
    /// Takes back, after a restart, the sandboxes the dispatch ledger says this worker still serves, so their leases
    /// keep running. A sandbox Daytona no longer has, one that failed or is still being deleted, or one that does
    /// not carry the attempt's labels is recorded lost, so the broker ends its lease and the cleanup deletes whatever
    /// is left. A lookup that fails stops the recovery with every row still ready for the next start, so an outage
    /// does not end leases. Returns the adopted leases.
    ///
    /// Run it once, before the worker serves anything: it installs leases without taking their gates.
    pub async fn recover_dispatch(&self) -> Result<BTreeSet<LeaseId>, DaytonaDispatchError> {
        match self.dispatch_ledger() {
            Some(ledger) => ledger.adopt_ready(|state, receipt| self.adopt(state, receipt)).await,
            None => Ok(BTreeSet::new()),
        }
    }

    /// Serves the sandbox `receipt` names for the attempt of `state` again, or says why it cannot.
    async fn adopt(&self, state: CleanupState, receipt: ProviderLease) -> Result<Adoption, DaytonaDispatchError> {
        let record = match self.api.get_sandbox(receipt.sandbox_id.as_str()).await {
            Ok(record) => record,
            Err(DaytonaApiError::NotFound(_)) => return Ok(Adoption::Lost(LostBackend::Gone)),
            Err(error) => return Err(error.into()),
        };
        if record.state == Some(SandboxState::Destroyed) {
            return Ok(Adoption::Lost(LostBackend::Gone));
        }
        let labels = owner_labels(&state.identity.lease_id, Some(&state.identity.target.attempt_id));
        if record.id != receipt.sandbox_id.as_str()
            || !record.carries(&labels)
            || !record.is_live()
            || record.state.is_some_and(|state| state.is_failed())
        {
            return Ok(Adoption::Lost(LostBackend::Unknown));
        }
        self.active.lock().await.insert(
            state.identity.lease_id.as_str().to_owned(),
            ActiveLease {
                id: record.id,
                region: record.target,
            },
        );
        Ok(Adoption::Adopted)
    }
}
