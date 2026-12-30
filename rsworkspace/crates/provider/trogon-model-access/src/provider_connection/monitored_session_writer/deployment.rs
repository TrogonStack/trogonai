//! Reopen paired registry plans into journaled handoff workers.

use async_nats::jetstream::Context;
use tokio_util::sync::CancellationToken;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{NatsConfig, NatsToken};
use trogon_secrets_client::{ReleaseClient, SessionLeaseClientConfig};
use trogon_session_plan::{
    ManagedPrimaryResolver, ModelSelectionRuntime, RegistryReadyPlanInventory, wire::plan::ModelDriverRef,
};
use trogon_std::time::SystemClock;

use super::journaled_pair::{JournaledHandoffWorker, ManagedHandoffHost};
use super::preissued_prepare::{RegistryHandoffError, require_handoff_scope};
use crate::provider_connection::session_rpc::{ManagedRelease, SessionStorage};
use crate::provider_connection::validation::session::{
    ApprovalLease, AttemptApprovals, HandoffReady, RegistryAssignmentPins,
};

type JournaledHandoffWorkerPair<'a> = (
    JournaledHandoffWorker<'a, ModelSelectionRuntime, ApprovalLease>,
    JournaledHandoffWorker<'a, ModelSelectionRuntime, ApprovalLease>,
);

/// Trusted deployment inputs before a registry plan is reopened for handoff.
///
/// Supply the restricted registry context, inventory and resolver in place of a
/// live plan. [`open_handoff_workers`] reopens both plans before returning
/// journaled workers.
pub struct HandoffWorkerDeployment<'a> {
    pub pins: RegistryAssignmentPins,
    /// Read-only approval client for this Session's inventory.
    pub approvals: AttemptApprovals,
    pub registry: Context,
    pub inventory: RegistryReadyPlanInventory,
    pub resolver: &'a ManagedPrimaryResolver,
    pub ready: &'a HandoffReady,
    pub outcome_writer: SubjectPrincipal,
    pub installed_driver: ModelDriverRef,
    pub audience: NatsToken,
    pub custody: ReleaseClient<async_nats::Client, SystemClock>,
    pub release: ManagedRelease,
    pub monitor: &'a NatsConfig,
    pub writer: &'a NatsConfig,
    pub team: &'a Context,
    pub lease: SessionLeaseClientConfig,
    pub storage: SessionStorage,
    /// Test-only one-shot TLS transport installed onto the prepared assignment.
    #[cfg(test)]
    pub(crate) turn_transport: Option<crate::provider_connection::transport::ProviderTransport>,
}

impl<'a> HandoffWorkerDeployment<'a> {
    fn validate(&self) -> Result<(), RegistryHandoffError> {
        self.approvals
            .validate_registry_plan(&self.pins, &self.outcome_writer, &self.inventory, self.resolver)?;
        self.ready.supervisor_for(&self.pins.scope.caller, &self.pins.launch)?;
        if self.installed_driver != self.pins.access.driver || self.audience != self.pins.access.audience {
            return Err(RegistryHandoffError::Pins);
        }
        Ok(())
    }

    async fn open(
        self,
    ) -> Result<JournaledHandoffWorker<'a, ModelSelectionRuntime, ApprovalLease>, RegistryHandoffError> {
        let plan = self
            .approvals
            .reopen_registry_plan(
                &self.registry,
                &self.pins,
                &self.outcome_writer,
                &self.inventory,
                self.resolver,
            )
            .await?;
        let supervisor = self.ready.supervisor_for(&self.pins.scope.caller, &self.pins.launch)?;
        Ok(JournaledHandoffWorker {
            pins: self.pins,
            approvals: self.approvals,
            plan,
            host: ManagedHandoffHost {
                outcome_writer: self.outcome_writer,
                installed_driver: self.installed_driver,
                audience: self.audience,
                supervisor,
                custody: self.custody,
            },
            release: self.release,
            monitor: self.monitor,
            writer: self.writer,
            team: self.team,
            lease: self.lease,
            storage: self.storage,
            #[cfg(test)]
            turn_transport: self.turn_transport,
        })
    }
}

/// Validate both deployments, reopen live registry plans concurrently, and
/// retain them on journaled workers. Scope and pin checks run before any
/// JetStream I/O. Cancellation never retries an uncertain reopen.
pub async fn open_handoff_workers<'a>(
    sender: HandoffWorkerDeployment<'a>,
    recipient: HandoffWorkerDeployment<'a>,
    shutdown: &CancellationToken,
) -> Result<Option<JournaledHandoffWorkerPair<'a>>, RegistryHandoffError> {
    require_handoff_scope(
        &sender.pins.scope,
        sender.lease.tenant(),
        &recipient.pins.scope,
        recipient.lease.tenant(),
    )?;
    if sender.outcome_writer == recipient.outcome_writer
        || sender.pins.launch.confirmation_key == recipient.pins.launch.confirmation_key
    {
        return Err(RegistryHandoffError::Pins);
    }
    sender.validate()?;
    recipient.validate()?;

    let registrations = (sender.ready, recipient.ready);
    let (left, right) = tokio::select! {
        biased;
        () = shutdown.cancelled() => return Ok(None),
        pair = async { tokio::try_join!(sender.open(), recipient.open()) } => pair?,
    };
    // The first launch can be withdrawn while the other registry is opening.
    registrations
        .0
        .supervisor_for(&left.pins.scope.caller, &left.pins.launch)?;
    registrations
        .1
        .supervisor_for(&right.pins.scope.caller, &right.pins.launch)?;
    Ok(Some((left, right)))
}
