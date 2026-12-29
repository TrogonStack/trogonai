//! Opt-in RunSessionTurn path that watches an independent turn approval and
//! drives the same supervised execution as [`SessionRoutes::execute_managed_turn`]. Existing
//! [`super::SessionWorker`] callers keep the unmanaged admission path.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::{BoundHost, BrokerTurns, Dispatch, Installed, Lifetime, TurnExecutor, Turns, connect_worker};
use crate::provider_connection::settings_rpc::{self, Caller, SettingsError};
use crate::provider_connection::validation::session::{
    ApprovalLease, ApprovedPrimaryAccess, AttemptApprovals, ManagedTurnCall, ReadyEvidenceReader, ReadyLaunchAuthority,
    ReadyLease, SessionRoutes, SupervisedSession, TurnError, TurnHost, TurnReply, TurnRequest,
};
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

impl<S, O, C, E, L> TurnExecutor for ManagedSessionWorker<S, O, C, E, L>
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
        self.routes
            .execute_watched_turn(
                &self.runtime,
                ManagedTurnCall {
                    access: &self.access,
                    approval: &self.approvals,
                    caller,
                    request,
                    host: self.host.clone(),
                },
                |backend, prompt| self.guest.deliver(backend, prompt),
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

    pub(crate) async fn install(
        workers: Vec<Self>,
        client: &async_nats::Client,
    ) -> Result<Installed<ManagedWorkerLease<L::Lease, O>>, SettingsError> {
        let stopped = CancellationToken::new();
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
            turns.register(key, worker, live)?;
        }
        for lifetime in &lifetimes {
            lifetime.live.require_live().map_err(|_| SettingsError::Policy)?;
        }
        let turns = Arc::new(turns);
        let broker = BrokerTurns {
            dispatch: Dispatch::Shared,
            turns,
        };
        let service = settings_rpc::serve_on(client, broker, &prefix).await?;
        Ok(Installed {
            messages: None,
            service,
            lifetimes,
            stopped: stopped.drop_guard(),
        })
    }
}
