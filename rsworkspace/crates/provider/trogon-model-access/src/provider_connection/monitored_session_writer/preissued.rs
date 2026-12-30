//! One preissued or owner-issued Team handoff under the writer's invalidation watch.

use async_nats::jetstream::Context;
use tokio_util::sync::CancellationToken;
use trogon_nats::NatsConfig;
use trogon_secrets_client::SessionLeaseClientConfig;
use trogon_session_plan::{ManagedPlanSourceLease, PlanOwners};

use super::super::session_rpc::{ManagedAssignment, SessionStorage};
use super::{MonitoredSessionWriter, MonitoredSessionWriterError};

pub use super::super::session_rpc::{HandoffRole, OwnedHandoffRole};

/// Deployment inputs for one installed guest. Supply dedicated TLS identities
/// for monitoring, lease requests, Session RPC and the Team assignment store.
/// The Peer and ACP responder connections belong to the preissued review.
pub struct MonitoredHandoff<'a, O, R = HandoffRole<'a>> {
    pub monitor: &'a NatsConfig,
    pub writer: &'a NatsConfig,
    pub team: &'a Context,
    pub lease: SessionLeaseClientConfig,
    pub storage: SessionStorage,
    pub assignment: ManagedAssignment<O>,
    pub role: R,
}

/// Exclusive assignment authority is only accepted by the owner entry point.
pub type MonitoredOwnedHandoff<'a, O> = MonitoredHandoff<'a, O, OwnedHandoffRole<'a>>;

enum Dispatch<'a> {
    Preissued(HandoffRole<'a>),
    Owned(OwnedHandoffRole<'a>),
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
        handoff.run(shutdown, Dispatch::Preissued).await
    }

    /// Serve one owner-issued handoff under the same invalidation watch as
    /// preissued handoffs. Exclusive inventory is issued from the typed role.
    /// Cancellation or authority loss can race with a committed acknowledgment.
    /// Reconcile delivery before starting a replacement. Never resend on shutdown.
    pub async fn run_owned_handoff<O>(
        handoff: MonitoredOwnedHandoff<'_, O>,
        shutdown: CancellationToken,
    ) -> Result<Option<()>, MonitoredSessionWriterError>
    where
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
    {
        handoff.run(shutdown, Dispatch::Owned).await
    }
}

impl<'a, O, R> MonitoredHandoff<'a, O, R>
where
    O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
{
    async fn run(
        self,
        shutdown: CancellationToken,
        dispatch: fn(R) -> Dispatch<'a>,
    ) -> Result<Option<()>, MonitoredSessionWriterError> {
        let Self {
            monitor,
            writer,
            team,
            lease,
            storage,
            assignment,
            role,
        } = self;
        let stop = shutdown.child_token();
        MonitoredSessionWriter::run_until_shutdown(monitor, writer, lease, shutdown, move |writer| async move {
            let worker = storage
                .attach_managed_worker(assignment, &writer)
                .await
                .map_err(|_| MonitoredSessionWriterError::Attach)?;
            match dispatch(role) {
                Dispatch::Preissued(role) => Box::pin(worker.run_handoff_once(team, role, stop.cancelled())).await,
                Dispatch::Owned(role) => Box::pin(worker.run_owned_handoff_once(team, role, stop.cancelled())).await,
            }
            .map_err(MonitoredSessionWriterError::Handoff)
        })
        .await
        .map(Option::flatten)
    }
}
