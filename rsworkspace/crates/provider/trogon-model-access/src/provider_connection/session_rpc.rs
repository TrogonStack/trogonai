//! Signed-in text turns for a host-owned Ready Session. The deployment
//! selects the Session, driver and Wasm release. No request can name them.

mod storage;
pub use storage::SessionStorage;

use std::sync::Arc;
use std::time::Duration;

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
    ApprovalLease, ApprovedPrimaryAccess, ReadyEvidenceReader, ReadyLaunchAuthority, SessionRoutes, TurnError,
    TurnHost, TurnRequest,
};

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
        || request.prompt.len() > 3072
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
            "bedrock" => model == super::bedrock::MODEL,
            "openai" => super::validator::is_dated_model(model),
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

struct Turns<W, L> {
    worker: Mutex<W>,
    live: Arc<L>,
    stopped: CancellationToken,
}

fn failure(error: TurnError) -> ServiceFault {
    match error {
        TurnError::Invalid => ServiceFault::invalid_argument("invalid Session turn"),
        TurnError::Denied => fault(Code::PERMISSION_DENIED, "Session access denied"),
        TurnError::Unavailable => unavailable(),
        TurnError::OutcomeUnknown => fault(Code::UNKNOWN, "Session outcome unconfirmed"),
    }
}

impl<S, A, C, E, L> Operation for Turns<SessionWorker<S, A, C, E, L>, CombinedLease<L::Lease, ApprovalLease>>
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
    const SERVICE: &'static str = "ProviderSessionService";
    const METHOD: &'static str = "RunSessionTurn";
    const DESCRIPTION: &'static str = "Runs an authorized text turn on a Ready Session";
    const TIMEOUT: Duration = Duration::from_secs(65);

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid Session turn");
        let request: Request = encoding.decode(bytes).map_err(|_| invalid())?;
        let turn = parse(&request).ok_or_else(invalid)?;
        let denied = || fault(Code::PERMISSION_DENIED, "Session access denied");
        self.live.require_live().map_err(|_| denied())?;
        let worker = self
            .worker
            .try_lock()
            .map_err(|_| fault(Code::RESOURCE_EXHAUSTED, "Session busy"))?;
        let execution = worker.routes.execute_turn(
            &worker.runtime,
            &worker.access,
            caller,
            turn,
            worker.host.clone(),
            |backend, prompt| worker.guest.deliver(backend, prompt),
        );
        let reply = tokio::select! {
            biased;
            () = self.stopped.cancelled() => return Err(denied()),
            () = self.live.withdrawn() => return Err(denied()),
            () = tokio::time::sleep_until(self.live.deadline().into()) => return Err(denied()),
            result = Box::pin(execution) => result.map_err(failure)?,
        };
        self.live.require_live().map_err(|_| denied())?;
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

pub(crate) struct Installed<L> {
    service: async_nats::service::Service,
    live: Arc<L>,
    stopped: tokio_util::sync::DropGuard,
    host: HostProviderLease,
}

impl<L: SessionAdmissionLease> Installed<L> {
    pub(crate) async fn run_until(self, shutdown: impl Future<Output = ()>) -> Result<(), SettingsError> {
        tokio::select! {
            () = shutdown => {},
            () = self.live.withdrawn() => {},
            () = tokio::time::sleep_until(self.live.deadline().into()) => {},
        }
        drop(self.stopped);
        self.host.revoke();
        self.service.stop().await.map_err(|_| SettingsError::Serve)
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
        let Ok(NatsTls::Enabled { client_cert, .. }) = &nats.tls else {
            return Err(SettingsError::Connection);
        };
        if matches!(nats.auth, NatsAuth::None) && client_cert.is_none() {
            return Err(SettingsError::Connection);
        }
        let client = trogon_nats::connect_once(nats, nats.auth.clone(), settings_rpc::NATS_TIMEOUT)
            .await
            .map_err(|_| SettingsError::Connection)?;
        self.install(&client).await?.run_until(shutdown).await
    }

    pub(crate) async fn install(
        self,
        client: &async_nats::Client,
    ) -> Result<Installed<CombinedLease<L::Lease, ApprovalLease>>, SettingsError> {
        let access = &self.access;
        if access.reader.kind() != PrincipalKind::Person {
            return Err(SettingsError::Policy);
        }
        let prefix = format!("{}.model_access.v1.{}", access.tenant, access.reader);
        let live = Arc::new(
            self.routes
                .authorize_worker(
                    &self.runtime,
                    access,
                    &self.host,
                    self.guest.component.digest().as_bytes(),
                )
                .await
                .map_err(|_| SettingsError::Policy)?,
        );
        live.require_live().map_err(|_| SettingsError::Policy)?;
        let host = self.guest.lease.clone();
        let stopped = CancellationToken::new();
        let turns = Turns {
            worker: Mutex::new(self),
            live: live.clone(),
            stopped: stopped.clone(),
        };
        let service = settings_rpc::serve_on(client, turns, &prefix).await?;
        Ok(Installed {
            service,
            live,
            stopped: stopped.drop_guard(),
            host,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            parent_node_id: "project".into(),
            connection_id: "primary".into(),
            expected_revision: 3,
            turn_id: Uuid::new_v4().to_string(),
            prompt: "é".repeat(1536),
        }
    }

    #[test]
    fn turn_requires_a_canonical_identity_and_bounded_prompt() {
        let mut valid = request();
        assert!(valid_request(&valid));
        for id in [
            Uuid::nil().to_string(),
            Uuid::from_bytes([0xff; 16]).to_string().to_uppercase(),
            Uuid::new_v4().simple().to_string(),
        ] {
            assert!(!valid_request(&Request {
                turn_id: id,
                ..valid.clone()
            }));
        }
        for connection in ["", "first.second", "wild*", "wild>", "two words", "newline\n"] {
            assert!(!valid_request(&Request {
                connection_id: connection.into(),
                ..valid.clone()
            }));
        }
        assert!(!valid_request(&Request {
            expected_revision: 0,
            ..valid.clone()
        }));
        assert!(!valid_request(&Request {
            parent_node_id: "é".repeat(129),
            ..valid.clone()
        }));
        assert!(!valid_request(&Request {
            prompt: " \t\n".into(),
            ..valid.clone()
        }));
        valid.prompt.push('!');
        assert!(!valid_request(&valid));
    }

    #[test]
    fn reply_matches_only_the_submitted_scope_and_supported_models() {
        let turn = request();
        let mut answer = Response {
            parent_node_id: turn.parent_node_id.clone(),
            connection_id: turn.connection_id.clone(),
            expected_revision: turn.expected_revision,
            turn_id: turn.turn_id.clone(),
            model: format!("bedrock/{}", super::super::bedrock::MODEL),
            text: "é".repeat(32768),
        };
        assert!(matches(&turn, &answer));
        answer.model = "openai/gpt-4.1-2025-04-14".into();
        assert!(matches(&turn, &answer));
        for other in [
            Response {
                parent_node_id: "other".into(),
                ..answer.clone()
            },
            Response {
                connection_id: "other".into(),
                ..answer.clone()
            },
            Response {
                turn_id: Uuid::new_v4().to_string(),
                ..answer.clone()
            },
            Response {
                expected_revision: 4,
                ..answer.clone()
            },
            Response {
                model: "bedrock/other".into(),
                ..answer.clone()
            },
            Response {
                model: "openai/undated".into(),
                ..answer.clone()
            },
            Response {
                model: "gpt-4.1-2025-04-14".into(),
                ..answer.clone()
            },
            Response {
                text: "  ".into(),
                ..answer.clone()
            },
        ] {
            assert!(!matches(&turn, &other));
        }
        answer.text.push('!');
        assert!(!matches(&turn, &answer));
    }
}
