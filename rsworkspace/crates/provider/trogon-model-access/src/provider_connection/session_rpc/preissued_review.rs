//! Run either side of a supervised review on a preissued Ready Session.
//!
//! Claims pinned inventory, derives the enrolled Peer run from that same claim,
//! installs the owner's Session turn, and invokes it only for a matching
//! reserved prompt. Callers never receive an interchangeable launch/run pair.

#[cfg(test)]
mod tests;

use std::num::NonZeroU32;

use trogon_decider_runtime::StreamPosition;
use trogon_nats::NatsConfig;
use trogon_peer_nats::PeerRequesterConfig;
use trogon_session_plan::ManagedReadyPlanIdentity;
use trogon_session_store::{
    AssistantOutcomeAuthority, AssistantStartAuthority, SessionAdmissionLease, SessionFactCodec, SessionKey,
    UserMessageAuthority,
};
use trogon_team_nats::VerifiedBrokerAccount;
use trogon_team_rpc::{
    DirectAssignment, ExpectedAssignment, ReviewPromptStrategy, TrustedPeerRunError, run_enrolled_once,
    run_enrolled_sender_once,
};
use uuid::Uuid;

use super::super::validation::session::{ApprovedLaunch, OwnedPeerLaunch, ReadyEvidenceReader, TeamBindingError};
use super::{Caller, SessionPeerError, SessionWorker, TurnRequest};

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

enum TurnRole {
    Review(Option<ExpectedAssignment>),
    Autonomous(ExpectedAssignment),
    Sender(DirectAssignment),
}

fn require_turn(turn_id: Uuid) -> Result<(), PreissuedSessionReviewError> {
    if turn_id.is_nil() {
        return Err(PreissuedSessionReviewError::Turn);
    }
    Ok(())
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
        self.run_preissued_turn(nats, js, review, TurnRole::Review(None), shutdown)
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
        let role = match assignment {
            PreissuedAssignment::Autonomous(sender) => TurnRole::Autonomous(sender),
            PreissuedAssignment::SignedReview(sender) => TurnRole::Review(Some(sender)),
        };
        self.run_preissued_turn(nats, js, review, role, shutdown).await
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
        self.run_preissued_turn(nats, js, sender, TurnRole::Sender(assignment), shutdown)
            .await
    }

    async fn run_preissued_turn(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        review: PreissuedSessionReview,
        role: TurnRole,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        let PreissuedSessionReview {
            broker,
            peer,
            client,
            responder,
            acp_prefix,
            revision,
            turn_id,
        } = review;
        require_turn(turn_id)?;
        tokio::pin!(shutdown);
        // All operations before installation are reads. Resolve the route
        // from this worker’s approval so callers cannot swap Ready attempts.
        let (lease, (launch, run), confirm) = tokio::select! {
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
                let launch = OwnedPeerLaunch::from_preissued(&ready, broker, js, peer).await?;
                let confirm = matches!(&role, TurnRole::Sender(_)).then(|| {
                    self.reply_confirmation(ready.identity(), revision, turn_id)
                });
                let assigned = match role {
                    TurnRole::Sender(assignment) => {
                        let run = launch.trusted_peer_run(acp_prefix, NonZeroU32::MIN)?;
                        (launch, run.with_direct_assignment(assignment)?)
                    }
                    TurnRole::Autonomous(sender) => {
                        let run = launch.trusted_peer_run(acp_prefix, NonZeroU32::MIN)?;
                        (launch, run.with_expected_assignment(sender)?)
                    }
                    TurnRole::Review(sender) => {
                        let (launch, run) = launch.into_review_run(
                            acp_prefix,
                            NonZeroU32::MIN,
                            client.clone(),
                            &ready,
                            ReviewPromptStrategy::BeforePrompt,
                        )?;
                        let run = match sender {
                            Some(sender) => run.with_expected_assignment(sender)?,
                            None => run,
                        };
                        (launch, run)
                    }
                };
                Ok::<_, PreissuedSessionReviewError>((lease, assigned, confirm))
            } => assignment?,
        };
        lease.require_live().map_err(|_| TeamBindingError::Assignment)?;
        let outcome = self
            .run_with_owned_session_turn(
                nats,
                js,
                launch,
                client.clone(),
                |rpc, turn| async move {
                    lease.require_live().map_err(|_| TrustedPeerRunError::Assignment)?;
                    let invoke = async move |prompt: String| {
                        let answer = turn
                            .run(revision, turn_id, prompt)
                            .await
                            .map_err(|_| std::io::Error::other("Session turn failed"))?;
                        Ok(answer.text)
                    };
                    match confirm {
                        Some(confirm) => run_enrolled_sender_once(&rpc, client, responder, run, invoke, confirm).await,
                        None => run_enrolled_once(&rpc, client, responder, run, invoke).await,
                    }
                },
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
