//! Keep an independently assigned Team Session published for one Ready attempt.
//! The Session owner holds its own JetStream credentials. Neither the Peer
//! connector nor the Team host can supply a runtime assignment here.

#[cfg(test)]
mod monitor_progress_tests;
#[cfg(test)]
mod tests;

use std::future::Future;
#[cfg(any(test, feature = "trusted-acp-peer"))]
use std::num::NonZeroU32;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use grpc_nats_micro::ContentType;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_peer_nats::{PeerAccount, PeerRequester, PeerRequesterConfig, PeerRpcClient};
use trogon_session_store::SessionAdmissionLease;
use trogon_team_nats::{
    ExclusiveSessionRevisions, PreissuedTeamSessionAssignment, ReadyAttemptPin, TeamRuntimeInventory,
    TeamSessionAssignmentPublisher, TeamSessionPublisher, TrustedTeamSessionRuntime, VerifiedBrokerAccount,
};
#[cfg(any(test, feature = "trusted-acp-peer"))]
use trogon_team_rpc::{InputRpcClient, ReviewPromptStrategy, TrustedPeerRun, TrustedPeerRunError};
#[cfg(any(test, feature = "trusted-acp-peer"))]
use trogonai_proto::teams::ProjectId;

use super::{
    ApprovedPrimaryAccess, ManagedReadyPlanIdentity, PrimaryGrantAuthority, ReadyEvidenceReader, ReadyLaunchAuthority,
    ReadyPlanAuthority, SessionFactCodec, SessionKey, SessionRouteError, SessionRoutes, SessionRuntime, StreamRead,
    wire,
};

/// Opt-in Peer worker launch pinned to one authenticated Ready ownership attempt.
///
/// The deployment resolves [`TrustedTeamSessionRuntime`] from authenticated
/// inventory and supplies that worker's already-restricted NATS client. Fixture
/// Peer accounts and caller or tenant mismatches are refused here so ownership
/// cannot start on an untrusted mapping. The PeerAccount tenant must match the
/// assignment's logical tenant. The deployment supplies its independently
/// verified broker account for that tenant. Ready must use the same account.
#[derive(Debug, Clone)]
pub struct OwnedPeerLaunch {
    broker: VerifiedBrokerAccount,
    peer: PeerRequesterConfig,
    inventory: WorkerInventory,
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    review: Option<AttemptIdentity>,
}

#[derive(Debug, Clone)]
enum WorkerInventory {
    Issue {
        assignment: TrustedTeamSessionRuntime,
        expires_at_ms: u64,
    },
    Preissued {
        pin: AttemptIdentity,
        issued: PreissuedTeamSessionAssignment,
    },
}

impl WorkerInventory {
    fn runtime(&self) -> &TrustedTeamSessionRuntime {
        match self {
            Self::Issue { assignment, .. } => assignment,
            Self::Preissued { issued, .. } => issued.runtime(),
        }
    }
}

#[derive(Debug, Clone)]
struct AttemptIdentity {
    key: SessionKey,
    attempt: String,
    plan_digest: [u8; 32],
}

/// How the owner provisions the Team Session records for one Ready attempt.
enum BindingProvision {
    /// Claim independently issued inventory without launching a worker.
    Bind,
    /// Create exclusive inventory, then bind at that revision. Teardown revokes both.
    Own {
        assignment: TrustedTeamSessionRuntime,
        expires_at_ms: u64,
    },
    /// Claim pre-issued nonexclusive inventory at an exact revision. Teardown
    /// revokes only the binding; inventory stays for its independent issuer.
    Claim {
        pin: AttemptIdentity,
        issued: PreissuedTeamSessionAssignment,
    },
}

impl OwnedPeerLaunch {
    /// Bind the trusted runtime mapping to that worker's restricted Peer client.
    pub fn new(
        broker: VerifiedBrokerAccount,
        assignment: TrustedTeamSessionRuntime,
        peer: PeerRequesterConfig,
        expires_at_ms: u64,
    ) -> Result<Self, TeamBindingError> {
        Self::with_inventory(
            broker,
            peer,
            WorkerInventory::Issue {
                assignment,
                expires_at_ms,
            },
        )
    }

    fn with_inventory(
        broker: VerifiedBrokerAccount,
        peer: PeerRequesterConfig,
        inventory: WorkerInventory,
    ) -> Result<Self, TeamBindingError> {
        let assignment = inventory.runtime();
        assignment.validate().map_err(|_| TeamBindingError::Assignment)?;
        let PeerAccount::TenantAccount { tenant } = peer.account() else {
            return Err(TeamBindingError::Assignment);
        };
        if peer.caller().as_str() != assignment.caller_id || tenant.as_str() != assignment.tenant_id {
            return Err(TeamBindingError::Assignment);
        }
        Ok(Self {
            broker,
            peer,
            inventory,
            #[cfg(any(test, feature = "trusted-acp-peer"))]
            review: None,
        })
    }

    /// Derive the launch from live nonexclusive inventory for one verified Ready attempt.
    ///
    /// Pins the broker account, plan, attempt and inventory revision so a later
    /// claim cannot slide onto a different assignment. The owner JetStream
    /// context only reads inventory here; publication happens when ownership starts.
    pub async fn from_preissued(
        ready: &super::VerifiedReadyRoute,
        broker: VerifiedBrokerAccount,
        js: &async_nats::jetstream::Context,
        peer: PeerRequesterConfig,
    ) -> Result<Self, TeamBindingError> {
        let assignments = TeamSessionAssignmentPublisher::open(js)
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        Self::read_preissued(ready, broker, &assignments, peer).await
    }

    /// Confirm the issuer's receipt and both runtime owners before enrollment.
    ///
    /// Use the authenticated Ready route and the revision from independent
    /// provisioning. This only reads inventory. The Team host must still check
    /// runtime ownership while serving the Session.
    pub async fn from_preissued_inventory(
        ready: &super::VerifiedReadyRoute,
        broker: VerifiedBrokerAccount,
        assignments: &TeamSessionAssignmentPublisher,
        peer: PeerRequesterConfig,
        inventory: &TeamRuntimeInventory,
        expected_revision: NonZeroU64,
    ) -> Result<Self, TeamBindingError> {
        let attempt = Self::preissued_attempt(ready, &broker)?;
        let issued = inventory
            .check_nonexclusive(ready.identity(), &broker, &attempt, assignments, expected_revision)
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        Self::with_preissued(ready, broker, peer, issued)
    }

    pub(in crate::provider_connection) async fn read_preissued(
        ready: &super::VerifiedReadyRoute,
        broker: VerifiedBrokerAccount,
        assignments: &TeamSessionAssignmentPublisher,
        peer: PeerRequesterConfig,
    ) -> Result<Self, TeamBindingError> {
        let attempt = Self::preissued_attempt(ready, &broker)?;
        let issued = assignments
            .read_nonexclusive(ready.identity(), &broker, &attempt)
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        Self::with_preissued(ready, broker, peer, issued)
    }

    fn preissued_attempt(
        ready: &super::VerifiedReadyRoute,
        broker: &VerifiedBrokerAccount,
    ) -> Result<ReadyAttemptPin, TeamBindingError> {
        let launch = ready.launch();
        if broker.as_str() != launch.tenant.as_str() {
            return Err(TeamBindingError::Assignment);
        }
        ReadyAttemptPin::new(&launch.attempt, launch.start_digest).map_err(|_| TeamBindingError::Assignment)
    }

    fn with_preissued(
        ready: &super::VerifiedReadyRoute,
        broker: VerifiedBrokerAccount,
        peer: PeerRequesterConfig,
        issued: PreissuedTeamSessionAssignment,
    ) -> Result<Self, TeamBindingError> {
        Self::with_inventory(
            broker,
            peer,
            WorkerInventory::Preissued {
                pin: AttemptIdentity::from_ready(ready),
                issued,
            },
        )
    }

    #[cfg(any(test, feature = "trusted-acp-peer"))]
    pub(in crate::provider_connection) fn preissued_revision(&self) -> Result<std::num::NonZeroU64, TeamBindingError> {
        let WorkerInventory::Preissued { issued, .. } = &self.inventory else {
            return Err(TeamBindingError::Assignment);
        };
        std::num::NonZeroU64::new(issued.revision()).ok_or(TeamBindingError::Assignment)
    }

    /// Read a live claim without obtaining its teardown handle or changing its lifetime.
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    pub(in crate::provider_connection) async fn check_claimed(
        &self,
        sessions: &TeamSessionPublisher,
        assignments: &TeamSessionAssignmentPublisher,
        ready: &super::VerifiedReadyRoute,
        revision: u64,
    ) -> Result<(), TeamBindingError> {
        let WorkerInventory::Preissued { pin, issued } = &self.inventory else {
            return Err(TeamBindingError::Assignment);
        };
        if !pin.matches_ready(ready) || issued.revision() != revision {
            return Err(TeamBindingError::Assignment);
        }
        let launch = ready.launch();
        let attempt =
            ReadyAttemptPin::new(&launch.attempt, launch.start_digest).map_err(|_| TeamBindingError::Assignment)?;
        sessions
            .check_claimed_once(ready.identity(), &self.broker, &attempt, assignments, issued)
            .await
            .map_err(|_| TeamBindingError::Assignment)
    }

    /// Derive the enrolled ACP run from this launch's exact Ready mapping.
    ///
    /// Callers supply only the deployment ACP prefix and turn budget. The
    /// Session ID and enrollment fields come from the pinned mapping, never
    /// from a second caller-supplied assignment. Pass the result into the
    /// existing `run_with_owned_peer` callback with `run_enrolled_attached`.
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    pub fn trusted_peer_run(
        &self,
        acp_prefix: impl Into<String>,
        max_turns: NonZeroU32,
    ) -> Result<TrustedPeerRun, TrustedPeerRunError> {
        TrustedPeerRun::new(self.inventory.runtime().clone(), acp_prefix, max_turns)
    }

    /// Derive the review project from verified Ready evidence. Pass the
    /// returned launch to `run_with_owned_peer` and the run to its callback.
    /// Ownership refuses a different Session, attempt or approved plan.
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    pub fn into_review_run(
        mut self,
        acp_prefix: impl Into<String>,
        max_turns: NonZeroU32,
        restricted_client: async_nats::Client,
        ready: &super::VerifiedReadyRoute,
        strategy: ReviewPromptStrategy,
    ) -> Result<(Self, TrustedPeerRun), TrustedPeerRunError> {
        let launch = ready.launch();
        if self.review.is_some() || self.broker.as_str() != launch.tenant.as_str() {
            return Err(TrustedPeerRunError::Assignment);
        }
        if let WorkerInventory::Preissued { pin, .. } = &self.inventory
            && !pin.matches_ready(ready)
        {
            return Err(TrustedPeerRunError::Assignment);
        }
        let run = self.trusted_peer_run(acp_prefix, max_turns)?.with_review(
            InputRpcClient::new(restricted_client, self.peer.clone()),
            ProjectId {
                value: ready.identity().project_id().value.clone(),
            },
            strategy,
        )?;
        self.review = Some(AttemptIdentity::from_ready(ready));
        Ok((self, run))
    }
}

impl AttemptIdentity {
    fn from_ready(ready: &super::VerifiedReadyRoute) -> Self {
        let launch = ready.launch();
        Self {
            key: launch.key.clone(),
            attempt: launch.attempt.clone(),
            plan_digest: *ready.identity().plan_digest(),
        }
    }

    fn matches_access(&self, access: &ApprovedPrimaryAccess) -> bool {
        self.key == access.key && self.attempt == access.attempt && self.plan_digest == access.plan_digest
    }

    fn matches_ready(&self, ready: &super::VerifiedReadyRoute) -> bool {
        let launch = ready.launch();
        self.key == launch.key && self.attempt == launch.attempt && self.plan_digest == *ready.identity().plan_digest()
    }
}

/// Dropping this handle requests teardown. Await `stop` to confirm it.
#[must_use = "keep the binding alive until the Session stops"]
pub struct TeamBinding {
    // Only the original exclusive publisher can supply these two CAS revisions.
    exclusive: Option<ExclusiveSessionRevisions>,
    stop: tokio_util::sync::DropGuard,
    /// Fires when the owner leaves the live monitor, before revoke/cleanup.
    ended: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), TeamBindingError>>,
}

#[derive(Debug, thiserror::Error)]
pub enum TeamBindingError {
    #[error("the Ready Session could not be authorized")]
    Ready(#[from] SessionRouteError),
    #[error("the Session owner could not confirm the runtime assignment")]
    Assignment,
    #[error("Team Session teardown could not be confirmed")]
    Teardown,
}

impl TeamBinding {
    pub async fn stop(self) -> Result<(), TeamBindingError> {
        drop(self.stop);
        self.task.await.map_err(|_| TeamBindingError::Teardown)?
    }

    /// Observe withdrawal or authority loss without waiting for the owner to stop.
    pub async fn wait(self) -> Result<(), TeamBindingError> {
        self.task.await.map_err(|_| TeamBindingError::Teardown)?
    }

    /// Poll a cancellation-safe worker until it finishes or the owner detects
    /// authority loss. The worker is dropped before waiting for teardown.
    /// A teardown error takes precedence over any worker result.
    ///
    /// Dropping this future requests detached cleanup. Neither cancellation
    /// nor withdrawal can undo external effects or stop detached worker tasks.
    pub async fn supervise<T>(mut self, worker: impl Future<Output = T>) -> Result<T, TeamBindingError> {
        // Move the worker into select so it is dropped on exit, even if
        // revoking the binding subsequently blocks on the broker.
        let output = tokio::select! {
            biased;
            () = self.ended.cancelled() => None,
            joined = &mut self.task => {
                joined.map_err(|_| TeamBindingError::Teardown)??;
                return Err(TeamBindingError::Assignment);
            }
            output = worker => Some(output),
        };
        self.stop().await?;
        output.ok_or(TeamBindingError::Assignment)
    }
}

impl<E: ReadyEvidenceReader + 'static, L: ReadyLaunchAuthority + 'static> SessionRoutes<E, L>
where
    L::Lease: 'static,
{
    /// Reverify Ready and the primary approval on every call. The owner must
    /// provision an expiring assignment separately and run one owner per attempt.
    pub async fn bind_team_session<S, A, C>(
        self: &Arc<Self>,
        runtime: Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        js: &async_nats::jetstream::Context,
    ) -> Result<TeamBinding, TeamBindingError>
    where
        S: StreamRead<SessionKey> + 'static,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity> + 'static,
        C: SessionFactCodec + 'static,
    {
        self.start_binding(runtime, access, js, BindingProvision::Bind).await
    }

    /// Issue and own both records for one Ready attempt. Only the trusted
    /// launch runtime may supply the mapping and write both protected buckets.
    /// The requested Unix millisecond expiry is capped by live authority.
    /// A competing start cannot take over an existing assignment. After
    /// teardown, allocate a fresh attempt and caller.
    pub async fn own_team_session<S, A, C>(
        self: &Arc<Self>,
        runtime: Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        js: &async_nats::jetstream::Context,
        assignment: TrustedTeamSessionRuntime,
        expires_at_ms: u64,
    ) -> Result<TeamBinding, TeamBindingError>
    where
        S: StreamRead<SessionKey> + 'static,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity> + 'static,
        C: SessionFactCodec + 'static,
    {
        self.start_binding(
            runtime,
            access,
            js,
            BindingProvision::Own {
                assignment,
                expires_at_ms,
            },
        )
        .await
    }

    /// Own both Team Session records and supervise a Peer worker for one Ready
    /// attempt. Call this from the authenticated Session owner after
    /// [`crate::provider_connection::session_rpc::SessionStorage::attach`].
    /// Pass that worker's already-restricted NATS client; this path never
    /// creates credentials or accepts fixture Peer accounts. The worker closure
    /// runs only after ownership is admitted and supervision polls it.
    pub async fn supervise_owned_peer_worker<S, A, C, F, Fut, T>(
        self: &Arc<Self>,
        runtime: Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        js: &async_nats::jetstream::Context,
        launch: OwnedPeerLaunch,
        client: async_nats::Client,
        worker: F,
    ) -> Result<T, TeamBindingError>
    where
        S: StreamRead<SessionKey> + 'static,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity> + 'static,
        C: SessionFactCodec + 'static,
        F: FnOnce(PeerRpcClient) -> Fut,
        Fut: Future<Output = T>,
    {
        self.supervise_admitted_peer(runtime, access, js, launch, client, |rpc, _| worker(rpc))
            .await
    }

    pub(in crate::provider_connection) async fn supervise_admitted_peer<S, A, C, F, Fut, T>(
        self: &Arc<Self>,
        runtime: Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        js: &async_nats::jetstream::Context,
        launch: OwnedPeerLaunch,
        client: async_nats::Client,
        worker: F,
    ) -> Result<T, TeamBindingError>
    where
        S: StreamRead<SessionKey> + 'static,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity> + 'static,
        C: SessionFactCodec + 'static,
        F: FnOnce(PeerRpcClient, Option<ExclusiveSessionRevisions>) -> Fut,
        Fut: Future<Output = T>,
    {
        // The logical tenant and the NATS account are different identifiers.
        // Check the deployment's account pin before publishing. The binding
        // independently verifies Ready and its primary approval for this account.
        if launch.broker.as_str() != self.tenant.as_str() || access.tenant != self.tenant {
            return Err(TeamBindingError::Assignment);
        }
        #[cfg(any(test, feature = "trusted-acp-peer"))]
        if launch.review.as_ref().is_some_and(|pin| !pin.matches_access(access)) {
            return Err(TeamBindingError::Assignment);
        }
        let peer = launch.peer;
        let provision = match launch.inventory {
            WorkerInventory::Preissued { pin, issued } => {
                if !pin.matches_access(access) {
                    return Err(TeamBindingError::Assignment);
                }
                BindingProvision::Claim { pin, issued }
            }
            WorkerInventory::Issue {
                assignment,
                expires_at_ms,
            } => BindingProvision::Own {
                assignment,
                expires_at_ms,
            },
        };
        let binding = self.start_binding(runtime, access, js, provision).await?;
        let exclusive = binding.exclusive;
        Box::pin(binding.supervise(async move {
            let rpc = PeerRpcClient::new(PeerRequester::new(client, peer), ContentType::Protobuf);
            worker(rpc, exclusive).await
        }))
        .await
    }

    async fn start_binding<S, A, C>(
        self: &Arc<Self>,
        runtime: Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        js: &async_nats::jetstream::Context,
        provision: BindingProvision,
    ) -> Result<TeamBinding, TeamBindingError>
    where
        S: StreamRead<SessionKey> + 'static,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity> + 'static,
        C: SessionFactCodec + 'static,
    {
        let publisher = TeamSessionPublisher::open(js)
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        let assignments = TeamSessionAssignmentPublisher::open(js)
            .await
            .map_err(|_| TeamBindingError::Assignment)?;
        let digest = wire::Digest {
            algorithm: "sha256".into(),
            value: access.plan_digest.to_vec(),
        };
        let (route, launch, deadline) = self
            .verify_leased(&runtime, &access.reader, &access.key, &access.attempt, &digest)
            .await?;
        let approval = access
            .authorize(&access.reader, &route)
            .await
            .map_err(|_| TeamBindingError::Assignment)?
            .ok_or(TeamBindingError::Assignment)?;
        let lease = trogon_session_plan::CombinedLease::new(launch, approval);
        let deadline = deadline.min(lease.deadline());
        let provision = match provision {
            BindingProvision::Bind => BindingProvision::Bind,
            BindingProvision::Claim { pin, issued } => {
                if !pin.matches_ready(&route) {
                    return Err(TeamBindingError::Assignment);
                }
                BindingProvision::Claim { pin, issued }
            }
            BindingProvision::Own {
                assignment,
                expires_at_ms,
            } => {
                let expires_at_ms = bounded_expiry(expires_at_ms, deadline)?;
                BindingProvision::Own {
                    assignment,
                    expires_at_ms,
                }
            }
        };
        let reader = access.reader.clone();
        let routes = self.clone();
        let token = CancellationToken::new();
        let stop = token.clone().drop_guard();
        let ended = CancellationToken::new();
        let signal_ended = ended.clone();
        let (started, admitted) = oneshot::channel();
        // Once publication begins, finish the CAS and retain the receipt
        // even if the caller abandons the startup future.
        let task = tokio::spawn(async move {
            if token.is_cancelled() || lease.require_live().is_err() || Instant::now() >= deadline {
                return Err(TeamBindingError::Assignment);
            }
            let launch = route.launch();
            let broker = VerifiedBrokerAccount::from_verified(launch.tenant.as_str())
                .map_err(|_| TeamBindingError::Assignment)?;
            let attempt =
                ReadyAttemptPin::new(&launch.attempt, launch.start_digest).map_err(|_| TeamBindingError::Assignment)?;
            let owned = match &provision {
                BindingProvision::Own {
                    assignment,
                    expires_at_ms,
                } => {
                    let revision = assignments
                        .create_exclusive(route.identity(), &broker, &attempt, assignment, *expires_at_ms)
                        .await
                        .map_err(|_| TeamBindingError::Assignment)?;
                    Some((assignment.clone(), revision))
                }
                BindingProvision::Bind | BindingProvision::Claim { .. } => None,
            };
            // Keep cleanup outside the fallible publication path. A caller
            // collision or a cancelled start still retires our assignment.
            let result = async {
                if token.is_cancelled() || lease.require_live().is_err() || Instant::now() >= deadline {
                    return Err(TeamBindingError::Assignment);
                }
                let receipt = match &provision {
                    BindingProvision::Own { .. } => {
                        let Some((_, revision)) = &owned else {
                            return Err(TeamBindingError::Assignment);
                        };
                        publisher
                            .publish_assigned_at(route.identity(), &broker, &attempt, &assignments, *revision)
                            .await
                    }
                    BindingProvision::Claim { issued, .. } => {
                        publisher
                            .publish_assigned_once(route.identity(), &broker, &attempt, &assignments, issued)
                            .await
                    }
                    BindingProvision::Bind => {
                        let issued = assignments
                            .read_nonexclusive(route.identity(), &broker, &attempt)
                            .await
                            .map_err(|_| TeamBindingError::Assignment)?;
                        publisher
                            .publish_assigned_once(route.identity(), &broker, &attempt, &assignments, &issued)
                            .await
                    }
                }
                .map_err(|_| TeamBindingError::Assignment)?;
                // A clock failure after the write must also run receipt-based cleanup.
                let remaining = receipt.remaining_lifetime().unwrap_or_default();
                let monitor = async {
                    if remaining.is_zero() || lease.require_live().is_err() || Instant::now() >= deadline {
                        return Err(TeamBindingError::Assignment);
                    }
                    let exclusive = match &owned {
                        Some((_, assignment)) => Some(ExclusiveSessionRevisions {
                            assignment: NonZeroU64::new(*assignment).ok_or(TeamBindingError::Assignment)?,
                            binding: NonZeroU64::new(receipt.binding_revision()).ok_or(TeamBindingError::Assignment)?,
                        }),
                        None => None,
                    };
                    if started.send(exclusive).is_err() {
                        return Ok(());
                    }
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                        // New facts may retire this attempt. Replay and verify them before
                        // refreshing the binding. Other failures stop supervision immediately.
                        let checked = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            confirm_supervised_ready(|| {
                                routes.verify_ready(&runtime, &reader, &launch.key, &launch.attempt, &digest)
                            }),
                        )
                        .await
                        .map_err(|_| SessionRouteError::Unavailable)??;
                        publisher
                            .check_assigned(&assignments, &receipt)
                            .await
                            .map_err(|_| TeamBindingError::Assignment)?;
                        if checked.ready_digest != route.ready_digest {
                            return Err(TeamBindingError::Assignment);
                        }
                    }
                };
                let result = tokio::select! {
                    biased;
                    () = lease.withdrawn() => Err(TeamBindingError::Assignment),
                    () = tokio::time::sleep_until(deadline.into()) => Err(TeamBindingError::Assignment),
                    () = tokio::time::sleep(remaining) => Err(TeamBindingError::Assignment),
                    () = token.cancelled() => Ok(()),
                    outcome = monitor => outcome,
                };
                // Wake the supervisor before the first cleanup await.
                signal_ended.cancel();
                publisher
                    .revoke_assigned(&receipt)
                    .await
                    .map_err(|_| TeamBindingError::Teardown)?;
                result
            }
            .await;
            if let Some((mapping, revision)) = owned {
                assignments
                    .revoke(route.identity(), &broker, &attempt, &mapping, revision)
                    .await
                    .map_err(|_| TeamBindingError::Teardown)?;
            }
            result
        });
        let Ok(exclusive) = admitted.await else {
            task.await.map_err(|_| TeamBindingError::Teardown)??;
            return Err(TeamBindingError::Assignment);
        };
        Ok(TeamBinding {
            exclusive,
            stop,
            ended,
            task,
        })
    }
}

// Sample the wall clock first so a scheduling delay can only shorten the grant.
fn bounded_expiry(requested: u64, deadline: Instant) -> Result<u64, TeamBindingError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TeamBindingError::Assignment)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let limit = u64::try_from((now + remaining).as_millis()).map_err(|_| TeamBindingError::Assignment)?;
    Ok(requested.min(limit))
}

/// Keep supervision live across concurrent legitimate history appends.
///
/// Only [`SessionRouteError::ConcurrentProgress`] is retried, and only by starting
/// verification from scratch. Authorization failures, unavailable authority, and
/// revoked or changed bindings stay fail-closed. The caller supplies the timeout.
async fn confirm_supervised_ready<R, F, Fut>(mut verify: F) -> Result<R, SessionRouteError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<R, SessionRouteError>>,
{
    loop {
        match verify().await {
            Err(SessionRouteError::ConcurrentProgress) => tokio::task::yield_now().await,
            outcome => return outcome,
        }
    }
}
