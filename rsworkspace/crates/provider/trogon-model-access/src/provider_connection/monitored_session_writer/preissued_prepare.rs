//! Run a fresh handoff with separate read-only inventory clients for the two Sessions.

#[cfg(test)]
mod tests;

use async_nats::jetstream::Context;
use tokio_util::sync::CancellationToken;
use trogon_nats::NatsConfig;
use trogon_secrets_client::{SessionLeaseClientConfig, TenantAccount};
use trogon_session_plan::{RegistryReadyPlan, RuntimePlanInterpreter};
use trogon_session_store::SessionAdmissionLease;

use super::{MonitoredHandoff, MonitoredSessionWriter, MonitoredSessionWriterError};
use crate::provider_connection::session_rpc::{
    HandoffRole, ManagedAssignment, ManagedRelease, RegistryOwners, SessionStorage,
};
use crate::provider_connection::validation::session::{
    AttemptApprovals, GrantError, RegistryAssignmentPins, SupervisedSessionScope, TurnHost,
};

/// Trusted deployment inputs for one managed Session handoff worker.
///
/// Supply dedicated TLS identities for monitoring and Session writing. The
/// typed role holds the Peer and ACP connections. Supply a restricted Team context.
pub struct ManagedHandoffWorker<'a, I, P> {
    pub pins: RegistryAssignmentPins,
    /// Read-only approval client for this Session's inventory.
    pub approvals: AttemptApprovals,
    pub plan: RegistryReadyPlan<I, P>,
    pub host: TurnHost,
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

/// Why the registry-backed handoff could not start or complete.
#[derive(Debug, thiserror::Error)]
pub enum RegistryHandoffError {
    #[error("preissued handoff requires complementary Sender and Recipient roles")]
    Role,
    #[error("handoff tenant, Session, registry plan or installed driver mismatch")]
    Pins,
    #[error("handoff inventory or guest installation failed")]
    Denied(#[from] GrantError),
    #[error(transparent)]
    Journal(#[from] crate::provider_connection::monitored_journal::MonitoredJournalError),
    #[error(transparent)]
    Run(#[from] MonitoredSessionWriterError),
}

pub(super) fn require_worker_pins<I: RuntimePlanInterpreter, P: SessionAdmissionLease>(
    pins: &RegistryAssignmentPins,
    plan: &RegistryReadyPlan<I, P>,
    writer: &trogon_identity_types::SubjectPrincipal,
    driver: &trogon_session_plan::wire::plan::ModelDriverRef,
    audience: &trogon_nats::NatsToken,
) -> Result<(), RegistryHandoffError> {
    pins.validate_principals(writer)?;
    if plan.key() != &pins.scope.key
        || plan.plan_digest() != &pins.access.plan_digest
        || driver != &pins.access.driver
        || audience != &pins.access.audience
    {
        return Err(RegistryHandoffError::Pins);
    }
    Ok(())
}

impl<'a, I: RuntimePlanInterpreter, P: SessionAdmissionLease> ManagedHandoffWorker<'a, I, P> {
    fn validate(&self) -> Result<(), RegistryHandoffError> {
        require_worker_pins(
            &self.pins,
            &self.plan,
            &self.host.outcome_writer,
            &self.host.installed_driver,
            &self.host.audience,
        )
    }

    async fn prepare(self, role: HandoffRole<'a>) -> Result<MonitoredHandoff<'a, RegistryOwners<I, P>>, GrantError> {
        let launch = self.approvals.watch_launch(self.pins.launch.clone()).await?;
        let guest = self.release.install(launch).await?;
        let assignment =
            ManagedAssignment::from_registry(self.pins, self.approvals, self.plan, self.host, guest).await?;
        #[cfg(test)]
        let assignment = ManagedAssignment {
            turn_transport: self.turn_transport,
            ..assignment
        };
        Ok(MonitoredHandoff {
            monitor: self.monitor,
            writer: self.writer,
            team: self.team,
            lease: self.lease,
            storage: self.storage,
            assignment,
            role,
        })
    }
}

/// Install two approved guests, then run the pair under independent Session watches.
/// Each side uses only its own credentials. Attachment rechecks launch, primary
/// and Ready authority. Cancellation never retries an uncertain delivery.
pub async fn run_registry_handoff_pair<'a, I, P>(
    sender: ManagedHandoffWorker<'a, I, P>,
    sender_role: HandoffRole<'a>,
    recipient: ManagedHandoffWorker<'a, I, P>,
    recipient_role: HandoffRole<'a>,
    shutdown: CancellationToken,
) -> Result<Option<()>, RegistryHandoffError>
where
    I: RuntimePlanInterpreter + 'static,
    P: SessionAdmissionLease + 'static,
{
    if !matches!(
        (&sender_role, &recipient_role),
        (HandoffRole::Sender { .. }, HandoffRole::Recipient { .. })
    ) {
        return Err(RegistryHandoffError::Role);
    }
    require_handoff_scope(
        &sender.pins.scope,
        sender.lease.tenant(),
        &recipient.pins.scope,
        recipient.lease.tenant(),
    )?;
    sender.validate()?;
    recipient.validate()?;

    let (left, right) = tokio::select! {
        biased;
        () = shutdown.cancelled() => return Ok(None),
        pair = async { tokio::try_join!(sender.prepare(sender_role), recipient.prepare(recipient_role)) } => pair?,
    };
    Ok(MonitoredSessionWriter::run_preissued_handoff_pair(left, right, shutdown).await?)
}

pub(super) fn require_handoff_scope(
    sender: &SupervisedSessionScope,
    sender_lease_tenant: &TenantAccount,
    recipient: &SupervisedSessionScope,
    recipient_lease_tenant: &TenantAccount,
) -> Result<(), RegistryHandoffError> {
    if sender.tenant != recipient.tenant
        || sender.key == recipient.key
        || sender_lease_tenant != &sender.tenant
        || recipient_lease_tenant != &recipient.tenant
    {
        return Err(RegistryHandoffError::Pins);
    }
    Ok(())
}
