//! Run either side of a supervised review on a pinned Ready Session.
//!
//! Claims preissued inventory or issues exclusive owner inventory, derives the
//! enrolled Peer run from that same launch, installs the owner's Session turn,
//! and invokes it only for a matching reserved prompt. Callers never receive an
//! interchangeable launch/run pair.

#[cfg(test)]
mod tests;

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use trogon_decider_runtime::{StreamAppend, StreamPosition, StreamRead};
use trogon_nats::NatsConfig;
use trogon_peer_nats::{PeerAccount, PeerRequesterConfig, PeerRpcClient};
use trogon_session_plan::{ManagedPlanSourceLease, ManagedReadyPlanIdentity, PlanOwners};
use trogon_session_store::{
    AssistantOutcomeAuthority, AssistantStartAuthority, SessionAdmissionLease, SessionFactCodec, SessionKey,
    UserMessageAuthority,
};
use trogon_team_nats::{
    TeamRuntimeInventory, TeamSessionAssignmentPublisher, TrustedTeamSessionRuntime, VerifiedBrokerAccount,
};
use trogon_team_rpc::{
    DirectAssignment, DirectRecovery, ExpectedAssignment, ReviewPromptStrategy, TrustedPeerRun, TrustedPeerRunError,
    run_enrolled_once, run_enrolled_sender_once,
};
use uuid::Uuid;

use super::super::validation::session::{
    ApprovedLaunch, ApprovedPrimaryAccess, ManagedTurnCall, OwnedPeerLaunch, ReadyEvidenceReader,
    SenderRecoveryJournal, TeamBindingError, VerifiedReadyRoute,
};
use super::{Caller, ManagedSessionWorker, OwnedSessionTurn, SessionPeerError, SessionWorker, TurnRequest};

/// Fail-closed outcomes for one supervised preissued Session review.
///
/// Display and debug retain only classification. They never include prompts,
/// replies, credentials or connection material.
#[derive(Debug, thiserror::Error)]
pub enum PreissuedSessionReviewError {
    #[error(transparent)]
    Session(#[from] SessionPeerError),
    #[error(transparent)]
    Review(#[from] TrustedPeerRunError),
    #[error("invalid Session turn arguments")]
    Turn,
}

impl From<TeamBindingError> for PreissuedSessionReviewError {
    fn from(error: TeamBindingError) -> Self {
        Self::Session(SessionPeerError::Peer(error))
    }
}

/// Restricted connections and assignment pins supplied by the Session owner.
/// The responder must have its own identity. The Peer client also carries
/// ACP client grants for this Session. Only signed review needs input grants.
pub struct PreissuedSessionReview {
    pub broker: VerifiedBrokerAccount,
    pub peer: PeerRequesterConfig,
    pub client: async_nats::Client,
    pub responder: async_nats::Client,
    pub acp_prefix: String,
    pub revision: StreamPosition,
    pub turn_id: Uuid,
}

/// The launch owner fixes the expected sender and input policy before enrollment.
/// Never select this mode from Peer text or from the result of an input request.
pub enum PreissuedAssignment {
    /// Accept an original from this sender without requesting human input.
    Autonomous(ExpectedAssignment),
    /// Require a signed choice before invoking the guest.
    SignedReview(ExpectedAssignment),
}

/// Trusted execution-owner mapping for one Ready Session handoff.
///
/// The owner supplies this runtime and expiry so the installed path can issue
/// and retire an exclusive assignment through [`OwnedPeerLaunch::new`].
/// Only the authenticated execution owner can supply the mapping. Never
/// derive it from Peer text or worker flags.
pub struct OwnedSessionAssignment {
    pub runtime: TrustedTeamSessionRuntime,
    /// Unix milliseconds. Ownership also ends at the first approval deadline.
    pub expires_at_ms: u64,
}

impl OwnedSessionAssignment {
    /// Resolve an owner's restricted Peer configuration against independent
    /// provisioning before issuing an exclusive assignment for this launch.
    pub async fn from_inventory(
        ready: &VerifiedReadyRoute,
        connection: &PreissuedSessionReview,
        inventory: &TeamRuntimeInventory,
        expires_at_ms: u64,
    ) -> Result<Self, PreissuedSessionReviewError> {
        let PeerAccount::TenantAccount { tenant } = connection.peer.account() else {
            return Err(TeamBindingError::Assignment.into());
        };
        if connection.broker.as_str() != ready.launch().tenant.as_str() {
            return Err(TeamBindingError::Assignment.into());
        }
        let runtime = inventory
            .resolve(
                ready.identity(),
                &connection.broker,
                tenant.as_str(),
                connection.peer.caller().as_str(),
                expires_at_ms,
            )
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        require_live_expiry(expires_at_ms)?;
        Ok(Self { runtime, expires_at_ms })
    }
}

pub(super) enum TurnRole<'a> {
    Review(Option<ExpectedAssignment>),
    Autonomous(ExpectedAssignment),
    Sender(DirectAssignment, Option<&'a SenderRecoveryJournal>),
}

impl From<PreissuedAssignment> for TurnRole<'_> {
    fn from(assignment: PreissuedAssignment) -> Self {
        match assignment {
            PreissuedAssignment::Autonomous(sender) => Self::Autonomous(sender),
            PreissuedAssignment::SignedReview(sender) => Self::Review(Some(sender)),
        }
    }
}

/// How this Ready handoff obtains Peer inventory before ownership starts.
pub(super) enum LaunchInventory<'a> {
    /// Claim independently preissued nonexclusive inventory.
    Preissued,
    /// Confirm the issuer receipt and both runtime owners at a pinned revision.
    Checked {
        gate: Option<super::pair_gate::PairGate>,
        inventory: &'a TeamRuntimeInventory,
        expected_revision: NonZeroU64,
    },
    /// Issue exclusive inventory from the trusted execution owner.
    Owned(OwnedSessionAssignment),
}

/// Shared launch, run and optional sender retention after Ready verification.
struct PreparedInstalledPeer<'a> {
    launch: OwnedPeerLaunch,
    turn: InstalledTurn<'a>,
    confirm_reply: bool,
}

struct InstalledTurn<'a> {
    run: TrustedPeerRun,
    retention: Option<SenderRetention<'a>>,
    client: async_nats::Client,
    responder: async_nats::Client,
    revision: StreamPosition,
    turn_id: Uuid,
}

struct SenderRetention<'a> {
    journal: &'a SenderRecoveryJournal,
    inventory: RetainedInventory,
    request: DirectRecovery,
}

enum RetainedInventory {
    Preissued(Arc<ApprovedPrimaryAccess>, NonZeroU64),
    Exclusive,
}

fn require_turn(turn_id: Uuid) -> Result<(), PreissuedSessionReviewError> {
    if turn_id.is_nil() {
        return Err(PreissuedSessionReviewError::Turn);
    }
    Ok(())
}

pub(super) fn require_live_expiry(expires_at_ms: u64) -> Result<(), PreissuedSessionReviewError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TeamBindingError::Assignment)?;
    let now_ms = u64::try_from(now.as_millis()).map_err(|_| TeamBindingError::Assignment)?;
    if expires_at_ms <= now_ms {
        return Err(TeamBindingError::Assignment.into());
    }
    Ok(())
}

async fn claim_launch(
    inventory: LaunchInventory<'_>,
    ready: &VerifiedReadyRoute,
    broker: VerifiedBrokerAccount,
    js: &async_nats::jetstream::Context,
    peer: PeerRequesterConfig,
) -> Result<OwnedPeerLaunch, PreissuedSessionReviewError> {
    match inventory {
        LaunchInventory::Preissued => Ok(OwnedPeerLaunch::from_preissued(ready, broker, js, peer).await?),
        LaunchInventory::Checked {
            gate: _,
            inventory,
            expected_revision,
        } => {
            let assignments = TeamSessionAssignmentPublisher::open(js)
                .await
                .map_err(|_| TeamBindingError::Assignment)?;
            Ok(OwnedPeerLaunch::from_preissued_inventory(
                ready,
                broker,
                &assignments,
                peer,
                inventory,
                expected_revision,
            )
            .await?)
        }
        LaunchInventory::Owned(OwnedSessionAssignment { runtime, expires_at_ms }) => {
            // Match the preissued claim: refuse a broker that does
            // not pin this verified Ready route before ownership.
            if broker.as_str() != ready.launch().tenant.as_str() {
                return Err(TeamBindingError::Assignment.into());
            }
            require_live_expiry(expires_at_ms)?;
            Ok(OwnedPeerLaunch::new(broker, runtime, peer, expires_at_ms)?)
        }
    }
}

fn sender_retention<'a>(
    role: &TurnRole<'a>,
    access: Arc<ApprovedPrimaryAccess>,
    launch: &OwnedPeerLaunch,
    owned: bool,
) -> Result<Option<SenderRetention<'a>>, PreissuedSessionReviewError> {
    match role {
        TurnRole::Sender(assignment, Some(journal)) => Ok(Some(SenderRetention {
            journal,
            inventory: if owned {
                RetainedInventory::Exclusive
            } else {
                RetainedInventory::Preissued(access, launch.preissued_revision()?)
            },
            request: assignment.recovery(),
        })),
        _ => Ok(None),
    }
}

fn assign_enrolled_run(
    role: TurnRole<'_>,
    launch: OwnedPeerLaunch,
    acp_prefix: String,
    client: async_nats::Client,
    ready: &VerifiedReadyRoute,
) -> Result<(OwnedPeerLaunch, TrustedPeerRun), PreissuedSessionReviewError> {
    match role {
        TurnRole::Sender(assignment, _) => {
            let run = launch.trusted_peer_run(acp_prefix, NonZeroU32::MIN)?;
            Ok((launch, run.with_direct_assignment(assignment)?))
        }
        TurnRole::Autonomous(sender) => {
            let run = launch.trusted_peer_run(acp_prefix, NonZeroU32::MIN)?;
            Ok((launch, run.with_expected_assignment(sender)?))
        }
        TurnRole::Review(sender) => {
            let (launch, run) = launch.into_review_run(
                acp_prefix,
                NonZeroU32::MIN,
                client,
                ready,
                ReviewPromptStrategy::BeforePrompt,
            )?;
            let run = match sender {
                Some(sender) => run.with_expected_assignment(sender)?,
                None => run,
            };
            Ok((launch, run))
        }
    }
}

async fn prepare_installed_peer<'a>(
    mut inventory: LaunchInventory<'_>,
    role: TurnRole<'a>,
    ready: &VerifiedReadyRoute,
    access: Arc<ApprovedPrimaryAccess>,
    js: &async_nats::jetstream::Context,
    review: PreissuedSessionReview,
) -> Result<PreparedInstalledPeer<'a>, PreissuedSessionReviewError> {
    let PreissuedSessionReview {
        broker,
        peer,
        client,
        responder,
        acp_prefix,
        revision,
        turn_id,
    } = review;
    let confirm_reply = matches!(&role, TurnRole::Sender(..));
    let owned = matches!(inventory, LaunchInventory::Owned(_));
    let gate = match &mut inventory {
        LaunchInventory::Checked { gate, .. } => gate.take(),
        _ => None,
    };
    let launch = claim_launch(inventory, ready, broker, js, peer).await?;
    let retention = sender_retention(&role, access, &launch, owned)?;
    let (launch, run) = assign_enrolled_run(role, launch, acp_prefix, client.clone(), ready)?;
    if let Some(gate) = gate {
        gate.confirm(&ready.identity().project_id().value, &run).await?;
    }
    Ok(PreparedInstalledPeer {
        launch,
        turn: InstalledTurn {
            run,
            retention,
            client,
            responder,
            revision,
            turn_id,
        },
        confirm_reply,
    })
}

async fn enroll_installed_turn<L, C>(
    lease: &L,
    installed: InstalledTurn<'_>,
    rpc: &PeerRpcClient,
    turn: OwnedSessionTurn,
    confirm: Option<C>,
) -> Result<(), TrustedPeerRunError>
where
    L: SessionAdmissionLease,
    C: AsyncFnOnce(String) -> Result<(), TrustedPeerRunError>,
{
    let InstalledTurn {
        run,
        retention,
        client,
        responder,
        revision,
        turn_id,
    } = installed;
    lease.require_live().map_err(|_| TrustedPeerRunError::Assignment)?;
    if let Some(SenderRetention {
        journal,
        inventory,
        request,
    }) = retention
    {
        match inventory {
            RetainedInventory::Preissued(access, issued) => {
                journal.remember(&access, issued, revision, turn_id, &request).await?;
            }
            RetainedInventory::Exclusive => {
                turn.retain_owned_sender(journal, revision, turn_id, &request).await?;
            }
        }
        lease.require_live().map_err(|_| TrustedPeerRunError::Assignment)?;
    }
    let invoke = async move |prompt: String| {
        let answer = turn
            .run(revision, turn_id, prompt)
            .await
            .map_err(|_| std::io::Error::other("Session turn failed"))?;
        Ok(answer.text)
    };
    match confirm {
        Some(confirm) => run_enrolled_sender_once(rpc, client, responder, run, invoke, confirm).await,
        None => run_enrolled_once(rpc, client, responder, run, invoke).await,
    }
}

impl<S, A, C, E> SessionWorker<S, A, C, E, ApprovedLaunch>
where
    E: ReadyEvidenceReader + 'static,
    S: trogon_decider_runtime::StreamRead<SessionKey> + trogon_decider_runtime::StreamAppend<SessionKey> + 'static,
    A: UserMessageAuthority<PlanIdentity = ManagedReadyPlanIdentity>
        + AssistantStartAuthority
        + AssistantOutcomeAuthority
        + 'static,
    C: SessionFactCodec + 'static,
{
    /// Verify this worker’s Ready route, claim its preissued assignment and
    /// run one BeforePrompt enrolled review that spends the owned turn only after
    /// signed approval.
    ///
    /// Pass the pinned broker account and worker
    /// requester, already-restricted Peer/ACP clients, the owner's connection
    /// revision, a fresh turn id and a shutdown signal. Returns `Ok(None)` when
    /// shutdown wins before completion.
    pub async fn run_preissued_session_review_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        review: PreissuedSessionReview,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        self.run_installed_turn(
            nats,
            js,
            review,
            LaunchInventory::Preissued,
            TurnRole::Review(None),
            shutdown,
        )
        .await
    }

    /// Consume one original from the assigned sender. Both modes require the
    /// independently approved Ready launch and model. A failed signed review
    /// ends the attempt without starting an autonomous turn.
    pub async fn run_preissued_session_assignment_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        review: PreissuedSessionReview,
        assignment: PreissuedAssignment,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let role = TurnRole::from(assignment);
        self.run_installed_turn(nats, js, review, LaunchInventory::Preissued, role, shutdown)
            .await
    }

    /// Claim the sender's assignment and send on the enrolled attachment.
    /// The same attachment consumes only the reply pinned by the send receipt.
    pub async fn run_preissued_session_reply_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        sender: PreissuedSessionReview,
        assignment: DirectAssignment,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        self.run_installed_turn(
            nats,
            js,
            sender,
            LaunchInventory::Preissued,
            TurnRole::Sender(assignment, None),
            shutdown,
        )
        .await
    }

    /// Retain one encrypted request identity per Ready attempt. A journal
    /// conflict or unavailable sealing authority stops the sender before send.
    pub async fn run_journaled_session_reply_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        sender: PreissuedSessionReview,
        assignment: DirectAssignment,
        journal: &SenderRecoveryJournal,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        self.run_installed_turn(
            nats,
            js,
            sender,
            LaunchInventory::Preissued,
            TurnRole::Sender(assignment, Some(journal)),
            shutdown,
        )
        .await
    }

    /// Issue exclusive owner inventory and consume one original from the
    /// assigned sender. Ready and model approvals stay independent. Expired or
    /// invalid owner mappings fail before any ownership write.
    pub async fn run_owned_session_assignment_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        review: PreissuedSessionReview,
        inventory: OwnedSessionAssignment,
        assignment: PreissuedAssignment,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let role = TurnRole::from(assignment);
        self.run_installed_turn(nats, js, review, LaunchInventory::Owned(inventory), role, shutdown)
            .await
    }

    /// Issue exclusive owner inventory and send on the enrolled attachment.
    /// The same attachment consumes only the reply pinned by the send receipt.
    pub async fn run_owned_session_reply_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        sender: PreissuedSessionReview,
        inventory: OwnedSessionAssignment,
        assignment: DirectAssignment,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        self.run_installed_turn(
            nats,
            js,
            sender,
            LaunchInventory::Owned(inventory),
            TurnRole::Sender(assignment, None),
            shutdown,
        )
        .await
    }

    async fn run_installed_turn(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        review: PreissuedSessionReview,
        inventory: LaunchInventory<'_>,
        role: TurnRole<'_>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let PreissuedSessionReview { revision, turn_id, .. } = review;
        require_turn(turn_id)?;
        tokio::pin!(shutdown);
        // All operations before installation are reads. Resolve the route
        // from this worker’s approval so callers cannot swap Ready attempts.
        let (lease, prepared, confirm) = tokio::select! {
            biased;
            () = &mut shutdown => return Ok(None),
            assignment = async {
                let access = &self.access;
                let lease = self.routes.review_lease(access).map_err(TeamBindingError::from)?;
                let digest = trogon_session_store::wire::Digest {
                    algorithm: "sha256".into(),
                    value: access.plan_digest.to_vec(),
                };
                let ready = self.routes.verify_ready(
                    &self.runtime, &access.reader, &access.key, &access.attempt, &digest,
                ).await.map_err(TeamBindingError::from)?;
                let prepared = prepare_installed_peer(
                    inventory,
                    role,
                    &ready,
                    access.clone(),
                    js,
                    review,
                )
                .await?;
                let confirm = prepared.confirm_reply.then(|| {
                    self.reply_confirmation(ready.identity(), revision, turn_id)
                });
                Ok::<_, PreissuedSessionReviewError>((lease, prepared, confirm))
            } => assignment?,
        };
        lease.require_live().map_err(|_| TeamBindingError::Assignment)?;
        let PreparedInstalledPeer {
            launch,
            turn: installed,
            ..
        } = prepared;
        let outcome = self
            .run_with_owned_session_turn(
                nats,
                js,
                launch,
                installed.client.clone(),
                |rpc, turn| async move { enroll_installed_turn(&lease, installed, &rpc, turn, confirm).await },
                shutdown,
            )
            .await?;
        outcome.transpose().map_err(Into::into)
    }

    // Retain only the installed owner’s route and receipt coordinates. The
    // recovery callback receives the re-rendered batch and no invocation handle.
    pub(in crate::provider_connection) fn reply_confirmation(
        &self,
        identity: &ManagedReadyPlanIdentity,
        revision: StreamPosition,
        id: Uuid,
    ) -> impl AsyncFnOnce(String) -> Result<(), TrustedPeerRunError> + use<S, A, C, E> {
        let routes = self.routes.clone();
        let runtime = self.runtime.clone();
        let access = self.access.clone();
        let host = self.host.clone();
        let project = identity.project_id().value.clone();
        let connection = identity.primary().route.connection_id.value.clone();
        async move |frame: String| {
            let caller = Caller {
                tenant: access.tenant.clone(),
                person: access.reader.clone(),
            };
            let request = TurnRequest {
                project: &project,
                connection: &connection,
                revision,
                id,
                text: &frame,
            };
            routes
                .confirm_completed_turn(&runtime, &access, &caller, request, host)
                .await
                .map(|_| ())
                .map_err(|_| TrustedPeerRunError::Run)
        }
    }
}

impl<S, O, C, E> ManagedSessionWorker<S, O, C, E, ApprovedLaunch>
where
    E: ReadyEvidenceReader + 'static,
    S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
    O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
    C: SessionFactCodec + 'static,
{
    /// Consume one original from the assigned sender under managed turn
    /// admission. Approvals stay read-only; Ready and model grants stay independent.
    pub async fn run_preissued_session_assignment_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        review: PreissuedSessionReview,
        assignment: PreissuedAssignment,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let role = TurnRole::from(assignment);
        self.run_installed_turn(nats, js, review, LaunchInventory::Preissued, role, shutdown)
            .await
    }

    /// Claim the sender's assignment and send on the enrolled attachment under
    /// managed turn admission. The same attachment consumes only the reply
    /// pinned by the send receipt.
    pub async fn run_preissued_session_reply_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        sender: PreissuedSessionReview,
        assignment: DirectAssignment,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        self.run_installed_turn(
            nats,
            js,
            sender,
            LaunchInventory::Preissued,
            TurnRole::Sender(assignment, None),
            shutdown,
        )
        .await
    }

    /// Issue exclusive owner inventory and consume one original under managed
    /// turn admission. Expired or invalid owner mappings fail before ownership.
    pub async fn run_owned_session_assignment_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        review: PreissuedSessionReview,
        inventory: OwnedSessionAssignment,
        assignment: PreissuedAssignment,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let role = TurnRole::from(assignment);
        self.run_installed_turn(nats, js, review, LaunchInventory::Owned(inventory), role, shutdown)
            .await
    }

    /// Retain one encrypted request identity per Ready attempt. A journal
    /// conflict or unavailable sealing authority stops the sender before send.
    pub async fn run_journaled_session_reply_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        sender: PreissuedSessionReview,
        assignment: DirectAssignment,
        journal: &SenderRecoveryJournal,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        self.run_installed_turn(
            nats,
            js,
            sender,
            LaunchInventory::Preissued,
            TurnRole::Sender(assignment, Some(journal)),
            shutdown,
        )
        .await
    }

    /// Issue exclusive owner inventory and send on the enrolled attachment
    /// under managed turn admission.
    pub async fn run_owned_session_reply_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        sender: PreissuedSessionReview,
        inventory: OwnedSessionAssignment,
        assignment: DirectAssignment,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        self.run_installed_turn(
            nats,
            js,
            sender,
            LaunchInventory::Owned(inventory),
            TurnRole::Sender(assignment, None),
            shutdown,
        )
        .await
    }

    pub(super) async fn run_retained_owned_reply(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        sender: PreissuedSessionReview,
        inventory: OwnedSessionAssignment,
        retained: (DirectAssignment, &SenderRecoveryJournal),
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let (assignment, journal) = retained;
        self.run_installed_turn(
            nats,
            js,
            sender,
            LaunchInventory::Owned(inventory),
            TurnRole::Sender(assignment, Some(journal)),
            shutdown,
        )
        .await
    }

    pub(super) async fn run_installed_turn(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        review: PreissuedSessionReview,
        inventory: LaunchInventory<'_>,
        role: TurnRole<'_>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let PreissuedSessionReview { revision, turn_id, .. } = review;
        require_turn(turn_id)?;
        tokio::pin!(shutdown);
        // All operations before installation are reads. Resolve the route
        // from this worker’s approval so callers cannot swap Ready attempts.
        let (lease, prepared, confirm) = tokio::select! {
            biased;
            () = &mut shutdown => return Ok(None),
            assignment = async {
                let access = &self.access;
                let lease = self.routes.review_lease(access).map_err(TeamBindingError::from)?;
                let digest = trogon_session_store::wire::Digest {
                    algorithm: "sha256".into(),
                    value: access.plan_digest.to_vec(),
                };
                let reads = self
                    .runtime
                    .turn_reader(&access.tenant, &access.key)
                    .map_err(|_| TeamBindingError::Assignment)?;
                let ready = self.routes.verify_ready(
                    &reads, &access.reader, &access.key, &access.attempt, &digest,
                ).await.map_err(TeamBindingError::from)?;
                let prepared = prepare_installed_peer(
                    inventory,
                    role,
                    &ready,
                    access.clone(),
                    js,
                    review,
                )
                .await?;
                let confirm = prepared.confirm_reply.then(|| {
                    self.reply_confirmation(ready.identity(), revision, turn_id)
                });
                Ok::<_, PreissuedSessionReviewError>((lease, prepared, confirm))
            } => assignment?,
        };
        lease.require_live().map_err(|_| TeamBindingError::Assignment)?;
        let PreparedInstalledPeer {
            launch,
            turn: installed,
            ..
        } = prepared;
        let outcome = self
            .run_with_owned_session_turn(
                nats,
                js,
                launch,
                installed.client.clone(),
                |rpc, turn| async move { enroll_installed_turn(&lease, installed, &rpc, turn, confirm).await },
                shutdown,
            )
            .await?;
        outcome.transpose().map_err(Into::into)
    }

    // Confirm through watched turn inventory. Never mints approvals.
    pub(in crate::provider_connection) fn reply_confirmation(
        &self,
        identity: &ManagedReadyPlanIdentity,
        revision: StreamPosition,
        id: Uuid,
    ) -> impl AsyncFnOnce(String) -> Result<(), TrustedPeerRunError> + use<S, O, C, E> {
        let routes = self.routes.clone();
        let runtime = self.runtime.clone();
        let access = self.access.clone();
        let approvals = self.approvals.clone();
        let host = self.host.clone();
        let project = identity.project_id().value.clone();
        let connection = identity.primary().route.connection_id.value.clone();
        async move |frame: String| {
            let caller = Caller {
                tenant: access.tenant.clone(),
                person: access.reader.clone(),
            };
            let request = TurnRequest {
                project: &project,
                connection: &connection,
                revision,
                id,
                text: &frame,
            };
            routes
                .confirm_watched_turn(
                    &runtime,
                    ManagedTurnCall {
                        access: &access,
                        approval: crate::provider_connection::validation::session::TurnInventory::Immediate(&approvals),
                        caller: &caller,
                        request,
                        host,
                    },
                )
                .await
                .map(|_| ())
                .map_err(|_| TrustedPeerRunError::Run)
        }
    }
}
