//! Reconcile a sealed sender turn after the original connector has stopped.
//! This path has no Session listener, ACP responder or ownership write.

use std::num::NonZeroU32;

use grpc_nats_micro::ContentType;
use trogon_decider_runtime::StreamPosition;
use trogon_peer_nats::{PeerRequester, PeerRpcClient};
use trogon_session_plan::{CombinedLease, ManagedPlanSourceLease, ManagedReadyPlanIdentity, PlanOwners};
use trogon_session_store::{
    AssistantOutcomeAuthority, AssistantStartAuthority, SessionAdmissionLease, SessionFactCodec, SessionKey,
    UserMessageAuthority,
};
use trogon_team_nats::{TeamSessionAssignmentPublisher, TeamSessionPublisher};
use trogon_team_rpc::{DirectRecovery, TrustedPeerRunError, recover_enrolled_sender_once};
use uuid::Uuid;

use super::super::validation::session::{
    ApprovalLease, ApprovedLaunch, OwnedPeerLaunch, ReadyEvidenceReader, SenderRecoveryJournal, TeamBindingError,
    VerifiedReadyRoute,
};
use super::{
    ManagedSessionWorker, PreissuedSenderRecovery, PreissuedSessionReviewError, SenderReconnect, SessionWorker,
};

/// Shared enrollment check and ACK after worker-specific authorization.
/// Callers supply coordinates only after authorization, and confirm through
/// their own reply path. Never delivers to a guest or falls back to unmanaged
/// admission.
async fn reconcile_enrolled_sender_reply<F, C>(
    js: &async_nats::jetstream::Context,
    lease: &CombinedLease<ApprovalLease, ApprovalLease>,
    ready: VerifiedReadyRoute,
    coordinates: impl Future<Output = Result<(PreissuedSenderRecovery, DirectRecovery), TrustedPeerRunError>>,
    confirm: F,
) -> Result<(), PreissuedSessionReviewError>
where
    F: FnOnce(&VerifiedReadyRoute, StreamPosition, Uuid) -> C,
    C: AsyncFnOnce(String) -> Result<(), TrustedPeerRunError>,
{
    let (recovery, request) = tokio::select! {
        biased;
        () = lease.withdrawn() => return Err(TeamBindingError::Assignment.into()),
        result = coordinates => result?,
    };
    let PreissuedSenderRecovery {
        broker,
        peer,
        client,
        acp_prefix,
        assignment_revision,
        revision,
        turn_id,
    } = recovery;
    // Keep the original bucket handles through the final check so replacing
    // either stream cannot reauthorize a replay with matching revisions.
    let assignments = TeamSessionAssignmentPublisher::open(js)
        .await
        .map_err(|_| TeamBindingError::Assignment)?;
    let sessions = TeamSessionPublisher::open(js)
        .await
        .map_err(|_| TeamBindingError::Assignment)?;
    let launch = OwnedPeerLaunch::read_preissued(&ready, broker, &assignments, peer.clone()).await?;
    let run = launch.trusted_peer_run(acp_prefix, NonZeroU32::MIN)?;
    let check = async || {
        launch
            .check_claimed(&sessions, &assignments, &ready, assignment_revision)
            .await
    };
    check().await?;
    lease.require_live().map_err(|_| TeamBindingError::Assignment)?;
    let confirm = confirm(&ready, revision, turn_id);
    let rpc = PeerRpcClient::new(PeerRequester::new(client, peer), ContentType::Protobuf);
    let recover = recover_enrolled_sender_once(&rpc, run, request, async |frame| {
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
        request: DirectRecovery,
    ) -> Result<(), PreissuedSessionReviewError> {
        if recovery.turn_id.is_nil() || recovery.assignment_revision == 0 {
            return Err(PreissuedSessionReviewError::Turn);
        }
        self.reconcile_sender(js, std::future::ready(Ok((recovery, request))))
            .await
    }

    /// Reopen the owner record for this approved Ready attempt. Verify the
    /// original claim, pending reply and sealed completion before acknowledging.
    pub async fn recover_journaled_session_reply_once(
        self,
        js: &async_nats::jetstream::Context,
        journal: &SenderRecoveryJournal,
        connection: SenderReconnect,
    ) -> Result<(), PreissuedSessionReviewError> {
        let access = self.access.clone();
        self.reconcile_sender(js, journal.recall(&access, connection)).await
    }

    // One pair of live approvals covers resolution, confirmation and ACK.
    // Reacquiring after decryption could miss withdrawal followed by renewal.
    async fn reconcile_sender(
        self,
        js: &async_nats::jetstream::Context,
        coordinates: impl Future<Output = Result<(PreissuedSenderRecovery, DirectRecovery), TrustedPeerRunError>>,
    ) -> Result<(), PreissuedSessionReviewError> {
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
        reconcile_enrolled_sender_reply(js, &lease, ready, coordinates, |ready, revision, turn_id| {
            self.reply_confirmation(ready.identity(), revision, turn_id)
        })
        .await
    }
}

impl<S, O, C, E> ManagedSessionWorker<S, O, C, E, ApprovedLaunch>
where
    E: ReadyEvidenceReader + 'static,
    S: trogon_decider_runtime::StreamRead<SessionKey> + trogon_decider_runtime::StreamAppend<SessionKey> + 'static,
    O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
    C: SessionFactCodec + 'static,
{
    /// Acknowledge a pending managed reply only after reading the matching
    /// sealed completion. Requires a still-live preissued claim. Never adopt
    /// or retire it. Confirms through watched turn inventory only.
    pub async fn recover_preissued_session_reply_once(
        self,
        js: &async_nats::jetstream::Context,
        recovery: PreissuedSenderRecovery,
        request: DirectRecovery,
    ) -> Result<(), PreissuedSessionReviewError> {
        if recovery.turn_id.is_nil() || recovery.assignment_revision == 0 {
            return Err(PreissuedSessionReviewError::Turn);
        }
        self.reconcile_sender(js, std::future::ready(Ok((recovery, request))))
            .await
    }

    /// Reopen the owner record for this approved Ready attempt under managed
    /// turn admission. Verify the original claim, pending reply and sealed
    /// completion before acknowledging.
    pub async fn recover_journaled_session_reply_once(
        self,
        js: &async_nats::jetstream::Context,
        journal: &SenderRecoveryJournal,
        connection: SenderReconnect,
    ) -> Result<(), PreissuedSessionReviewError> {
        let access = self.access.clone();
        self.reconcile_sender(js, journal.recall(&access, connection)).await
    }

    // Authorize the managed worker before reading coordinates. One pair of
    // live approvals covers resolution, confirmation and ACK.
    async fn reconcile_sender(
        self,
        js: &async_nats::jetstream::Context,
        coordinates: impl Future<Output = Result<(PreissuedSenderRecovery, DirectRecovery), TrustedPeerRunError>>,
    ) -> Result<(), PreissuedSessionReviewError> {
        let access = &self.access;
        let lease = self.routes.review_lease(access).map_err(TeamBindingError::from)?;
        let digest = trogon_session_store::wire::Digest {
            algorithm: "sha256".into(),
            value: access.plan_digest.to_vec(),
        };
        self.routes
            .authorize_managed_worker(
                &self.runtime,
                access,
                &self.host,
                self.guest.component.digest().as_bytes(),
            )
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        let reads = self
            .runtime
            .turn_reader(&access.tenant, &access.key)
            .map_err(|_| TeamBindingError::Assignment)?;
        let ready = self
            .routes
            .verify_ready(&reads, &access.reader, &access.key, &access.attempt, &digest)
            .await
            .map_err(TeamBindingError::from)?;
        reconcile_enrolled_sender_reply(js, &lease, ready, coordinates, |ready, revision, turn_id| {
            self.reply_confirmation(ready.identity(), revision, turn_id)
        })
        .await
    }
}
