//! Reconcile a sealed sender turn after the original connector has stopped.
//! This path has no Session listener, ACP responder or ownership write.

use std::num::NonZeroU32;

use grpc_nats_micro::ContentType;
use trogon_decider_runtime::StreamPosition;
use trogon_peer_nats::{PeerRequester, PeerRequesterConfig, PeerRpcClient};
use trogon_session_plan::ManagedReadyPlanIdentity;
use trogon_session_store::{
    AssistantOutcomeAuthority, AssistantStartAuthority, SessionAdmissionLease, SessionFactCodec, SessionKey,
    UserMessageAuthority,
};
use trogon_team_nats::{TeamSessionAssignmentPublisher, TeamSessionPublisher, VerifiedBrokerAccount};
use trogon_team_rpc::{DirectAssignment, TrustedPeerRunError, recover_enrolled_sender_once};
use uuid::Uuid;

use super::super::validation::session::{ApprovedLaunch, OwnedPeerLaunch, ReadyEvidenceReader, TeamBindingError};
use super::{PreissuedSessionReviewError, SessionWorker};

/// Coordinates retained by the authenticated sender owner before dispatch.
/// Use the original assignment revision, connection revision and turn ID.
/// The Peer connection needs no ACP responder or Session input grants.
pub struct PreissuedSenderRecovery {
    pub broker: VerifiedBrokerAccount,
    pub peer: PeerRequesterConfig,
    pub client: async_nats::Client,
    pub acp_prefix: String,
    pub assignment_revision: u64,
    pub revision: StreamPosition,
    pub turn_id: Uuid,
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
    /// Acknowledge a pending managed reply only after reading the matching
    /// sealed completion. Requires a still-live preissued claim. Never adopt
    /// or retire it. A live connector fences the new enrollment.
    pub async fn recover_preissued_session_reply_once(
        self,
        js: &async_nats::jetstream::Context,
        recovery: PreissuedSenderRecovery,
        assignment: DirectAssignment,
    ) -> Result<(), PreissuedSessionReviewError> {
        let PreissuedSenderRecovery {
            broker,
            peer,
            client,
            acp_prefix,
            assignment_revision,
            revision,
            turn_id,
        } = recovery;
        if turn_id.is_nil() || assignment_revision == 0 {
            return Err(PreissuedSessionReviewError::Turn);
        }
        let access = &self.access;
        let lease = self.routes.review_lease(access).map_err(TeamBindingError::from)?;
        let digest = trogon_session_store::wire::Digest {
            algorithm: "sha256".into(),
            value: access.plan_digest.to_vec(),
        };
        self.routes
            .authorize_worker(
                &self.runtime,
                access,
                &self.host,
                self.guest.component.digest().as_bytes(),
            )
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        let ready = self
            .routes
            .verify_ready(&self.runtime, &access.reader, &access.key, &access.attempt, &digest)
            .await
            .map_err(TeamBindingError::from)?;
        // Keep the original bucket handles through the final check so replacing
        // either stream cannot reauthorize a replay with matching revisions.
        let assignments = TeamSessionAssignmentPublisher::open(js)
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        let sessions = TeamSessionPublisher::open(js)
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        let launch = OwnedPeerLaunch::read_preissued(&ready, broker, &assignments, peer.clone()).await?;
        let run = launch
            .trusted_peer_run(acp_prefix, NonZeroU32::MIN)?
            .with_direct_assignment(assignment)?;
        let check = async || {
            launch
                .check_claimed(&sessions, &assignments, &ready, assignment_revision)
                .await
        };
        check().await?;
        lease.require_live().map_err(|_| TeamBindingError::Assignment)?;
        let confirm = self.reply_confirmation(ready.identity(), revision, turn_id);
        let rpc = PeerRpcClient::new(PeerRequester::new(client, peer), ContentType::Protobuf);
        let recover = recover_enrolled_sender_once(&rpc, run, async |frame| {
            confirm(frame).await?;
            check().await.map_err(|_| TrustedPeerRunError::Assignment)?;
            lease.require_live().map_err(|_| TrustedPeerRunError::Assignment)
        });
        tokio::select! {
            biased;
            () = lease.withdrawn() => Err(TeamBindingError::Assignment.into()),
            result = recover => result.map_err(Into::into),
        }
    }
}
