//! One preissued or owner-issued Team handoff under the writer's invalidation watch.

mod pair;

use async_nats::jetstream::Context;
use tokio_util::sync::CancellationToken;
use trogon_nats::NatsConfig;
use trogon_secrets_client::SessionLeaseClientConfig;
use trogon_session_plan::{ManagedPlanSourceLease, PlanOwners};

use super::super::session_rpc::{ManagedAssignment, PairGate, SessionStorage};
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
    Preissued(HandoffRole<'a>, Option<PairGate>),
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
        handoff.run(shutdown, |role| Dispatch::Preissued(role, None)).await
    }

    /// Serve complementary fresh Sender and Recipient preissued handoffs under
    /// independent invalidation watches. Rejects recovery roles, mismatched
    /// tenants, shared Sessions and incoherent direct routes before any I/O.
    /// Both workers compare the Project and exact directed Peer identities
    /// from the two verified assignments before either can enroll.
    /// Cancellation or either failure stops the sibling promptly. Only both
    /// confirmed completions count as success. Never retries or detaches work.
    pub async fn run_preissued_handoff_pair<O>(
        left: MonitoredHandoff<'_, O>,
        right: MonitoredHandoff<'_, O>,
        shutdown: CancellationToken,
    ) -> Result<Option<()>, MonitoredSessionWriterError>
    where
        O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
    {
        pair::require_preissued_pair(&left, &right)?;
        let (left_gate, right_gate) = PairGate::channel();
        let left_stop = shutdown.child_token();
        let right_stop = shutdown.child_token();
        pair::confirm_both(
            Box::pin(left.run(left_stop.clone(), |role| Dispatch::Preissued(role, Some(left_gate)))),
            Box::pin(right.run(right_stop.clone(), |role| Dispatch::Preissued(role, Some(right_gate)))),
            shutdown,
            left_stop,
            right_stop,
        )
        .await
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
        dispatch: impl FnOnce(R) -> Dispatch<'a>,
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
                Dispatch::Preissued(role, gate) => {
                    Box::pin(worker.run_handoff_with_gate(team, role, gate, stop.cancelled())).await
                }
                Dispatch::Owned(role) => Box::pin(worker.run_owned_handoff_once(team, role, stop.cancelled())).await,
            }
            .map_err(MonitoredSessionWriterError::Handoff)
        })
        .await
        .map(Option::flatten)
    }
}
