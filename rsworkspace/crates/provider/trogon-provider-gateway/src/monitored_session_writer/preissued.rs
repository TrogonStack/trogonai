//! One preissued Team handoff under the writer's invalidation watch.

use async_nats::jetstream::Context;
use tokio_util::sync::CancellationToken;
use trogon_model_access::provider_connection::session_rpc::{
    ManagedAssignment, PreissuedAssignment, PreissuedSessionReview, SenderReconnect, SessionStorage,
};
use trogon_model_access::provider_connection::validation::session::SenderRecoveryJournal;
use trogon_nats::NatsConfig;
use trogon_secrets_client::SessionLeaseClientConfig;
use trogon_session_plan::{ManagedPlanSourceLease, PlanOwners};
use trogon_team_rpc::DirectAssignment;

use super::{MonitoredSessionWriter, MonitoredSessionWriterError};

/// Only the deployment owner can select a role and its correlation pins.
pub enum HandoffRole<'a> {
    /// Retain the request before dispatch and consume its correlated reply.
    Sender {
        rpc: &'a NatsConfig,
        review: PreissuedSessionReview,
        assignment: DirectAssignment,
        journal: &'a SenderRecoveryJournal,
    },
    /// Receive a pinned assignment under the owner's autonomous or signed review policy.
    Recipient {
        rpc: &'a NatsConfig,
        review: PreissuedSessionReview,
        assignment: PreissuedAssignment,
    },
    /// Confirm a sealed completion without sending again or starting an ACP responder.
    RecoverSender {
        journal: &'a SenderRecoveryJournal,
        connection: SenderReconnect,
    },
}

/// Deployment inputs for one installed guest. Supply dedicated TLS identities
/// for monitoring, lease requests, Session RPC and the Team assignment store.
/// The Peer and ACP responder connections belong to the preissued review.
pub struct MonitoredHandoff<'a, O> {
    pub monitor: &'a NatsConfig,
    pub writer: &'a NatsConfig,
    pub team: &'a Context,
    pub lease: SessionLeaseClientConfig,
    pub storage: SessionStorage,
    pub assignment: ManagedAssignment<O>,
    pub role: HandoffRole<'a>,
}

impl MonitoredSessionWriter {
    /// Serve one supervised handoff from the existing Session and independent
    /// approvals. Only `Ok(Some(()))` confirms completion. On cancellation or
    /// authority loss, reconcile delivery before starting a replacement.
    pub async fn run_preissued_handoff<O>(
        handoff: MonitoredHandoff<'_, O>,
        shutdown: CancellationToken,
    ) -> Result<Option<()>, MonitoredSessionWriterError>
    where
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
    {
        let MonitoredHandoff {
            monitor,
            writer,
            team,
            lease,
            storage,
            assignment,
            role,
        } = handoff;
        let stop = shutdown.child_token();
        Self::run_until_shutdown(monitor, writer, lease, shutdown, move |writer| async move {
            let worker = storage
                .attach_managed_worker(assignment, &writer)
                .await
                .map_err(|_| MonitoredSessionWriterError::Attach)?;
            match role {
                HandoffRole::Recipient {
                    rpc,
                    review,
                    assignment,
                } => {
                    Box::pin(worker.run_preissued_session_assignment_once(
                        rpc,
                        team,
                        review,
                        assignment,
                        stop.cancelled(),
                    ))
                    .await
                }
                HandoffRole::Sender {
                    rpc,
                    review,
                    assignment,
                    journal,
                } => {
                    Box::pin(worker.run_journaled_session_reply_once(
                        rpc,
                        team,
                        review,
                        assignment,
                        journal,
                        stop.cancelled(),
                    ))
                    .await
                }
                HandoffRole::RecoverSender { journal, connection } => {
                    Box::pin(worker.recover_journaled_session_reply_once(team, journal, connection))
                        .await
                        .map(Some)
                }
            }
            .map_err(MonitoredSessionWriterError::Handoff)
        })
        .await
        .map(Option::flatten)
    }
}
