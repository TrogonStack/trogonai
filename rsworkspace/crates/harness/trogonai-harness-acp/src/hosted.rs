//! One client-owned turn over ACP. Only the launcher chooses the model endpoint.
//! A connection cannot change its tools, resume another session or run another prompt.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        constant_outside_constants_module,
        reason = "This compatibility bound belongs to the hosted route module."
    )
)]

mod constants;
mod continuation;
mod failure;
pub(crate) mod history;
mod pictures;
mod policy;
pub use policy::{
    COMPACTION_SUMMARY_PREFIX, ExchangeInfo, FitDecision, FitInput, FitPlan, HostedPolicy, MAX_EXCERPT_EXCHANGES,
    MAX_EXCHANGE_EXCERPT_BYTES, MAX_EXCHANGE_TOOL_NAMES, MAX_POLICY_EXCHANGES, MAX_POLICY_SUMMARY_BYTES,
    MAX_POLICY_SUMMARY_TOKENS, OverflowDecision, OverflowInput, PolicyCapabilities, RecoveryAdvice, SummaryAction,
    clamp_exchanges, is_valid_summary_text, sanitize_excerpt,
};
pub(crate) mod preflight;
mod record;
pub(crate) use record::bound_response;
mod responses;
pub(crate) mod tool_state;

use constants::MAX_HOSTED_RESULT_BYTES;
use history::HistoryMessage;
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogonai_harness_config::{MaxAgentSteps, Registry};
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::{HostToolConcurrency, ProviderError};
use trogonai_harness_tooling::host_tool_runtime::HostToolRuntime;
use trogonai_harness_types::{
    Credential, CredentialSource, Message, ModelId, ProviderId, ProviderSelection, ReasoningEffort, ToolCall, ToolName,
};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::jsonrpc;
use crate::jsonrpc::ProviderFailure;
use crate::native_sessions::{invalid_params, write_response};
use crate::prompt::operation::{PromptOperation, prompt_operation};
use crate::resolved_credential::ResolvedCredential;
use crate::server::ServerState;
use crate::session_backend::SessionBackendError;
use crate::wasm_sessions::{VolatileStore, WasmSessionBackend};
use crate::wire::{AcpMethod, InitializeRequest, ProtocolVersion};
use trogonai_harness_agent::context_contract::{EmptyContextProvider, Registry as ContextRegistry};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::provider_stream_failure::{ProviderStreamFailureKind, is_context_overflow_failure};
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

pub(crate) struct HostedConnection {
    pub route: HostedRoute,
    pub backend: Rc<WasmSessionBackend<VolatileStore>>,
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
        let responses = matches!(
            definition.protocol,
            trogonai_harness_config::Protocol::OpenaiResponses { .. }
        );
        let provider = ProviderId::parse(&definition.id)
            .filter(|id| matches!(id, ProviderId::Configured(_)))
            .and_then(|id| id.bind(&registry).ok())
            .ok_or("invalid hosted provider")?;
        Ok(Self {
            registry,
            provider,
            requests: Arc::new(Requests {
                responses_route: responses.then(|| ProviderSelection {
                    provider,
                    model: model.clone(),
                }),
                ..Requests::default()
            }),
            model,
            credential,
        })
    }

    /// Selects an advisor before accepting any client input.
    #[must_use]
    pub fn with_policy(mut self, policy: Arc<dyn HostedPolicy>) -> Self {
        self.requests = Arc::new(Requests {
            policy: Some(policy),
            responses_route: self.requests.responses_route.clone(),
            ..Requests::default()
        });
        self
    }

    /// Constructs the server with an empty context provider, host tools only and
    /// one HTTP request per approval. Supply an isolated host with no profile and a
    /// dedicated transport. The hosted connection owns its one volatile session
    /// independently of the backend passed to the server loop.
    /// Pass [`NoSessionBackend`](crate::session_backend::NoSessionBackend) to [`ServerState::serve_async`].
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
        state.hosted_route = Some(HostedConnection {
            route: self,
            backend: Rc::new(WasmSessionBackend::new(VolatileStore::default())),
        });
        state
    }

    pub(crate) fn initialize<T>(
        &self,
        state: &ServerState<T>,
        msg: &jsonrpc::Message,
        request: InitializeRequest,
        app_version: &str,
    ) -> Result<(), SessionBackendError> {
        let Ok((turn, limit, effort)) = HostedTurn::parse(&request, msg.params.as_ref(), self.requests.clone()) else {
            return invalid_params(
                state,
                msg,
                msg.params
                    .as_ref()
                    .and_then(|params| preflight::check(params).err())
                    .unwrap_or("expected hosted extension version 1 with instructions, tools and valid turn settings"),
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
            connection.protocol_version = request.protocol_version;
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
        let metadata = InitializeMetadata {
            libtrogonai: HostedCapabilities {
                hosted: HostedVersion {
                    version: 1,
                    features: &[
                        "structuredHistory",
                        "autoFitContext",
                        "exportHistory",
                        "trackCorrections",
                        "reconcileTools",
                        "boundedReads",
                        "resultPictures",
                        "callUsage",
                        "jsonResponses",
                        "responsePhases",
                        "responseScope",
                    ],
                    max_tool_result_bytes: result_limit.max_bytes,
                },
            },
        };
        let response = match request.protocol_version {
            ProtocolVersion::V1 => serde_json::to_value(InitializeResult {
                protocol_version: 1,
                agent_capabilities: serde_json::Map::new(),
                metadata,
            }),
            ProtocolVersion::V2 => crate::wire::v2::hosted_initialize_response(app_version, &metadata),
        }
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
    pub(crate) policy: Option<Arc<dyn HostedPolicy>>,
    responses_route: Option<ProviderSelection>,
    json_responses: std::sync::atomic::AtomicBool,
    response_scope: std::sync::OnceLock<String>,
    pub(crate) continuation: continuation::Continuation,
    result_pictures: std::sync::OnceLock<pictures::ResultPictures>,
    approved: std::sync::atomic::AtomicBool,
    failure: Mutex<Option<RequestFailure>>,
}

#[derive(Clone, Copy)]
enum RequestFailure {
    Http { status: u16, reason: ProviderFailure },
    Other(ProviderFailure),
}

impl RequestFailure {
    fn report(self) -> ProviderFailure {
        match self {
            Self::Http { reason, .. } | Self::Other(reason) => reason,
        }
    }
}

impl Requests {
    pub(crate) fn admit(&self) -> bool {
        self.failure().is_none() && !self.approved.swap(true, std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn failure(&self) -> Option<ProviderFailure> {
        self.failure
            .lock()
            .map_or(Some(ProviderFailure::OutcomeUnknown), |value| {
                value.map(RequestFailure::report)
            })
    }

    pub(crate) fn confirmed_opening_overflow_status(&self, error: &ProviderError) -> Option<u16> {
        let failure = self.failure.lock().ok()?;
        let Some(RequestFailure::Http {
            status: status @ (400 | 413 | 422),
            ..
        }) = *failure
        else {
            return None;
        };
        let overflow = match error {
            ProviderError::Upstream { status: 413, .. } => true,
            ProviderError::BadRequest(detail) => {
                is_context_overflow_failure(ProviderStreamFailureKind::InvalidRequest, Some(detail))
            }
            _ => false,
        };
        overflow.then_some(status)
    }

    pub(crate) fn clear_opening_overflow(&self, expected_status: u16) -> bool {
        let Ok(mut failure) = self.failure.lock() else {
            return false;
        };
        if matches!(
            *failure,
            Some(RequestFailure::Http { status, .. }) if status == expected_status
        ) {
            *failure = None;
            true
        } else {
            false
        }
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
        let mut reported = None;
        let mut response = match pictures::apply(&mut request, self.requests.result_pictures.get().copied()) {
            Ok(()) if self.requests.json_responses.load(std::sync::atomic::Ordering::SeqCst) => {
                match self.requests.continuation.prepare(
                    &mut request,
                    self.requests.response_scope.get(),
                    self.clock.now(),
                ) {
                    Ok(candidate) => {
                        responses::send(&self.inner, request, completion, |outcome| match outcome {
                            Ok(envelope) => self.requests.continuation.observe(candidate, envelope),
                            Err(failure) => reported = Some(failure),
                        })
                        .await
                    }
                    Err(error) => Err(error),
                }
            }
            Ok(()) => self.inner.send_with_completion(request, completion).await,
            Err(error) => Err(error),
        };
        let failure = match &mut response {
            Ok(response) if response.is_success() => reported.map(RequestFailure::Other),
            Ok(response) => Some(RequestFailure::Http {
                status: response.status,
                reason: failure::refusal(response, &self.requests),
            }),
            Err(error) => Some(RequestFailure::Other(match error {
                HttpError::Timeout | HttpError::StreamStalled => ProviderFailure::Timeout,
                HttpError::Transport {
                    possibly_delivered: false,
                    ..
                } => ProviderFailure::ConnectionFailed,
                HttpError::Transport {
                    possibly_delivered: true,
                    ..
                } => ProviderFailure::OutcomeUnknown,
                HttpError::InvalidRequest(_) => ProviderFailure::InvalidRequest,
                HttpError::Cancelled => return response,
            })),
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
    auto_fit_context: bool,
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

pub(crate) struct HostedTurn {
    pub requests: Arc<Requests>,
    pub history: Vec<Message>,
    pub(crate) auto_fit_context: bool,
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
    pub(crate) model_call_refused: std::sync::atomic::AtomicBool,
    protocol_version: ProtocolVersion,
    started: OnceLock<Option<PromptOperation>>,
    pub(crate) accepted_message_id: OnceLock<String>,
    pub(crate) terminal_metadata: Mutex<Option<Value>>,
}

impl HostedTurn {
    pub(crate) fn mark_started(&self, operation: Option<PromptOperation>) {
        let _ = self.started.set(operation);
    }

    pub(crate) fn approve_storage(&self, value: Option<Value>) -> Option<()> {
        if value.is_some() && self.response_scope.is_none() {
            return None;
        }
        self.requests.continuation.approve(value)
    }

    pub(crate) fn tool_restriction(&self, name: &ToolName) -> Option<&'static str> {
        if self.model_call_refused.load(std::sync::atomic::Ordering::SeqCst) {
            return Some("The host did not approve this model call.");
        }
        if self.tool_state.as_ref().is_some_and(|state| state.restricted(name)) {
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
        let capabilities = preflight::capabilities(params);
        if !capabilities["hosted"].is_object()
            || !capabilities["instructions"].is_string()
            || request.host_instructions.contains('\0')
        {
            return Err(());
        }
        let manifest = request.host_tools_manifest.as_ref().ok_or(())?;
        let tools = HostToolRuntime::parse_hosted_manifest(manifest).map_err(|_| ())?;
        let bounded_reads = tools
            .iter()
            .any(|tool| matches!(tool.execution_policy.concurrency(), HostToolConcurrency::BoundedRead(_)));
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
        for (entry, definition) in manifest.as_array().ok_or(())?.iter().zip(&tools) {
            if let Some(exclusive) = entry.get("exclusive")
                && exclusive.as_bool().ok_or(())?
            {
                exclusive_tools.insert(definition.spec.name.clone());
            }
        }
        let history = history::decode(options.history, requests.responses_route.as_ref())?;
        let result_limit = OutputLimit::resolved(options.max_tool_result_bytes);
        if !(OutputLimit::MIN_CONFIGURED_BYTES..=MAX_HOSTED_RESULT_BYTES).contains(&result_limit.max_bytes) {
            return Err(());
        }
        Ok((
            Self {
                history,
                auto_fit_context: options.auto_fit_context,
                exclusive_tools,
                result_limit,
                json_responses: options.json_responses,
                response_scope: options.response_scope,
                result_pictures: options.result_pictures,
                tool_state: (options.reconcile_tools
                    || bounded_reads
                    || request.protocol_version == ProtocolVersion::V2)
                    .then(|| Arc::new(tool_state::ToolState::new(&tools))),
                terminal_result: Mutex::default(),
                record: record::TurnRecord::new(
                    options.export_history,
                    options.track_corrections,
                    options.call_usage,
                    requests.responses_route.clone(),
                ),
                requests,
                batch: Arc::default(),
                approvals: Mutex::default(),
                corrections: Arc::default(),
                completed: false.into(),
                model_call_refused: false.into(),
                protocol_version: request.protocol_version,
                started: OnceLock::new(),
                accepted_message_id: OnceLock::new(),
                terminal_metadata: Mutex::default(),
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

/// A keyed retry returns the original acceptance without entering the dispatch queue.
pub(crate) fn admit_request<T>(
    state: &ServerState<T>,
    method: AcpMethod,
    params: Option<&Value>,
) -> Result<Option<String>, &'static str> {
    let invalid = "hosted ACP accepts one fresh session and one literal text prompt";
    let connection = state.connection.borrow();
    let hosted = connection.hosted.as_ref().ok_or(invalid)?;
    let version_two = hosted.protocol_version == ProtocolVersion::V2;
    if version_two && method == AcpMethod::SessionList && params.is_none() {
        return Ok(None);
    }
    let saved = state
        .hosted_route
        .as_ref()
        .and_then(|scope| scope.backend.store().session_id());
    let value = params.ok_or(invalid)?;
    let object = value.as_object().ok_or(invalid)?;
    let only = |allowed: &[&str]| object.keys().all(|key| allowed.contains(&key.as_str()));
    let own_session = saved.as_ref().is_some_and(|id| value["sessionId"] == id.as_str());
    let root = value["cwd"] == "/";
    let no_servers = value["mcpServers"].as_array().is_some_and(Vec::is_empty)
        || (version_two && !object.contains_key("mcpServers"));
    match method {
        AcpMethod::SessionNew
            if saved.is_none()
                && state.active_session.is_none()
                && only(&["cwd", "mcpServers"])
                && root
                && no_servers => {}
        AcpMethod::SessionList
            if version_two
                && only(&["cwd", "cursor"])
                && (root || value["cwd"].is_null())
                && value["cursor"].is_null() => {}
        AcpMethod::SessionResume
            if version_two
                && own_session
                && state.active_prompt.is_none()
                && only(&["sessionId", "cwd", "mcpServers", "replayFrom"])
                && (root || !object.contains_key("cwd"))
                && no_servers => {}
        AcpMethod::SessionClose if version_two && only(&["sessionId"]) && targets_active(state, params) => {}
        AcpMethod::SessionStatus if version_two && only(&["sessionId"]) && own_session => {}
        AcpMethod::SessionPrompt
            if targets_active(state, params)
                && object.keys().all(|key| {
                    matches!(key.as_str(), "sessionId" | "prompt") || (version_two && key == "idempotencyKey")
                })
                && value["prompt"].as_array().is_some_and(|blocks| {
                    blocks.len() == 1 && blocks[0]["type"] == "text" && blocks[0]["text"].is_string()
                }) =>
        {
            let Some(started) = hosted.started.get() else {
                return Ok(None);
            };
            let session = state.active_session.as_ref().ok_or(invalid)?;
            let settings = session.settings();
            let operation = prompt_operation(
                hosted.protocol_version,
                params,
                &settings.mode,
                settings.permission_mode,
            )?;
            if operation.is_none() || &operation != started {
                return Err(invalid);
            }
            return hosted.accepted_message_id.get().cloned().map(Some).ok_or(invalid);
        }
        AcpMethod::SessionCancel if targets_active(state, params) => {}
        AcpMethod::RequestCancel => {}
        _ => return Err(invalid),
    }
    Ok(None)
}

#[cfg(test)]
mod v2_tests;

#[cfg(test)]
mod context_tests;
