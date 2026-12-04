use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{LeaseId, ProviderCapabilityProfile};
use trogon_sandbox_protocol::{AttemptLedger, AuthorityHost, Provider, ProviderError};
use trogon_sandbox_ssh_gateway::TerminalHub;

use crate::{LeaseHolding, WarmPoolManager};

/// What [`crate::KubeVirtWorker`] needs from the provider it serves: the lease operations, the authority checks
/// on the leases it holds, and what its heartbeat reports.
#[async_trait]
pub trait WorkerProvider: Provider + AuthorityHost + LeaseHolding {
    /// The durable dispatch endpoint when this provider has a ledger.
    fn targeted_dispatch(&self) -> Option<crate::KubeVirtDispatch<'_>> {
        None
    }

    /// The dispatch ledger whose lost attempts the worker reports to the broker, when this provider keeps one.
    fn dispatch_ledger(&self) -> Option<Arc<AttemptLedger>> {
        None
    }

    /// Cancels a lease received on the shared cancel subject.
    async fn cancel_legacy(&self, lease: &LeaseId, terminals: &TerminalHub) -> Result<(), ProviderError> {
        terminals.close_lease(lease).await;
        self.cancel(lease).await
    }

    /// What the worker advertises it can do.
    fn profile(&self) -> ProviderCapabilityProfile;

    /// The pool of pre-started VMs the worker keeps.
    fn warm_pool(&self) -> Arc<WarmPoolManager>;

    /// The most leases the worker accepts at once.
    fn max_concurrent_leases(&self) -> u32;

    /// How many leases the worker holds now.
    async fn current_leases(&self) -> u32;
}
