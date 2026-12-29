//! Opt-in RunSessionTurn path that watches an independent turn approval and
//! drives the same supervised execution as [`SessionRoutes::execute_managed_turn`]. Existing
//! [`super::SessionWorker`] callers keep the unmanaged admission path.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::{BoundHost, BrokerTurns, Dispatch, Installed, Lifetime, TurnExecutor, Turns, connect_worker};
#[cfg(any(test, feature = "team-sessions"))]
use super::{JoinedPeer, OwnedSessionTurn, SessionPeerError, finish_joined_peer};
use crate::provider_connection::settings_rpc::{self, Caller, SettingsError};
use crate::provider_connection::validation::session::{
    ApprovalLease, ApprovedPrimaryAccess, AttemptApprovals, ManagedTurnCall, ReadyEvidenceReader, ReadyLaunchAuthority,
    ReadyLease, SessionRoutes, SupervisedSession, TurnError, TurnHost, TurnInventory, TurnReply, TurnRequest,
};
#[cfg(any(test, feature = "team-sessions"))]
use crate::provider_connection::validation::session::{OwnedPeerLaunch, TeamBindingError};
use tokio_util::sync::CancellationToken;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_identity_types::PrincipalKind;
use trogon_nats::NatsConfig;
use trogon_session_plan::{CombinedLease, ManagedPlanSourceLease, PlanAdmissionLease, PlanOwners};
use trogon_session_store::{SessionAdmissionLease, SessionFactCodec, SessionKey};

type ManagedPlanLease<O> = PlanAdmissionLease<<O as PlanOwners>::SourceLease, <O as PlanOwners>::PlanLease>;
type ManagedWorkerLease<Launch, O> = CombinedLease<ReadyLease<Launch, ManagedPlanLease<O>>, ApprovalLease>;

/// Signed-in text turns under an independently approved managed turn.
///
/// The deployment supplies the supervised Session, read-only turn approvals for
/// the authenticated Ready attempt. The RPC never mints approvals, never
/// accepts a caller-chosen identity and never falls back to unmanaged admission.
pub struct ManagedSessionWorker<S, O, C, E, L> {
    pub routes: Arc<SessionRoutes<E, L>>,
    pub runtime: SupervisedSession<S, O, C>,
    pub access: Arc<ApprovedPrimaryAccess>,
    /// Read-only inventory handle. Approvals are never published from this worker.
    pub approvals: AttemptApprovals,
    pub host: TurnHost,
    pub guest: BoundHost,
}

struct InstalledManaged<W> {
    worker: W,
    dispatch: Dispatch,
}

impl<S, O, C, E, L> TurnExecutor for InstalledManaged<ManagedSessionWorker<S, O, C, E, L>>
where
    E: ReadyEvidenceReader + 'static,
    L: ReadyLaunchAuthority + 'static,
    L::Lease: 'static,
    S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
    O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
    C: SessionFactCodec + 'static,
{
    /// Watch the independent turn approval and drive one managed turn.
    async fn execute(&self, caller: &Caller, request: TurnRequest<'_>) -> Result<TurnReply, TurnError> {
        let worker = &self.worker;
        let approval = match self.dispatch {
            Dispatch::Shared => TurnInventory::Immediate(&worker.approvals),
            #[cfg(any(test, feature = "team-sessions"))]
            Dispatch::Reserved => TurnInventory::Enrolled(&worker.approvals),
        };
        worker
            .routes
            .execute_watched_turn(
                &worker.runtime,
                ManagedTurnCall {
                    access: &worker.access,
                    approval,
                    caller,
                    request,
                    host: worker.host.clone(),
                },
                |backend, prompt| worker.guest.deliver(backend, prompt),
            )
            .await
    }
}

impl<S, O, C, E, L> ManagedSessionWorker<S, O, C, E, L>
where
    E: ReadyEvidenceReader + 'static,
    L: ReadyLaunchAuthority + 'static,
    L::Lease: 'static,
    S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
    O: PlanOwners<PlanLease: ManagedPlanSourceLease> + 'static,
    C: SessionFactCodec + 'static,
{
    /// Run one managed Session for one principal.
    pub async fn run(self, nats: &NatsConfig, shutdown: impl Future<Output = ()>) -> Result<(), SettingsError> {
        Self::run_many(vec![self], nats, shutdown).await
    }

    /// Install all managed accounts of one person on their single endpoint.
    pub async fn run_many(
        workers: Vec<Self>,
        nats: &NatsConfig,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), SettingsError> {
        let client = connect_worker(nats).await?;
        Self::install(workers, &client).await?.run_until(shutdown).await
    }

    /// Supervise a restricted Peer for this managed Ready Session.
    /// Construct the future before moving the worker into [`Self::run`].
    #[cfg(any(test, feature = "team-sessions"))]
    pub fn supervise_owned_peer<F, Fut, T>(
        &self,
        js: &async_nats::jetstream::Context,
        launch: OwnedPeerLaunch,
        client: async_nats::Client,
        worker: F,
    ) -> impl Future<Output = Result<T, TeamBindingError>> + use<S, O, C, E, L, F, Fut, T>
    where
        F: FnOnce(trogon_peer_nats::PeerRpcClient) -> Fut,
        Fut: Future<Output = T>,
    {
        let routes = self.routes.clone();
        let access = self.access.clone();
        let reads = self
            .runtime
            .turn_reader(&access.tenant, &access.key)
            .map_err(|_| TeamBindingError::Assignment);
        let js = js.clone();
        async move {
            let runtime = reads?;
            routes
                .supervise_owned_peer_worker(runtime, &access, &js, launch, client, worker)
                .await
        }
    }

    /// Install the managed Session RPC before starting the restricted Peer.
    /// Shared dispatch keeps the authenticated relay available for concurrent
    /// turns. Returns `None` on requested shutdown.
    #[cfg(any(test, feature = "team-sessions"))]
    pub async fn run_with_owned_peer<F, Fut, T>(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        launch: OwnedPeerLaunch,
        peer_client: async_nats::Client,
        worker: F,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<T>, SessionPeerError>
    where
        F: FnOnce(trogon_peer_nats::PeerRpcClient) -> Fut,
        Fut: Future<Output = T>,
    {
        self.run_joined(
            (nats, Dispatch::Shared),
            js,
            launch,
            peer_client,
            |rpc, turn| async move {
                drop(turn);
                worker(rpc).await
            },
            shutdown,
        )
        .await
    }

    /// Reserve the installed managed Session for one in-process turn. Direct
    /// RPC turns report busy (code 8) from installation through teardown.
    /// Managed admission stays exact: no unmanaged fallback and no approval mint.
    #[cfg(any(test, feature = "team-sessions"))]
    pub async fn run_with_owned_session_turn<F, Fut, T>(
        self,
        nats: &NatsConfig,
        js: &async_nats::jetstream::Context,
        launch: OwnedPeerLaunch,
        peer_client: async_nats::Client,
        worker: F,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<T>, SessionPeerError>
    where
        F: FnOnce(trogon_peer_nats::PeerRpcClient, OwnedSessionTurn) -> Fut,
        Fut: Future<Output = T>,
    {
        self.run_joined((nats, Dispatch::Reserved), js, launch, peer_client, worker, shutdown)
            .await
    }

    #[cfg(any(test, feature = "team-sessions"))]
    async fn run_joined<F, Fut, T>(
        self,
        (nats, dispatch): (&NatsConfig, Dispatch),
        js: &async_nats::jetstream::Context,
        launch: OwnedPeerLaunch,
        peer_client: async_nats::Client,
        worker: F,
        shutdown: impl Future<Output = ()>,
    ) -> Result<Option<T>, SessionPeerError>
    where
        F: FnOnce(trogon_peer_nats::PeerRpcClient, OwnedSessionTurn) -> Fut,
        Fut: Future<Output = T>,
    {
        tokio::pin!(shutdown);
        let client = tokio::select! {
            biased;
            () = &mut shutdown => return Ok(None),
            client = connect_worker(nats) => client?,
        };
        let stop = CancellationToken::new();
        let routes = self.routes.clone();
        let access = self.access.clone();
        let runtime = self
            .runtime
            .turn_reader(&access.tenant, &access.key)
            .map_err(|_| TeamBindingError::Assignment)?;
        let (installed, turns) = Self::install_with_stop(vec![self], &client, stop.clone(), dispatch).await?;
        finish_joined_peer(
            &mut shutdown,
            JoinedPeer {
                installed,
                turns,
                routes,
                runtime,
                access,
                js,
                launch,
                peer_client,
                stop,
            },
            worker,
        )
        .await
    }

    pub(crate) async fn install(
        workers: Vec<Self>,
        client: &async_nats::Client,
    ) -> Result<Installed<ManagedWorkerLease<L::Lease, O>>, SettingsError> {
        Ok(
            Self::install_with_stop(workers, client, CancellationToken::new(), Dispatch::Shared)
                .await?
                .0,
        )
    }

    async fn install_with_stop(
        workers: Vec<Self>,
        client: &async_nats::Client,
        stopped: CancellationToken,
        dispatch: Dispatch,
    ) -> Result<
        (
            Installed<ManagedWorkerLease<L::Lease, O>>,
            Arc<Turns<InstalledManaged<Self>, ManagedWorkerLease<L::Lease, O>>>,
        ),
        SettingsError,
    > {
        let first = &workers.first().ok_or(SettingsError::Policy)?.access;
        if first.reader.kind() != PrincipalKind::Person
            || workers
                .iter()
                .any(|worker| worker.access.tenant != first.tenant || worker.access.reader != first.reader)
        {
            return Err(SettingsError::Policy);
        }
        let prefix = format!("{}.model_access.v1.{}", first.tenant, first.reader);
        let mut turns = Turns {
            slots: BTreeMap::new(),
            stopped: stopped.clone(),
        };
        let mut lifetimes = Vec::with_capacity(workers.len());
        for worker in workers {
            let (key, lease) = worker
                .routes
                .authorize_managed_worker(
                    &worker.runtime,
                    &worker.access,
                    &worker.host,
                    worker.guest.component.digest().as_bytes(),
                )
                .await
                .map_err(|_| SettingsError::Policy)?;
            let live = Arc::new(lease);
            lifetimes.push(Lifetime {
                live: live.clone(),
                host: worker.guest.lease.clone(),
            });
            turns.register(key, InstalledManaged { worker, dispatch }, live)?;
        }
        for lifetime in &lifetimes {
            lifetime.live.require_live().map_err(|_| SettingsError::Policy)?;
        }
        let turns = Arc::new(turns);
        let broker = BrokerTurns {
            dispatch,
            turns: turns.clone(),
        };
        let service = settings_rpc::serve_on(client, broker, &prefix).await?;
        Ok((
            Installed {
                messages: None,
                service,
                lifetimes,
                stopped: stopped.drop_guard(),
            },
            turns,
        ))
    }
}
