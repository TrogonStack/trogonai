//! Keep an independently assigned Team Session published for one Ready attempt.
//! The Session owner holds its own JetStream credentials. Neither the Peer
//! connector nor the Team host can supply a runtime assignment here.

#[cfg(test)]
mod tests;

use std::future::Future;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_session_store::SessionAdmissionLease;
use trogon_team_nats::{
    ReadyAttemptPin, TeamSessionAssignmentPublisher, TeamSessionPublisher, TrustedTeamSessionRuntime,
    VerifiedBrokerAccount,
};

use super::{
    ApprovedPrimaryAccess, ManagedReadyPlanIdentity, PrimaryGrantAuthority, ReadyEvidenceReader, ReadyLaunchAuthority,
    ReadyPlanAuthority, SessionFactCodec, SessionKey, SessionRouteError, SessionRoutes, SessionRuntime, StreamRead,
    wire,
};

/// Dropping this handle requests teardown. Await `stop` to confirm it.
#[must_use = "keep the binding alive until the Session stops"]
pub struct TeamBinding {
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
        self.start_binding(runtime, access, js, None).await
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
        self.start_binding(runtime, access, js, Some((assignment, expires_at_ms)))
            .await
    }

    async fn start_binding<S, A, C>(
        self: &Arc<Self>,
        runtime: Arc<SessionRuntime<S, A, C>>,
        access: &ApprovedPrimaryAccess,
        js: &async_nats::jetstream::Context,
        issue: Option<(TrustedTeamSessionRuntime, u64)>,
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
        let issue = issue
            .map(|(mapping, expiry)| bounded_expiry(expiry, deadline).map(|bounded| (mapping, bounded)))
            .transpose()?;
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
            let owned = match issue {
                Some((mapping, expires_at_ms)) => {
                    let revision = assignments
                        .create_exclusive(route.identity(), &broker, &attempt, &mapping, expires_at_ms)
                        .await
                        .map_err(|_| TeamBindingError::Assignment)?;
                    Some((mapping, revision))
                }
                None => None,
            };
            // Keep cleanup outside the fallible publication path. A caller
            // collision or a cancelled start still retires our assignment.
            let result = async {
                if token.is_cancelled() || lease.require_live().is_err() || Instant::now() >= deadline {
                    return Err(TeamBindingError::Assignment);
                }
                let receipt = match &owned {
                    Some((_, revision)) => {
                        publisher
                            .publish_assigned_at(route.identity(), &broker, &attempt, &assignments, *revision)
                            .await
                    }
                    None => {
                        publisher
                            .publish_assigned(route.identity(), &broker, &attempt, &assignments)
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
                    if started.send(()).is_err() {
                        return Ok(());
                    }
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                        let checked = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            routes.verify_ready(&runtime, &reader, &launch.key, &launch.attempt, &digest),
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
        if admitted.await.is_err() {
            task.await.map_err(|_| TeamBindingError::Teardown)??;
            return Err(TeamBindingError::Assignment);
        }
        Ok(TeamBinding { stop, ended, task })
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
