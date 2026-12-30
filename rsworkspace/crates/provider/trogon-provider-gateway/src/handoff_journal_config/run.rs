//! Boot configured journal storage and run one journaled registry handoff.

use tokio_util::sync::CancellationToken;
use trogon_session_plan::RuntimePlanInterpreter;
use trogon_session_store::SessionAdmissionLease;

use crate::monitored_session_writer::{
    HandoffWorkerDeployment, JournaledHandoffWorker, RegistryHandoffError, RegistryHandoffRecipient,
    RegistryHandoffSender, open_handoff_workers, run_journaled_registry_handoff_pair,
};

use super::bind::{WorkerIdentity, pins_from_workers};
use super::boot::HandoffJournalBoot;
use super::config::HandoffJournalConfig;
use super::error::HandoffJournalConfigError;
use super::pins::JournalIssuers;

/// Why a configured journaled registry handoff could not start or finish.
#[derive(Debug, thiserror::Error)]
pub enum ConfiguredJournalHandoffError {
    #[error(transparent)]
    Boot(#[from] HandoffJournalConfigError),
    #[error(transparent)]
    Run(#[from] RegistryHandoffError),
}

/// Run one fresh exchange in the supervisor that retains both Ready keys.
///
/// Both sides must supply independently approved inventory and restricted
/// registry readers. A failed or cancelled plan open drops its partner
/// before any journal storage is opened. Never use this to recover a sender.
pub async fn run_deployed_handoff<'a>(
    config: HandoffJournalConfig,
    issuers: JournalIssuers,
    sender: HandoffWorkerDeployment<'a>,
    sender_role: RegistryHandoffSender<'a>,
    recipient: HandoffWorkerDeployment<'a>,
    recipient_role: RegistryHandoffRecipient<'a>,
    shutdown: CancellationToken,
) -> Result<Option<()>, ConfiguredJournalHandoffError> {
    let Some((sender, recipient)) = open_handoff_workers(sender, recipient, &shutdown).await? else {
        return Ok(None);
    };
    run_configured_handoff(
        config,
        issuers,
        sender,
        sender_role,
        recipient,
        recipient_role,
        shutdown,
    )
    .await
}

/// Connect the three storage identities and supervise all nine connections in [`run_journaled_registry_handoff_pair`].
///
/// Tenant and runtime services come only from each worker's Session scope,
/// Session lease tenant and outcome writer. Issuer public keys are explicit.
/// Scope, Session, principal and key refusals happen before any storage dial.
/// Cancellation during boot returns `Ok(None)` and never retries.
pub async fn run_configured_handoff<'a, I, P>(
    config: HandoffJournalConfig,
    issuers: JournalIssuers,
    sender: JournaledHandoffWorker<'a, I, P>,
    sender_role: RegistryHandoffSender<'a>,
    recipient: JournaledHandoffWorker<'a, I, P>,
    recipient_role: RegistryHandoffRecipient<'a>,
    shutdown: CancellationToken,
) -> Result<Option<()>, ConfiguredJournalHandoffError>
where
    I: RuntimePlanInterpreter + 'static,
    P: SessionAdmissionLease + 'static,
{
    let pins = pins_from_workers(
        WorkerIdentity {
            scope: &sender.pins.scope,
            tenant: sender.lease.tenant(),
            writer: &sender.host.outcome_writer,
        },
        WorkerIdentity {
            scope: &recipient.pins.scope,
            tenant: recipient.lease.tenant(),
            writer: &recipient.host.outcome_writer,
        },
        issuers,
    )?;
    let boot = tokio::select! {
        biased;
        () = shutdown.cancelled() => return Ok(None),
        boot = HandoffJournalBoot::connect(config, pins) => boot?,
    };
    Ok(run_journaled_registry_handoff_pair(
        boot.connections(),
        sender,
        sender_role,
        recipient,
        recipient_role,
        shutdown,
    )
    .await?)
}
