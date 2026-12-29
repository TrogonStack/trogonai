//! One preissued Team handoff under the writer's invalidation watch.

use async_nats::jetstream::Context;
use tokio_util::sync::CancellationToken;
use trogon_model_access::provider_connection::session_rpc::{ManagedAssignment, SessionStorage};
use trogon_nats::NatsConfig;
use trogon_secrets_client::SessionLeaseClientConfig;
use trogon_session_plan::{ManagedPlanSourceLease, PlanOwners};

use super::{MonitoredSessionWriter, MonitoredSessionWriterError};

pub use trogon_model_access::provider_connection::session_rpc::HandoffRole;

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
    /// approvals. A signed decline can complete the exchange without a review.
    /// Cancellation or authority loss can race with a committed acknowledgment.
    /// Reconcile delivery before starting a replacement. Never resend on shutdown.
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
            worker
                .run_handoff_once(team, role, stop.cancelled())
                .await
                .map_err(MonitoredSessionWriterError::Handoff)
        })
        .await
        .map(Option::flatten)
    }
}
