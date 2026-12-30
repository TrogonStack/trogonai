//! Bind managed handoff journals before running a registry-backed pair.

#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_nats::jetstream::Context;
use tokio_util::sync::CancellationToken;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{NatsConfig, NatsToken};
use trogon_secrets_client::{JournalLeaseClientConfig, ReleaseClient, SessionLeaseClientConfig};
use trogon_session_plan::{RegistryReadyPlan, RuntimePlanInterpreter, wire::plan::ModelDriverRef};
use trogon_session_store::SessionAdmissionLease;
use trogon_std::time::SystemClock;

use super::preissued_prepare::{
    ManagedHandoffWorker, RegistryHandoffError, require_handoff_scope, run_registry_handoff_pair,
};
use crate::provider_connection::monitored_journal::HandoffJournalConnections;
use crate::provider_connection::session_rpc::{
    ManagedRelease, RegistryHandoffRecipient, RegistryHandoffSender, SessionStorage,
};
use crate::provider_connection::validation::session::{
    AttemptApprovals, PrimaryCompletionJournal, RegistryAssignmentPins, SupervisorReady, TurnHost,
};

/// Trusted turn-host inputs before the journal supervisor installs completions.
///
/// Callers never supply a completion journal. The journaled pair entry point
/// installs the sender and recipient authorities from the bound callback.
pub struct ManagedHandoffHost {
    pub outcome_writer: SubjectPrincipal,
    /// Release and audience measured by the deployment, independent of model policy.
    pub installed_driver: ModelDriverRef,
    pub audience: NatsToken,
    pub supervisor: Arc<SupervisorReady>,
    pub custody: ReleaseClient<async_nats::Client, SystemClock>,
}

/// Registry worker inputs that cannot carry a caller-supplied completion journal.
pub struct JournaledHandoffWorker<'a, I, P> {
    pub pins: RegistryAssignmentPins,
    /// Read-only approval client for this Session's inventory.
    pub approvals: AttemptApprovals,
    pub plan: RegistryReadyPlan<I, P>,
    pub host: ManagedHandoffHost,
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

impl ManagedHandoffHost {
    fn with_completions(self, completions: Arc<PrimaryCompletionJournal>) -> TurnHost {
        TurnHost {
            outcome_writer: self.outcome_writer,
            installed_driver: self.installed_driver,
            audience: self.audience,
            completions,
            supervisor: self.supervisor,
            custody: self.custody,
        }
    }
}

impl<'a, I: RuntimePlanInterpreter, P: SessionAdmissionLease> JournaledHandoffWorker<'a, I, P> {
    fn validate(&self) -> Result<(), RegistryHandoffError> {
        super::preissued_prepare::require_worker_pins(
            &self.pins,
            &self.plan,
            &self.host.outcome_writer,
            &self.host.installed_driver,
            &self.host.audience,
        )
    }

    fn bind(self, completions: Arc<PrimaryCompletionJournal>) -> ManagedHandoffWorker<'a, I, P> {
        ManagedHandoffWorker {
            pins: self.pins,
            approvals: self.approvals,
            plan: self.plan,
            host: self.host.with_completions(completions),
            release: self.release,
            monitor: self.monitor,
            writer: self.writer,
            team: self.team,
            lease: self.lease,
            storage: self.storage,
            #[cfg(test)]
            turn_transport: self.turn_transport,
        }
    }
}

/// Open the three managed journals, install completion authorities on each
/// turn host, bind sender recovery from the callback, then run the registry
/// pair. Scope and lease identity checks run before any journal I/O.
/// Cancellation or a journal failure never retries an uncertain delivery.
pub async fn run_journaled_registry_handoff_pair<'a, I, P>(
    journals: HandoffJournalConnections<'a>,
    sender: JournaledHandoffWorker<'a, I, P>,
    sender_role: RegistryHandoffSender<'a>,
    recipient: JournaledHandoffWorker<'a, I, P>,
    recipient_role: RegistryHandoffRecipient<'a>,
    shutdown: CancellationToken,
) -> Result<Option<()>, RegistryHandoffError>
where
    I: RuntimePlanInterpreter + 'static,
    P: SessionAdmissionLease + 'static,
{
    require_handoff_scope(
        &sender.pins.scope,
        sender.lease.tenant(),
        &recipient.pins.scope,
        recipient.lease.tenant(),
    )?;
    require_journal_lease_identities(
        &journals.sender.lease,
        &sender.host.outcome_writer,
        &journals.recipient.lease,
        &recipient.host.outcome_writer,
        &journals.recovery.lease,
    )?;
    sender.validate()?;
    recipient.validate()?;
    let tenant = sender.pins.scope.tenant.clone();

    match journals
        .run(tenant, shutdown.clone(), move |bound| async move {
            let sender = sender.bind(bound.sender);
            let recipient = recipient.bind(bound.recipient);
            let sender_role = sender_role.with_recovery(&bound.recovery);
            let recipient_role = recipient_role.into_role();
            run_registry_handoff_pair(sender, sender_role, recipient, recipient_role, shutdown).await
        })
        .await
    {
        Ok(None) => Ok(None),
        Ok(Some(result)) => result,
        Err(error) => Err(error.into()),
    }
}

fn require_journal_lease_identities(
    sender: &JournalLeaseClientConfig,
    sender_writer: &SubjectPrincipal,
    recipient: &JournalLeaseClientConfig,
    recipient_writer: &SubjectPrincipal,
    recovery: &JournalLeaseClientConfig,
) -> Result<(), RegistryHandoffError> {
    if sender.service_xkey().public_key() != recipient.service_xkey().public_key()
        || sender.service_xkey().public_key() == recovery.service_xkey().public_key()
        || sender_writer == recipient_writer
        || sender.runtime_service().principal() != sender_writer
        || recipient.runtime_service().principal() != recipient_writer
        || recovery.runtime_service().principal() != sender_writer
        || sender.tenant() != recovery.tenant()
        || sender.tenant() != recipient.tenant()
    {
        return Err(RegistryHandoffError::Pins);
    }
    Ok(())
}
