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
use trogon_team_rpc::{ExpectedReply, ReviewPromptStrategy, TrustedPeerRunError, run_enrolled_once};
use uuid::Uuid;

use super::super::validation::session::{ApprovedLaunch, OwnedPeerLaunch, ReadyEvidenceReader, TeamBindingError};
use super::{SessionPeerError, SessionWorker};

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
/// ACP client grants for this Session. Only the reviewer needs input grants.
pub struct PreissuedSessionReview {
    pub broker: VerifiedBrokerAccount,
    pub peer: PeerRequesterConfig,
    pub client: async_nats::Client,
    pub responder: async_nats::Client,
    pub acp_prefix: String,
    pub revision: StreamPosition,
    pub turn_id: Uuid,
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
        self.run_preissued_turn(nats, js, review, None::<std::future::Ready<_>>, shutdown)
            .await
    }

    /// Claim the sender's own assignment before polling the send operation.
    /// Use the sender's restricted Peer client for discovery and send. Return the
    /// accepted message ID and selected reviewer only after detaching that client.
    /// The owner then enrolls the same Session to consume the correlated reply.
    pub async fn run_preissued_session_reply_once(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        sender: PreissuedSessionReview,
        send: impl Future<Output = Result<ExpectedReply, TrustedPeerRunError>>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<()>, PreissuedSessionReviewError> {
        self.run_preissued_turn(nats, js, sender, Some(send), shutdown).await
    }

    async fn run_preissued_turn(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        review: PreissuedSessionReview,
        send: Option<impl Future<Output = Result<ExpectedReply, TrustedPeerRunError>>>,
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
        let (lease, (launch, run)) = tokio::select! {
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
                let assigned = if send.is_some() {
                    let run = launch.trusted_peer_run(acp_prefix, NonZeroU32::MIN)?;
                    (launch, run)
                } else {
                    launch.into_review_run(
                        acp_prefix,
                        NonZeroU32::MIN,
                        client.clone(),
                        &ready,
                        ReviewPromptStrategy::BeforePrompt,
                    )?
                };
                Ok::<_, PreissuedSessionReviewError>((lease, assigned))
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
                    let run = if let Some(send) = send {
                        let expected = send.await?;
                        lease.require_live().map_err(|_| TrustedPeerRunError::Assignment)?;
                        run.with_expected_reply(expected.original, expected.reviewer)?
                    } else {
                        run
                    };
                    run_enrolled_once(&rpc, client, responder, run, async move |prompt| {
                        let answer = turn
                            .run(revision, turn_id, prompt)
                            .await
                            .map_err(|_| std::io::Error::other("Session turn failed"))?;
                        Ok(answer.text)
                    })
                    .await
                },
                shutdown,
            )
            .await?;
        outcome.transpose().map_err(Into::into)
    }
}
