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
use trogon_team_nats::{
    ExclusiveSessionRevisions, ReadyAttemptPin, TeamRuntimeInventory, TeamSessionAssignmentPublisher,
    TeamSessionPublisher,
};
use trogon_team_rpc::{DirectRecovery, TrustedPeerRunError, recover_enrolled_sender_once};
use uuid::Uuid;

use super::super::validation::session::{
    ApprovalLease, ApprovedLaunch, OwnedPeerLaunch, ReadyEvidenceReader, SenderRecoveryJournal, TeamBindingError,
    VerifiedReadyRoute,
};
use super::{
    ManagedSessionWorker, OwnedSessionAssignment, PreissuedSenderRecovery, PreissuedSessionReviewError,
    SenderReconnect, SessionWorker,
};

use super::preissued_review::require_live_expiry;

enum RecoveryInventory {
    Preissued,
    Exclusive(
        OwnedSessionAssignment,
        ExclusiveSessionRevisions,
        Box<TeamRuntimeInventory>,
    ),
}

struct Recovery {
    coordinates: PreissuedSenderRecovery,
    request: DirectRecovery,
    inventory: RecoveryInventory,
}

impl Recovery {
    fn preissued((coordinates, request): (PreissuedSenderRecovery, DirectRecovery)) -> Self {
        Self {
            coordinates,
            request,
            inventory: RecoveryInventory::Preissued,
        }
    }
}

/// Shared enrollment check and ACK after worker-specific authorization.
/// Callers supply coordinates only after authorization, and confirm through
/// their own reply path. Never delivers to a guest or falls back to unmanaged
/// admission.
async fn reconcile_enrolled_sender_reply<F, C>(
    js: &async_nats::jetstream::Context,
    lease: &CombinedLease<ApprovalLease, ApprovalLease>,
    ready: VerifiedReadyRoute,
    coordinates: impl Future<Output = Result<Recovery, TrustedPeerRunError>>,
    confirm: F,
) -> Result<(), PreissuedSessionReviewError>
where
    F: FnOnce(&VerifiedReadyRoute, StreamPosition, Uuid) -> C,
    C: AsyncFnOnce(String) -> Result<(), TrustedPeerRunError>,
{
    let Recovery {
        coordinates,
        request,
        inventory,
    } = tokio::select! {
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
    } = coordinates;
    // Keep the original bucket handles through the final check so replacing
    // either stream cannot reauthorize a replay with matching revisions.
    let assignments = TeamSessionAssignmentPublisher::open(js)
        .await
        .map_err(|_| TeamBindingError::Assignment)?;
    let sessions = TeamSessionPublisher::open(js)
        .await
        .map_err(|_| TeamBindingError::Assignment)?;
    let launch = match &inventory {
        RecoveryInventory::Preissued => {
            OwnedPeerLaunch::read_preissued(&ready, broker.clone(), &assignments, peer.clone()).await?
        }
        RecoveryInventory::Exclusive(owner, _, _) => {
            if broker.as_str() != ready.launch().tenant.as_str() {
                return Err(TeamBindingError::Assignment.into());
            }
            OwnedPeerLaunch::new(broker.clone(), owner.runtime.clone(), peer.clone(), owner.expires_at_ms)?
        }
    };
    let run = launch.trusted_peer_run(acp_prefix, NonZeroU32::MIN)?;
    let check = async || -> Result<(), PreissuedSessionReviewError> {
        match &inventory {
            RecoveryInventory::Preissued => {
                launch
                    .check_claimed(&sessions, &assignments, &ready, assignment_revision)
                    .await?;
            }
            RecoveryInventory::Exclusive(owner, revisions, sources) => {
                // The original publication may have capped the requested expiry
                // at an earlier approval deadline. Both limits must still hold.
                let current = sources
                    .resolve(
                        ready.identity(),
                        &broker,
                        &owner.runtime.tenant_id,
                        &owner.runtime.caller_id,
                        owner.expires_at_ms,
                    )
                    .await
                    .map_err(|_| TeamBindingError::Assignment)?;
                if current != owner.runtime {
                    return Err(TeamBindingError::Assignment.into());
                }
                let launch = ready.launch();
                let attempt = ReadyAttemptPin::new(&launch.attempt, launch.start_digest)
                    .map_err(|_| TeamBindingError::Assignment)?;
                sessions
                    .check_exclusive_at(
                        ready.identity(),
                        &broker,
                        &attempt,
                        &assignments,
                        &owner.runtime,
                        *revisions,
                    )
                    .await
                    .map_err(|_| TeamBindingError::Assignment)?;
                require_live_expiry(owner.expires_at_ms)?;
            }
        }
        Ok(())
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
        self.reconcile_sender(js, std::future::ready(Ok(Recovery::preissued((recovery, request)))))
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
        self.reconcile_sender(js, async {
            journal.recall(&access, connection).await.map(Recovery::preissued)
        })
        .await
    }

    // One pair of live approvals covers resolution, confirmation and ACK.
    // Reacquiring after decryption could miss withdrawal followed by renewal.
    async fn reconcile_sender(
        self,
        js: &async_nats::jetstream::Context,
        coordinates: impl Future<Output = Result<Recovery, TrustedPeerRunError>>,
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
        self.reconcile_sender(js, std::future::ready(Ok(Recovery::preissued((recovery, request)))))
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
        self.reconcile_sender(js, async {
            journal.recall(&access, connection).await.map(Recovery::preissued)
        })
        .await
    }

    /// Confirm only the original exclusive sender's sealed turn. The launch
    /// owner must still be supervising both records throughout recovery.
    pub(super) async fn recover_owned_reply(
        self,
        js: &async_nats::jetstream::Context,
        journal: &SenderRecoveryJournal,
        connection: SenderReconnect,
        owner: OwnedSessionAssignment,
    ) -> Result<(), PreissuedSessionReviewError> {
        let access = self.access.clone();
        self.reconcile_sender(js, async {
            let (coordinates, request, binding) = journal.recall_owned(&access, connection).await?;
            let assignment = coordinates
                .assignment_revision
                .try_into()
                .map_err(|_| TrustedPeerRunError::Assignment)?;
            let revisions = ExclusiveSessionRevisions { assignment, binding };
            let sources = TeamRuntimeInventory::open(js)
                .await
                .map_err(|_| TrustedPeerRunError::Assignment)?;
            Ok(Recovery {
                coordinates,
                request,
                inventory: RecoveryInventory::Exclusive(owner, revisions, Box::new(sources)),
            })
        })
        .await
    }

    // Authorize the managed worker before reading coordinates. One pair of
    // live approvals covers resolution, confirmation and ACK.
    async fn reconcile_sender(
        self,
        js: &async_nats::jetstream::Context,
        coordinates: impl Future<Output = Result<Recovery, TrustedPeerRunError>>,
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
