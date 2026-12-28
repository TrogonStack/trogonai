//! One client-owned turn over ACP v1. Only the launcher chooses the model endpoint.
//! A connection cannot change its tools, resume an earlier session or run another prompt.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        constant_outside_constants_module,
        reason = "This compatibility bound belongs to the hosted route module."
    )
)]

mod continuation;
pub(crate) mod history;
mod pictures;
pub(crate) mod preflight;
mod record;
mod responses;
pub(crate) mod tool_state;

use history::HistoryMessage;
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogonai_harness_config::{MaxAgentSteps, Registry};
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_tooling::host_tool_runtime::HostToolRuntime;
use trogonai_harness_types::{
    Credential, CredentialSource, Message, ModelId, ProviderId, ReasoningEffort, ToolCall, ToolName,
};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::jsonrpc;
use crate::jsonrpc::ProviderFailure;
use crate::native_sessions::{invalid_params, write_response};
use crate::resolved_credential::ResolvedCredential;
use crate::server::ServerState;
use crate::session_backend::SessionBackendError;
use crate::wire::{AcpMethod, InitializeRequest, ProtocolVersion};
use trogonai_harness_agent::context_contract::{EmptyContextProvider, Registry as ContextRegistry};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::PromptPolicy;
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport, ResponseCompletion};
use trogonai_harness_tooling::{Mode, Modes, OutputLimit, ReadOnlyTools};
use trogonai_harness_types::ModeId;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitializeResult {
    protocol_version: u16,
    agent_capabilities: serde_json::Map<String, Value>,
    #[serde(rename = "_meta")]
    metadata: InitializeMetadata,
}

#[derive(Serialize)]
struct InitializeMetadata {
    libtrogonai: HostedCapabilities,
}

#[derive(Serialize)]
struct HostedCapabilities {
    hosted: HostedVersion,
}

#[derive(Serialize)]
struct HostedVersion {
    version: u16,
    features: &'static [&'static str],
    #[serde(rename = "maxToolResultBytes")]
    max_tool_result_bytes: usize,
}

/// A provider and model bound by the launcher before accepting client input.
pub struct HostedRoute {
    registry: Registry,
    provider: ProviderId,
    model: ModelId,
    credential: Credential,
    requests: Arc<Requests>,
}

impl HostedRoute {
    /// Binds one configured provider to its only declared model.
    ///
    /// # Errors
    /// Refuses an ambiguous route or one with implicit model fallback.
    pub fn new(mut registry: Registry, credential: Credential) -> Result<Self, &'static str> {
        let [definition] = registry.definitions.as_mut_slice() else {
            return Err("expected one hosted provider");
        };
        let [metadata] = definition.model_metadata.as_slice() else {
            return Err("expected one hosted model");
        };
        if metadata.refusal_fallback != trogonai_harness_gateway::RefusalFallback::Off
            || matches!(&definition.protocol, trogonai_harness_config::Protocol::OpenaiChatCompletions { fallback_models, .. } if !fallback_models.is_empty())
        {
            return Err("hosted routes do not allow model fallback");
        }
        definition.unknown_outcome = trogonai_harness_gateway::UnknownOutcome::Stop;
        let model = ModelId::new(&metadata.id).map_err(|_| "invalid hosted model")?;
        let provider = ProviderId::parse(&definition.id)
            .filter(|id| matches!(id, ProviderId::Configured(_)))
            .and_then(|id| id.bind(&registry).ok())
            .ok_or("invalid hosted provider")?;
        Ok(Self {
            registry,
            provider,
            model,
            credential,
            requests: Arc::default(),
        })
    }

    /// Constructs the server with an empty context provider, host tools only and
    /// one HTTP request per approval. Supply an isolated host with no profile and a
    /// dedicated transport. Pass a fresh `Rc::new(WasmSessionBackend::new(VolatileStore::default()))`
    /// from [`crate::wasm_sessions`] to [`ServerState::serve_async`] so the session
    /// cannot read or persist another turn's history.
    pub fn server<T>(
        self,
        transport: T,
        sink: Box<dyn jsonrpc::FrameSink>,
        host: crate::server::ServerHost,
    ) -> ServerState<HostedTransport<T>> {
        let resolved = ResolvedCredential::unresolved();
        let mode = const { ModeId::from_static("hosted") };
        let modes = Modes::new(
            mode.clone(),
            ReadOnlyTools::none(),
            [Mode::new(mode, "Hosted").confirming(PermissionMode::Ask)],
        );
        let mut config = LaunchConfig::new(
            self.model.clone(),
            MaxAgentSteps::from_count(1),
            0,
            ChatUrl::default(),
            "/models",
            GatewayProvider::new(
                HostedTransport {
                    inner: transport,
                    clock: host.clock.clone(),
                    requests: self.requests.clone(),
                },
                resolved.clone(),
            ),
            Box::new(NoSecretStore),
            PromptPolicy::new(""),
            ContextRegistry::new(Arc::new(EmptyContextProvider)),
            modes,
            64,
            65_536,
            2_000,
            4_096,
            OutputLimit::DEFAULT,
            OutputLimit::DEFAULT,
            1,
        )
        .with_composed_tools_only(true)
        .with_allow_native_tools(false)
        .with_allow_acp_mcp(false)
        .with_inline_tool_results(true)
        .with_saved_directories_suppressed(true)
        .with_step_pacing(StepPacing::Silent)
        .with_history_strategy(HistoryStrategy::Whole);
        config.turn_policy.stall_until_limit = true;
        config.permission_override = Some(PermissionMode::Ask);
        let mut state =
            ServerState::new_with_resolved_credential(config, sink, host, resolved).with_libtrogonai_capabilities();
        state.hosted_route = Some(self);
        state
    }

    pub(crate) fn initialize<T>(
        &self,
        state: &ServerState<T>,
        msg: &jsonrpc::Message,
        request: InitializeRequest,
    ) -> Result<(), SessionBackendError> {
        let Ok((turn, limit, effort)) = HostedTurn::parse(&request, msg.params.as_ref(), self.requests.clone()) else {
            return invalid_params(
                state,
                msg,
                msg.params
                    .as_ref()
                    .and_then(|params| preflight::check(params).err())
                    .unwrap_or("expected hosted ACP v1 with instructions, tools and valid turn settings"),
            );
        };
        if turn.result_pictures.is_some()
            && !matches!(
                &self.registry.definitions[0].protocol,
                trogonai_harness_config::Protocol::AnthropicMessages { .. }
            )
        {
            return invalid_params(state, msg, "resultPictures requires a Messages route");
        }
        if turn.json_responses
            && !matches!(
                &self.registry.definitions[0].protocol,
                trogonai_harness_config::Protocol::OpenaiResponses { .. }
            )
        {
            return invalid_params(state, msg, "jsonResponses requires a Responses route");
        }
        let result_limit = turn.result_limit;
        let Ok(root) = WorkspaceRoot::new("/") else {
            return invalid_params(state, msg, "invalid virtual workspace");
        };
        {
            let mut connection = state.connection.borrow_mut();
            connection.workspace_root = Some(root);
            connection.session_titles = false;
            connection.subagent_worktrees = false;
            connection.context_enabled = false;
            connection.provider = self.provider;
            connection.configured_providers = self.registry.clone();
            connection.selected_model = Some(self.model.clone());
            connection.configured_model = Some(self.model.clone());
            connection.process_model_override = true;
            connection.permission_mode = PermissionMode::Ask;
            connection.api_key = Some(self.credential.clone());
            connection.credential_source = Some(CredentialSource::Configured);
            connection.resolved_credential.resolve(self.credential.clone(), None);
            connection.host_tools_manifest = request.host_tools_manifest;
            connection.host_instructions = request.host_instructions;
            self.requests
                .json_responses
                .store(turn.json_responses, std::sync::atomic::Ordering::SeqCst);
            if let Some(scope) = &turn.response_scope {
                let _ = self.requests.response_scope.set(scope.clone());
            }
            if let Some(policy) = turn.result_pictures {
                let _ = self.requests.result_pictures.set(policy);
            }
            connection.max_tool_result_bytes = result_limit;
            connection.hosted = Some(Arc::new(turn));
            connection.agent_step_limit = limit;
            connection.effort = effort;
            connection.initialized = true;
        }
        let response = serde_json::to_value(InitializeResult {
            protocol_version: 1,
            agent_capabilities: serde_json::Map::new(),
            metadata: InitializeMetadata {
                libtrogonai: HostedCapabilities {
                    hosted: HostedVersion {
                        version: 1,
                        features: &[
                            "structuredHistory",
                            "exportHistory",
                            "trackCorrections",
                            "reconcileTools",
                            "resultPictures",
                            "callUsage",
                            "jsonResponses",
                            "responseScope",
                        ],
                        max_tool_result_bytes: result_limit.max_bytes,
                    },
                },
            },
        })
        .map_err(|error| SessionBackendError::Write(error.to_string()))?;
        write_response(state, msg, &response)
    }
}

/// An approval covers one outbound POST. Losing a response cannot authorize a replay.
#[derive(Clone)]
pub struct HostedTransport<T> {
    inner: T,
    clock: Arc<dyn trogonai_harness_host::Clock>,
    requests: Arc<Requests>,
}

#[derive(Default)]
pub(crate) struct Requests {
    json_responses: std::sync::atomic::AtomicBool,
    response_scope: std::sync::OnceLock<String>,
    pub(crate) continuation: continuation::Continuation,
    result_pictures: std::sync::OnceLock<pictures::ResultPictures>,
    approved: std::sync::atomic::AtomicBool,
    failure: Mutex<Option<ProviderFailure>>,
}

impl Requests {
    pub(crate) fn admit(&self) -> bool {
        self.failure().is_none() && !self.approved.swap(true, std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn failure(&self) -> Option<ProviderFailure> {
        self.failure
            .lock()
            .map_or(Some(ProviderFailure::OutcomeUnknown), |value| *value)
    }
}

#[async_trait::async_trait]
impl<T: HttpTransport> HttpTransport for HostedTransport<T> {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.send_with_completion(request, ResponseCompletion::default()).await
    }

    async fn send_with_completion(
        &self,
        mut request: HttpRequest,
        completion: ResponseCompletion,
    ) -> Result<HttpResponse, HttpError> {
        if !self.requests.approved.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(HttpError::InvalidRequest(
                "model call was not approved by the host".into(),
            ));
        }
        let response = match pictures::apply(&mut request, self.requests.result_pictures.get().copied()) {
            Ok(()) if self.requests.json_responses.load(std::sync::atomic::Ordering::SeqCst) => {
                match self.requests.continuation.prepare(
                    &mut request,
                    self.requests.response_scope.get(),
                    self.clock.now(),
                ) {
                    Ok(candidate) => {
                        responses::send(&self.inner, request, completion, |envelope| {
                            self.requests.continuation.observe(candidate, envelope)
                        })
                        .await
                    }
                    Err(error) => Err(error),
                }
            }
            Ok(()) => self.inner.send_with_completion(request, completion).await,
            Err(error) => Err(error),
        };
        let failure = match &response {
            Ok(response) if response.is_success() => None,
            Ok(response) => Some(match response.status {
                400 | 422 => ProviderFailure::InvalidRequest,
                408 | 504 => ProviderFailure::Timeout,
                429 => ProviderFailure::RateLimited,
                _ => ProviderFailure::HttpError,
            }),
            Err(HttpError::Timeout | HttpError::StreamStalled) => Some(ProviderFailure::Timeout),
            Err(HttpError::Transport {
                possibly_delivered: false,
                ..
            }) => Some(ProviderFailure::ConnectionFailed),
            Err(HttpError::Transport {
                possibly_delivered: true,
                ..
            }) => Some(ProviderFailure::OutcomeUnknown),
            Err(HttpError::InvalidRequest(_)) => Some(ProviderFailure::InvalidRequest),
            Err(HttpError::Cancelled) => None,
        };
        if let Ok(mut recorded) = self.requests.failure.lock() {
            *recorded = failure;
        }
        response
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Options {
    version: u8,
    max_steps: NonZeroUsize,
    #[serde(default)]
    history: Vec<HistoryMessage>,
    #[serde(default)]
    export_history: bool,
    #[serde(default)]
    reconcile_tools: bool,
    #[serde(default)]
    track_corrections: bool,
    #[serde(default)]
    call_usage: bool,
    #[serde(default)]
    json_responses: bool,
    response_scope: Option<String>,
    result_pictures: Option<pictures::ResultPictures>,
    max_tool_result_bytes: Option<usize>,
    #[serde(default)]
    effort: ReasoningEffort,
}

// Keep headroom for JSON escaping and inline media within the 8 MiB ACP frame.
const MAX_HOSTED_RESULT_BYTES: usize = 512 * 1024;

pub(crate) struct HostedTurn {
    pub requests: Arc<Requests>,
    pub history: Vec<Message>,
    pub batch: Arc<Mutex<Vec<ToolCall>>>,
    pub approvals: Mutex<std::collections::HashMap<trogonai_harness_types::ToolCallId, ToolCall>>,
    pub corrections: Arc<Mutex<Vec<String>>>,
    pub(crate) exclusive_tools: HashSet<ToolName>,
    pub(crate) tool_state: Option<Arc<tool_state::ToolState>>,
    pub(crate) terminal_result: Mutex<Option<Message>>,
    pub(crate) record: record::TurnRecord,
    result_limit: OutputLimit,
    json_responses: bool,
    response_scope: Option<String>,
    result_pictures: Option<pictures::ResultPictures>,
    pub completed: std::sync::atomic::AtomicBool,
    started: std::sync::atomic::AtomicBool,
}

impl HostedTurn {
    pub(crate) fn approve_storage(&self, value: Option<Value>) -> Option<()> {
        if value.is_some() && self.response_scope.is_none() {
            return None;
        }
        self.requests.continuation.approve(value)
    }

    pub(crate) fn tool_restriction(&self, name: &ToolName) -> Option<&'static str> {
        if self.tool_state.as_ref().is_some_and(|state| state.blocked()) {
            return Some("Tool outcome requires reconciliation.");
        }
        if self.completed.load(std::sync::atomic::Ordering::SeqCst) {
            return Some("The turn has ended.");
        }
        if !self.corrections.lock().is_ok_and(|queued| queued.is_empty()) {
            return Some("New user input superseded this request.");
        }
        if self.exclusive_tools.contains(name) && !self.batch.lock().is_ok_and(|calls| calls.len() == 1) {
            return Some("This tool must be the only call in a model response.");
        }
        None
    }

    pub(crate) fn parse(
        request: &InitializeRequest,
        params: Option<&Value>,
        requests: Arc<Requests>,
    ) -> Result<(Self, MaxAgentSteps, ReasoningEffort), ()> {
        let params = params.ok_or(())?;
        let capabilities = &params["clientCapabilities"]["_meta"]["libtrogonai"];
        if !capabilities["hosted"].is_object()
            || request.protocol_version != ProtocolVersion::V1
            || params["protocolVersion"] != 1
            || !capabilities["instructions"].is_string()
            || request.host_instructions.contains('\0')
        {
            return Err(());
        }
        let manifest = request.host_tools_manifest.as_ref().ok_or(())?;
        let tools = HostToolRuntime::parse_manifest(manifest).map_err(|_| ())?;
        let options: Options = serde_json::from_value(capabilities["hosted"].clone()).map_err(|_| ())?;
        if options
            .response_scope
            .as_ref()
            .is_some_and(|scope| !options.json_responses || scope.trim().is_empty() || scope.len() > 256)
        {
            return Err(());
        }
        if options.version != 1 {
            return Err(());
        }
        let mut exclusive_tools = HashSet::new();
        for (entry, definition) in manifest.as_array().ok_or(())?.iter().zip(tools) {
            if let Some(exclusive) = entry.get("exclusive")
                && exclusive.as_bool().ok_or(())?
            {
                exclusive_tools.insert(definition.spec.name);
            }
        }
        let history = history::decode(options.history)?;
        let result_limit = OutputLimit::resolved(options.max_tool_result_bytes);
        if !(OutputLimit::MIN_CONFIGURED_BYTES..=MAX_HOSTED_RESULT_BYTES).contains(&result_limit.max_bytes) {
            return Err(());
        }
        Ok((
            Self {
                requests,
                history,
                exclusive_tools,
                result_limit,
                json_responses: options.json_responses,
                response_scope: options.response_scope,
                result_pictures: options.result_pictures,
                tool_state: options
                    .reconcile_tools
                    .then(|| Arc::new(tool_state::ToolState::default())),
                terminal_result: Mutex::default(),
                record: record::TurnRecord::new(options.export_history, options.track_corrections, options.call_usage),
                batch: Arc::default(),
                approvals: Mutex::default(),
                corrections: Arc::default(),
                completed: false.into(),
                started: false.into(),
            },
            MaxAgentSteps::UpTo(options.max_steps),
            options.effort,
        ))
    }
}

pub(crate) fn targets_active<T>(state: &ServerState<T>, params: Option<&Value>) -> bool {
    state
        .active_session_id()
        .is_some_and(|id| params.and_then(|params| params["sessionId"].as_str()) == Some(id))
}

pub(crate) fn admit_request<T>(
    state: &ServerState<T>,
    method: AcpMethod,
    params: Option<&Value>,
) -> Result<(), &'static str> {
    let invalid = "hosted ACP accepts one fresh session and one literal text prompt";
    let value = params.ok_or(invalid)?;
    let object = value.as_object().ok_or(invalid)?;
    match method {
        AcpMethod::SessionNew
            if state.active_session.is_none()
                && object.keys().all(|key| matches!(key.as_str(), "cwd" | "mcpServers"))
                && value["cwd"] == "/"
                && value["mcpServers"].as_array().is_some_and(Vec::is_empty) =>
        {
            Ok(())
        }
        AcpMethod::SessionPrompt
            if targets_active(state, params)
                && object.keys().all(|key| matches!(key.as_str(), "sessionId" | "prompt"))
                && value["prompt"].as_array().is_some_and(|blocks| {
                    blocks.len() == 1
                        && blocks[0]["type"] == "text"
                        && blocks[0]["text"].as_str().is_some_and(|text| !text.trim().is_empty())
                }) =>
        {
            let connection = state.connection.borrow();
            let hosted = connection.hosted.as_ref().ok_or(invalid)?;
            if hosted.started.swap(true, std::sync::atomic::Ordering::Relaxed) {
                Err(invalid)
            } else {
                Ok(())
            }
        }
        AcpMethod::SessionCancel if targets_active(state, params) => Ok(()),
        AcpMethod::RequestCancel => Ok(()),
        _ => Err(invalid),
    }
}
