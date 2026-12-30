//! Typed role dispatch for one supervised Team Session handoff.

use std::num::NonZeroU64;

use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_nats::NatsConfig;
use trogon_session_plan::{ManagedPlanSourceLease, PlanOwners};
use trogon_session_store::{SessionFactCodec, SessionKey};
use trogon_team_nats::TeamRuntimeInventory;
use trogon_team_rpc::DirectAssignment;

use super::super::validation::session::{ApprovedLaunch, ReadyEvidenceReader, SenderRecoveryJournal};
use super::pair_gate::PairGate;
use super::preissued_review::{LaunchInventory, TurnRole};
use super::{
    ManagedSessionWorker, OwnedSessionAssignment, PreissuedAssignment, PreissuedSessionReview,
    PreissuedSessionReviewError, SenderReconnect,
};

/// Only the deployment owner can select a role and its correlation pins.
/// For a new enrollment, supply the assignment issuer's revision alongside
/// read access to both runtime owners. The Session turn revision is unrelated.
pub enum HandoffRole<'a> {
    /// Retain the request before dispatch and consume its correlated reply.
    Sender {
        rpc: &'a NatsConfig,
        review: PreissuedSessionReview,
        assignment: DirectAssignment,
        journal: &'a SenderRecoveryJournal,
        inventory: &'a TeamRuntimeInventory,
        expected_revision: NonZeroU64,
    },
    /// Receive a pinned assignment under the owner's autonomous or signed review policy.
    Recipient {
        rpc: &'a NatsConfig,
        review: PreissuedSessionReview,
        assignment: PreissuedAssignment,
        inventory: &'a TeamRuntimeInventory,
        expected_revision: NonZeroU64,
    },
    /// Confirm a sealed completion without sending again or starting an ACP responder.
    RecoverSender {
        journal: &'a SenderRecoveryJournal,
        connection: SenderReconnect,
    },
}

/// Fresh sender pins for a registry pair. Recovery comes from the journal
/// supervisor callback, never from a caller-supplied replacement.
pub struct RegistryHandoffSender<'a> {
    pub rpc: &'a NatsConfig,
    pub review: PreissuedSessionReview,
    pub assignment: DirectAssignment,
    pub inventory: &'a TeamRuntimeInventory,
    pub expected_revision: NonZeroU64,
}

/// Fresh recipient pins for a registry pair. Completions come from the
/// journal supervisor callback, never from a caller-supplied replacement.
pub struct RegistryHandoffRecipient<'a> {
    pub rpc: &'a NatsConfig,
    pub review: PreissuedSessionReview,
    pub assignment: PreissuedAssignment,
    pub inventory: &'a TeamRuntimeInventory,
    pub expected_revision: NonZeroU64,
}

impl<'a> RegistryHandoffSender<'a> {
    /// Borrow the recovery journal installed by the journal supervisor.
    /// The journal lives only for the supervisor callback; longer-lived role
    /// pins coerce down to that borrow.
    pub fn with_recovery<'j>(self, journal: &'j SenderRecoveryJournal) -> HandoffRole<'j>
    where
        'a: 'j,
    {
        HandoffRole::Sender {
            rpc: self.rpc,
            review: self.review,
            assignment: self.assignment,
            journal,
            inventory: self.inventory,
            expected_revision: self.expected_revision,
        }
    }
}

impl<'a> RegistryHandoffRecipient<'a> {
    pub fn into_role(self) -> HandoffRole<'a> {
        HandoffRole::Recipient {
            rpc: self.rpc,
            review: self.review,
            assignment: self.assignment,
            inventory: self.inventory,
            expected_revision: self.expected_revision,
        }
    }
}

/// Owner-issued inventory roles. Distinct from [`HandoffRole`] so preissued
/// dispatch cannot accept exclusive owner assignments.
pub enum OwnedHandoffRole<'a> {
    /// Issue exclusive inventory and send on the enrolled attachment.
    Sender {
        rpc: &'a NatsConfig,
        review: PreissuedSessionReview,
        inventory: OwnedSessionAssignment,
        assignment: DirectAssignment,
    },
    /// Seal the assignment and binding revisions before sending.
    JournaledSender {
        rpc: &'a NatsConfig,
        review: PreissuedSessionReview,
        inventory: OwnedSessionAssignment,
        assignment: DirectAssignment,
        journal: &'a SenderRecoveryJournal,
    },
    /// Reconnect under the original supervisor without issuing either record.
    RecoverSender {
        journal: &'a SenderRecoveryJournal,
        connection: SenderReconnect,
        inventory: OwnedSessionAssignment,
    },
    /// Issue exclusive inventory and consume one original from the assigned sender.
    Recipient {
        rpc: &'a NatsConfig,
        review: PreissuedSessionReview,
        inventory: OwnedSessionAssignment,
        assignment: PreissuedAssignment,
    },
}

impl<S, O, C, E> ManagedSessionWorker<S, O, C, E, ApprovedLaunch>
where
    E: ReadyEvidenceReader + 'static,
    S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
    O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
    C: SessionFactCodec + 'static,
{
    /// Dispatch one supervised handoff by typed role. Only `Ok(Some(()))`
    /// confirms protocol completion, including a signed decline. Cancellation
    /// can return `Ok(None)` after a durable effect. Reconcile before retrying.
    pub async fn run_handoff_once(
        self,
        team: &async_nats::jetstream::Context,
        role: HandoffRole<'_>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        self.run_handoff_with_gate(team, role, None, shutdown).await
    }

    pub(in crate::provider_connection) async fn run_handoff_with_gate(
        self,
        team: &async_nats::jetstream::Context,
        role: HandoffRole<'_>,
        gate: Option<PairGate>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let (rpc, review, inventory, expected_revision, turn) = match role {
            HandoffRole::Recipient {
                rpc,
                review,
                assignment,
                inventory,
                expected_revision,
            } => (rpc, review, inventory, expected_revision, TurnRole::from(assignment)),
            HandoffRole::Sender {
                rpc,
                review,
                assignment,
                journal,
                inventory,
                expected_revision,
            } => (
                rpc,
                review,
                inventory,
                expected_revision,
                TurnRole::Sender(assignment, Some(journal)),
            ),
            HandoffRole::RecoverSender { journal, connection } => {
                tokio::pin!(shutdown);
                return tokio::select! {
                    biased;
                    () = &mut shutdown => Ok(None),
                    result = Box::pin(
                        self.recover_journaled_session_reply_once(team, journal, connection),
                    ) => result.map(Some),
                };
            }
        };
        let checked = LaunchInventory::Checked {
            gate,
            inventory,
            expected_revision,
        };
        Box::pin(self.run_installed_turn(rpc, team, review, checked, turn, shutdown)).await
    }

    /// Dispatch one owner-issued handoff by typed role. Only `Ok(Some(()))`
    /// confirms protocol completion, including a signed decline. Cancellation
    /// can return `Ok(None)` after a durable effect. Reconcile before retrying.
    pub async fn run_owned_handoff_once(
        self,
        team: &async_nats::jetstream::Context,
        role: OwnedHandoffRole<'_>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        match role {
            OwnedHandoffRole::JournaledSender {
                rpc,
                review,
                inventory,
                assignment,
                journal,
            } => {
                Box::pin(self.run_retained_owned_reply(rpc, team, review, inventory, (assignment, journal), shutdown))
                    .await
            }
            OwnedHandoffRole::RecoverSender {
                journal,
                connection,
                inventory,
            } => {
                tokio::pin!(shutdown);
                tokio::select! {
                    biased;
                    () = &mut shutdown => Ok(None),
                    result = Box::pin(self.recover_owned_reply(team, journal, connection, inventory)) => result.map(Some),
                }
            }
            OwnedHandoffRole::Recipient {
                rpc,
                review,
                inventory,
                assignment,
            } => {
                Box::pin(self.run_owned_session_assignment_once(rpc, team, review, inventory, assignment, shutdown))
                    .await
            }
            OwnedHandoffRole::Sender {
                rpc,
                review,
                inventory,
                assignment,
            } => Box::pin(self.run_owned_session_reply_once(rpc, team, review, inventory, assignment, shutdown)).await,
        }
    }
}
