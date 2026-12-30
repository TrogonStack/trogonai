//! Signed-in text turns for a host-owned Ready Session. The deployment
//! selects the Session, driver and Wasm release. No request can name them.

mod bound_host;
pub use bound_host::ManagedRelease;
mod client;
pub use client::{CaptureDecision, DecisionRequest, MessagesEndpoint, native_responses_model};
mod managed;
pub use managed::ManagedSessionWorker;
mod registry_assignment;
pub use registry_assignment::{RegistryAssignmentPins, RegistryOwners};
mod storage;
pub use storage::{ManagedAssignment, SessionStorage};
#[cfg(any(test, feature = "team-sessions"))]
mod owned;
#[cfg(any(test, feature = "team-sessions"))]
pub use owned::{OwnedSessionReply, OwnedSessionTurn};
#[cfg(any(test, feature = "trusted-acp-peer"))]
mod handoff;
#[cfg(any(test, feature = "trusted-acp-peer"))]
mod pair_gate;
#[cfg(any(test, feature = "trusted-acp-peer"))]
mod preissued_review;
#[cfg(any(test, feature = "trusted-acp-peer"))]
mod sender_record;
#[cfg(any(test, feature = "trusted-acp-peer"))]
mod sender_recovery;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use handoff::{HandoffRole, OwnedHandoffRole, RegistryHandoffRecipient, RegistryHandoffSender};
#[cfg(any(test, all(feature = "trusted-acp-peer", feature = "session-monitor")))]
pub(super) use pair_gate::PairGate;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use preissued_review::{
    OwnedSessionAssignment, PreissuedAssignment, PreissuedSessionReview, PreissuedSessionReviewError,
};
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub use sender_record::{PreissuedSenderRecovery, SenderReconnect};

/// A host callback after native model admission. Only the selected model is
/// passed to the observer, never the request, credentials or caller identity.
#[derive(Clone, Copy)]
pub struct ObserveResponses(pub fn(&str));

/// A short hash for joining a response to the relay ledger, kept in
/// process-local response extensions. It confers no access to the invocation.
#[derive(Clone, Copy)]
pub struct InvocationReference([u8; 8]);

impl InvocationReference {
    pub fn from_invocation(id: Uuid) -> Self {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&Sha256::digest(id.to_string().as_bytes())[..8]);
        Self(bytes)
    }

    pub fn to_hex(self) -> String {
        hex::encode(self.0)
    }
}

use crate::provider_connection::constants::MAX_TURN_PROMPT_BYTES;
use std::collections::BTreeMap;

use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};

use grpc_nats_micro::{ContentType, ServiceFault};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use trogon_decider_runtime::{StreamAppend, StreamPosition, StreamRead};
use trogon_identity_types::PrincipalKind;
use trogon_nats::{NatsAuth, NatsConfig, NatsTls};
use trogon_session_plan::{CombinedLease, ManagedReadyPlanIdentity};
use trogon_session_store::SessionAdmissionLease;
use trogon_session_store::{
    AssistantOutcomeAuthority, AssistantStartAuthority, SessionFactCodec, SessionKey, SessionRuntime,
    UserMessageAuthority,
};
use trogonai_harness_gateway::HostProviderBackend;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_wasmtime_host::{
    Capability, HostProviderLease, HostState, NativeHostPolicy, StoreScope,
    headless::{HeadlessExit, ManagedComponent, ManagedTurn, run_managed_component},
};
use trogonai_proto::google::rpc::Code;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    RunSessionTurnRequest as Request, RunSessionTurnResponse as Response,
};
use uuid::Uuid;

pub use super::settings_rpc::Caller;
use super::settings_rpc::{self, Operation, SettingsError, fault, unavailable};
use super::validation::session::{
    ApprovalLease, ApprovedPrimaryAccess, ReadyEvidenceReader, ReadyLaunchAuthority, ReadyLease, SessionRoutes,
    TurnError, TurnHost, TurnReply, TurnRequest,
};
#[cfg(any(test, feature = "team-sessions"))]
pub use super::validation::session::{OwnedPeerLaunch, TeamBindingError};

/// Which part of a joined Ready Session failed. If both failed, retain
/// both errors so an unconfirmed teardown cannot be mistaken for success.
#[cfg(any(test, feature = "team-sessions"))]
#[derive(Debug, thiserror::Error)]
pub enum SessionPeerError {
    #[error(transparent)]
    Rpc(#[from] SettingsError),
    #[error(transparent)]
    Peer(#[from] TeamBindingError),
    #[error("Session RPC and Peer both failed: {0}, {1}")]
    Both(SettingsError, TeamBindingError),
}

fn parse(request: &Request) -> Option<TurnRequest<'_>> {
    let id = Uuid::parse_str(&request.turn_id).ok()?;
    if id.is_nil()
        || id.to_string() != request.turn_id
        || !(1..=256).contains(&request.parent_node_id.len())
        || !(1..=256).contains(&request.connection_id.len())
        || request.connection_id.contains(['.', '*', '>'])
        || request
            .connection_id
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        || request.prompt.trim().is_empty()
        || request.prompt.len() > MAX_TURN_PROMPT_BYTES
    {
        return None;
    }
    Some(TurnRequest {
        project: &request.parent_node_id,
        connection: &request.connection_id,
        revision: StreamPosition::try_new(request.expected_revision).ok()?,
        id,
        text: &request.prompt,
    })
}

pub fn valid_request(request: &Request) -> bool {
    parse(request).is_some()
}

pub fn matches(request: &Request, response: &Response) -> bool {
    let supported = response
        .model
        .split_once('/')
        .is_some_and(|(provider, model)| match provider {
            "bedrock" => super::bedrock::is_supported_model(model),
            "anthropic" => super::messages::valid_model(model),
            "openai" => super::validator::is_dated_model(model),
            "google-gemini" => super::google::valid_model(model),
            _ => false,
        });
    supported
        && response.model.len() <= 512
        && response.turn_id == request.turn_id
        && response.parent_node_id == request.parent_node_id
        && response.connection_id == request.connection_id
        && response.expected_revision == request.expected_revision
        && !response.text.trim().is_empty()
        && response.text.len() <= 65536
}

/// The host measures the product at installation and retains its revocation handle.
pub struct BoundHost {
    pub component: Arc<ManagedComponent>,
    pub lease: HostProviderLease,
    pub clock: Arc<dyn Clock>,
    pub root: WorkspaceRoot,
}

impl BoundHost {
    pub async fn deliver(&self, backend: Arc<dyn HostProviderBackend>, prompt: String) -> Result<(), TurnError> {
        let state = HostState::with_policy(NativeHostPolicy::default())
            .with_store_scope(StoreScope::isolated(self.root.clone()))
            .with_available_capabilities([
                Capability::ConfigStore,
                Capability::SessionStore,
                Capability::PromptHistory,
                Capability::ResultStore,
                Capability::ToolCatalog,
                Capability::WorkspaceInfo,
            ]);
        let turn = ManagedTurn {
            backend,
            lease: self.lease.clone(),
            clock: self.clock.clone(),
            prompt,
            max_duration: Some(Duration::from_secs(45)),
        };
        // Return only the model owner's sealed, confirmed completion. The
        // guest's stdout and diagnostic stream are not authoritative.
        let exit = run_managed_component(
            &self.component,
            state,
            turn,
            &mut std::io::sink(),
            &mut std::io::sink(),
            std::future::pending(),
        )
        .await;
        if exit != HeadlessExit::Success {
            return Err(TurnError::OutcomeUnknown);
        }
        Ok(())
    }
}

pub struct SessionWorker<S, A, C, E, L> {
    pub routes: Arc<SessionRoutes<E, L>>,
    pub runtime: Arc<SessionRuntime<S, A, C>>,
    pub access: Arc<ApprovedPrimaryAccess>,
    pub host: TurnHost,
    pub guest: BoundHost,
}

async fn connect_worker(nats: &NatsConfig) -> Result<async_nats::Client, SettingsError> {
    let Ok(NatsTls::Enabled { client_cert, .. }) = &nats.tls else {
        return Err(SettingsError::Connection);
    };
    if matches!(nats.auth, NatsAuth::None) && client_cert.is_none() {
        return Err(SettingsError::Connection);
    }
    trogon_nats::connect_once(nats, nats.auth.clone(), settings_rpc::NATS_TIMEOUT)
        .await
        .map_err(|_| SettingsError::Connection)
}

struct Slot<W, L> {
    worker: Arc<Mutex<W>>,
    live: Arc<L>,
}

// One subscription per person. Keys come from the approved Ready plans.
struct Turns<W, L> {
    slots: BTreeMap<(String, String), Slot<W, L>>,
    stopped: CancellationToken,
}

impl<W, L: SessionAdmissionLease> Turns<W, L> {
    fn register(&mut self, key: (String, String), worker: W, live: Arc<L>) -> Result<(), SettingsError> {
        let std::collections::btree_map::Entry::Vacant(entry) = self.slots.entry(key) else {
            return Err(SettingsError::Policy);
        };
        entry.insert(Slot {
            worker: Arc::new(Mutex::new(worker)),
            live,
        });
        Ok(())
    }

    fn select(&self, request: &Request) -> Result<&Slot<W, L>, ServiceFault> {
        let key = (request.parent_node_id.clone(), request.connection_id.clone());
        let slot = self.slots.get(&key).ok_or_else(denied)?;
        slot.live.require_live().map_err(|_| denied())?;
        Ok(slot)
    }

    #[cfg(any(test, feature = "team-sessions"))]
    fn sole_key(&self) -> Result<&(String, String), SettingsError> {
        let mut keys = self.slots.keys();
        let key = keys.next().ok_or(SettingsError::Policy)?;
        if keys.next().is_some() {
            return Err(SettingsError::Policy);
        }
        Ok(key)
    }
}

fn denied() -> ServiceFault {
    fault(Code::PERMISSION_DENIED, "Session access denied")
}

/// Inputs for joining a restricted Peer to an already-admitted Session RPC.
#[cfg(any(test, feature = "team-sessions"))]
struct JoinedPeer<'a, E, L, S, A, C, W, Lease> {
    installed: Installed<Lease>,
    turns: Arc<Turns<W, Lease>>,
    routes: Arc<SessionRoutes<E, L>>,
    runtime: Arc<SessionRuntime<S, A, C>>,
    access: Arc<ApprovedPrimaryAccess>,
    js: &'a async_nats::jetstream::Context,
    launch: OwnedPeerLaunch,
    peer_client: async_nats::Client,
    stop: CancellationToken,
}

/// Install the restricted Peer against an already-admitted Session RPC.
/// Shared by [`SessionWorker`] and [`ManagedSessionWorker`] so reserved busy
/// denial, cancellation and lifetime teardown stay identical.
#[cfg(any(test, feature = "team-sessions"))]
async fn finish_joined_peer<E, L, S, A, C, W, Lease, F, Fut, T>(
    shutdown: &mut (impl Future<Output = ()> + Unpin),
    joined: JoinedPeer<'_, E, L, S, A, C, W, Lease>,
    worker: F,
) -> Result<Option<T>, SessionPeerError>
where
    E: ReadyEvidenceReader + 'static,
    L: ReadyLaunchAuthority + 'static,
    L::Lease: 'static,
    S: StreamRead<SessionKey> + 'static,
    A: trogon_session_store::ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity> + 'static,
    C: SessionFactCodec + 'static,
    W: TurnExecutor,
    Lease: SessionAdmissionLease + 'static,
    F: FnOnce(trogon_peer_nats::PeerRpcClient, OwnedSessionTurn) -> Fut,
    Fut: Future<Output = T>,
{
    let JoinedPeer {
        installed,
        turns,
        routes,
        runtime,
        access,
        js,
        launch,
        peer_client,
        stop,
    } = joined;
    let caller = Caller {
        tenant: access.tenant.clone(),
        person: access.reader.clone(),
    };
    let (project, connection) = turns.sole_key()?.clone();
    let turn = OwnedSessionTurn::bind(turns, project, connection, caller);
    #[cfg(any(test, feature = "trusted-acp-peer"))]
    let admission = access.clone();
    let peer_stop = stop.clone();
    let peer = routes.supervise_admitted_peer(
        runtime,
        &access,
        js,
        launch,
        peer_client,
        |rpc, _exclusive| async move {
            #[cfg(any(test, feature = "trusted-acp-peer"))]
            let turn = turn.with_admission(admission, _exclusive);
            let stop = peer_stop;
            // Retire the RPC before storage cleanup. Retire a dispatched
            // guest call even if the worker moved it to another task.
            let _guard = stop.clone().drop_guard();
            let _retire = turn.retire_on_drop();
            tokio::select! {
                biased;
                () = stop.cancelled() => None,
                output = async move { worker(rpc, turn).await } => Some(output),
            }
        },
    );
    let mut requested = false;
    let rpc = installed.run_until(async {
        tokio::select! {
            biased;
            () = &mut *shutdown => requested = true,
            () = stop.cancelled() => {},
        }
    });
    // Poll RPC retirement first. Once ownership startup is polled it must
    // finish its conditional writes and teardown even on cancellation.
    let (served, owned) = tokio::join!(biased; rpc, async {
        let _guard = stop.clone().drop_guard();
        if stop.is_cancelled() {
            return Ok(None);
        }
        peer.await
    });
    match (served, owned) {
        (Err(rpc), Err(peer)) => Err(SessionPeerError::Both(rpc, peer)),
        (Err(err), _) => Err(err.into()),
        (_, Err(err)) => Err(err.into()),
        (Ok(()), Ok(None)) if !requested => Err(TeamBindingError::Assignment.into()),
        (Ok(()), Ok(output)) => Ok(output),
    }
}

fn failure(error: TurnError) -> ServiceFault {
    match error {
        TurnError::Invalid => ServiceFault::invalid_argument("invalid Session turn"),
        TurnError::Denied => fault(Code::PERMISSION_DENIED, "Session access denied"),
        TurnError::Unavailable => unavailable(),
        TurnError::OutcomeUnknown => fault(Code::UNKNOWN, "Session outcome unconfirmed"),
    }
}

trait TurnExecutor: Send + Sync + 'static {
    fn execute(
        &self,
        caller: &Caller,
        request: TurnRequest<'_>,
    ) -> impl Future<Output = Result<TurnReply, TurnError>> + Send;
}

impl<S, A, C, E, L> TurnExecutor for SessionWorker<S, A, C, E, L>
where
    E: ReadyEvidenceReader + 'static,
    L: ReadyLaunchAuthority + 'static,
    L::Lease: 'static,
    S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
    A: UserMessageAuthority<PlanIdentity = ManagedReadyPlanIdentity>
        + AssistantStartAuthority
        + AssistantOutcomeAuthority
        + 'static,
    C: SessionFactCodec + 'static,
{
    async fn execute(&self, caller: &Caller, request: TurnRequest<'_>) -> Result<TurnReply, TurnError> {
        self.routes
            .execute_turn(
                &self.runtime,
                &self.access,
                caller,
                request,
                self.host.clone(),
                |backend, prompt| self.guest.deliver(backend, prompt),
            )
            .await
    }
}

impl<W: TurnExecutor, L: SessionAdmissionLease + 'static> Operation for Arc<Turns<W, L>> {
    const SERVICE: &'static str = "ProviderSessionService";
    const METHOD: &'static str = "RunSessionTurn";
    const DESCRIPTION: &'static str = "Runs an authorized text turn on a Ready Session";
    const TIMEOUT: Duration = Duration::from_secs(65);

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid Session turn");
        let request: Request = encoding.decode(bytes).map_err(|_| invalid())?;
        let turn = parse(&request).ok_or_else(invalid)?;
        let slot = self.select(&request)?;
        let worker = slot
            .worker
            .try_lock()
            .map_err(|_| fault(Code::RESOURCE_EXHAUSTED, "Session busy"))?;
        let execution = worker.execute(caller, turn);
        let reply = tokio::select! {
            biased;
            () = self.stopped.cancelled() => return Err(denied()),
            () = slot.live.withdrawn() => return Err(denied()),
            () = tokio::time::sleep_until(slot.live.deadline().into()) => return Err(denied()),
            result = Box::pin(execution) => result.map_err(failure)?,
        };
        slot.live.require_live().map_err(|_| denied())?;
        let response = Response {
            parent_node_id: request.parent_node_id.clone(),
            connection_id: request.connection_id.clone(),
            expected_revision: request.expected_revision,
            turn_id: request.turn_id.clone(),
            model: reply.model,
            text: reply.text,
        };
        if !matches(&request, &response) {
            return Err(unavailable());
        }
        encoding.encode(&response).map_err(|_| unavailable())
    }
}

#[derive(Clone, Copy)]
enum Dispatch {
    Shared,
    #[cfg(any(test, feature = "team-sessions"))]
    Reserved,
}

// Keep the authenticated endpoint responsive during an owner reservation,
// without giving a second publisher a path around the review decision.
struct BrokerTurns<R> {
    dispatch: Dispatch,
    turns: R,
}

impl<R: Operation> Operation for BrokerTurns<R> {
    const SERVICE: &'static str = R::SERVICE;
    const METHOD: &'static str = R::METHOD;
    const DESCRIPTION: &'static str = R::DESCRIPTION;
    const TIMEOUT: Duration = R::TIMEOUT;

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        if !matches!(self.dispatch, Dispatch::Shared) {
            return Err(fault(Code::RESOURCE_EXHAUSTED, "Session busy"));
        }
        self.turns.call(caller, bytes, encoding).await
    }
}

struct Lifetime<L> {
    live: Arc<L>,
    host: HostProviderLease,
}

impl<L> Drop for Lifetime<L> {
    fn drop(&mut self) {
        self.host.revoke();
    }
}

pub(crate) struct Installed<L> {
    service: async_nats::service::Service,
    messages: Option<(tokio::net::TcpListener, axum::Router)>,
    lifetimes: Vec<Lifetime<L>>,
    stopped: tokio_util::sync::DropGuard,
}

impl<L: SessionAdmissionLease> Installed<L> {
    pub(crate) async fn run_until(self, shutdown: impl Future<Output = ()>) -> Result<(), SettingsError> {
        // Retire each guest as soon as its own approval ends. Keep the
        // subscription for the remaining accounts until the last one exits.
        let retired = futures_util::future::join_all(self.lifetimes.into_iter().map(|lifetime| async move {
            tokio::select! {
                () = lifetime.live.withdrawn() => {},
                () = tokio::time::sleep_until(lifetime.live.deadline().into()) => {},
            }
            drop(lifetime);
        }));
        let http = async {
            match self.messages {
                Some((listener, router)) => axum::serve(listener, router).await.map_err(|_| SettingsError::Serve),
                None => std::future::pending().await,
            }
        };
        let result = tokio::select! {
            () = shutdown => Ok(()),
            _ = retired => Ok(()),
            result = http => result,
        };
        drop(self.stopped);
        self.service.stop().await.map_err(|_| SettingsError::Serve)?;
        result
    }
}

impl<S, A, C, E, L> SessionWorker<S, A, C, E, L>
where
    E: ReadyEvidenceReader + 'static,
    L: ReadyLaunchAuthority + 'static,
    L::Lease: 'static,
    S: StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static,
    A: UserMessageAuthority<PlanIdentity = ManagedReadyPlanIdentity>
        + AssistantStartAuthority
        + AssistantOutcomeAuthority
        + 'static,
    C: SessionFactCodec + 'static,
{
    /// Run one authorized Session for one principal. The caller supplies
    /// the deployment's workload identity and an attempt shutdown signal.
    pub async fn run(self, nats: &NatsConfig, shutdown: impl Future<Output = ()>) -> Result<(), SettingsError> {
        Self::run_many(vec![self], nats, shutdown).await
    }

    /// Install all approved accounts of one person on their single endpoint.
    /// Each worker needs a distinct guest lease and a unique project/connection.
    pub async fn run_many(
        workers: Vec<Self>,
        nats: &NatsConfig,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), SettingsError> {
        Self::run_endpoints(workers, nats, None, shutdown).await
    }

    /// Serve the authenticated local Messages API and the existing Session RPC.
    /// Both surfaces share one admission lease and busy lock per account.
    pub async fn run_many_with_messages(
        workers: Vec<Self>,
        nats: &NatsConfig,
        endpoint: MessagesEndpoint,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), SettingsError> {
        Self::run_endpoints(workers, nats, Some(endpoint), shutdown).await
    }

    async fn run_endpoints(
        workers: Vec<Self>,
        nats: &NatsConfig,
        endpoint: Option<MessagesEndpoint>,
        shutdown: impl Future<Output = ()>,
    ) -> Result<(), SettingsError> {
        let client = connect_worker(nats).await?;
        Self::install(workers, &client, endpoint)
            .await?
            .run_until(shutdown)
            .await
    }

    /// Supervise a restricted Peer for this approved Ready Session.
    /// Construct the future before moving the Session worker into [`Self::run`].
    /// The future owns its handles so both operations can run concurrently.
    #[cfg(any(test, feature = "team-sessions"))]
    pub fn supervise_owned_peer<F, Fut, T>(
        &self,
        js: &async_nats::jetstream::Context,
        launch: OwnedPeerLaunch,
        client: async_nats::Client,
        worker: F,
    ) -> impl Future<Output = Result<T, TeamBindingError>> + use<S, A, C, E, L, F, Fut, T>
    where
        F: FnOnce(trogon_peer_nats::PeerRpcClient) -> Fut,
        Fut: Future<Output = T>,
    {
        let routes = self.routes.clone();
        let runtime = self.runtime.clone();
        let access = self.access.clone();
        let js = js.clone();
        async move {
            routes
                .supervise_owned_peer_worker(runtime, &access, &js, launch, client, worker)
                .await
        }
    }

    /// Install the signed Session RPC before starting the restricted Peer.
    /// Returns the worker output on completion or `None` on requested shutdown.
    /// The callback must be cancellation-safe. Await this future through shutdown
    /// to confirm RPC retirement and cleanup of both ownership records.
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

    /// Reserve the installed Session for one in-process turn. Direct RPC
    /// turns report busy from installation through teardown, including while
    /// a human review is pending. For a separate RPC relay use [`Self::run_with_owned_peer`].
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
        let runtime = self.runtime.clone();
        let access = self.access.clone();
        let (installed, turns) = Self::install_with_stop(vec![self], &client, None, stop.clone(), dispatch).await?;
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
        endpoint: Option<MessagesEndpoint>,
    ) -> Result<Installed<CombinedLease<ReadyLease<L::Lease, A::Lease>, ApprovalLease>>, SettingsError> {
        Ok(
            Self::install_with_stop(workers, client, endpoint, CancellationToken::new(), Dispatch::Shared)
                .await?
                .0,
        )
    }

    async fn install_with_stop(
        workers: Vec<Self>,
        client: &async_nats::Client,
        endpoint: Option<MessagesEndpoint>,
        stopped: CancellationToken,
        dispatch: Dispatch,
    ) -> Result<
        (
            Installed<CombinedLease<ReadyLease<L::Lease, A::Lease>, ApprovalLease>>,
            Arc<Turns<Self, CombinedLease<ReadyLease<L::Lease, A::Lease>, ApprovalLease>>>,
        ),
        SettingsError,
    > {
        let first = &workers.first().ok_or(SettingsError::Policy)?.access;
        if first.reader.kind() != PrincipalKind::Person
            || endpoint.as_ref().is_some_and(|local| {
                !local.belongs_to(first)
                    || !workers
                        .iter()
                        .any(|worker| worker.routes.supports_messages(&worker.access.model))
            })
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
                .authorize_worker(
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
        let messages = endpoint.map(|local| local.attach(turns.clone()));
        let broker = BrokerTurns {
            dispatch,
            turns: turns.clone(),
        };
        let service = settings_rpc::serve_on(client, broker, &prefix).await?;
        Ok((
            Installed {
                messages,
                service,
                lifetimes,
                stopped: stopped.drop_guard(),
            },
            turns,
        ))
    }
}

#[cfg(test)]
mod tests;
