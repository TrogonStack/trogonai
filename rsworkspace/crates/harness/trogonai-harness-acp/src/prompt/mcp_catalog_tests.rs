use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use trogonai_harness_config::context_limits::{Limit, LimitOverride, Limits, Name as LimitName};
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_host::Command;
use trogonai_harness_host::memory::{OfflineTransport, ScriptedChild};
use trogonai_harness_mcp::contract::{McpTransport, ServerConfig};
use trogonai_harness_mcp::features::tools;
use trogonai_harness_mcp::protocol_negotiation::Protocol;
use trogonai_harness_mcp::server_runtime::catalog::ServerState;
use trogonai_harness_mcp::server_runtime::catalog_store::store_protocol_tools;
use trogonai_harness_mcp::server_runtime::digest::auth_identity_for_headers;
use trogonai_harness_mcp::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use trogonai_harness_mcp::server_runtime::runtime::McpRuntime;
use trogonai_harness_mcp::server_runtime::server::{McpServer, ServerTransport};
use trogonai_harness_mcp::stdio_dispatcher::Dispatcher;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName};

use crate::fixture::{Collected, active_session, launch_config, server_host};
use crate::jsonrpc::{Message, RequestId};
use crate::prompt::handle_prompt::AcpPromptHandler;
use crate::prompt_seam::{PromptHandler, PromptHandles, PromptRequest, TerminalOutcome};
use crate::server::ServerState as AcpServer;
use crate::session_mcp::LiveMcp;
use crate::wire::StopReason;
use trogonai_harness_host::ScriptRequest;
use trogonai_harness_host::ToolRequest;
use trogonai_harness_host::memory::{ScriptedAction, ScriptedSandbox};
use trogonai_harness_mcp::feature_cache::Freshness;
use trogonai_harness_mcp::legacy_url_registry::{RegisterError, RuntimeStatus, SourceCheck, SourceIdentity};
use trogonai_harness_mcp::runtime::InputResponder;
use trogonai_harness_mcp::runtime::{Access, CallOptions, ElicitationRuntime};
use trogonai_harness_mcp::server_runtime::legacy_elicitation::LegacyElicitationHost;
use trogonai_harness_mcp::stdio_dispatcher::{DispatcherSeams, Routes};
use trogonai_harness_mcp::tool_subscription::{FeatureInvalidation, SubscriptionState, Transport};

pub(crate) const ECHO: &str = "mcp_wire_echo_0";

#[derive(Default)]
struct ScriptedModel {
    calls: Mutex<VecDeque<Vec<ToolCall>>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl ScriptedModel {
    fn new(calls: impl IntoIterator<Item = ToolCall>) -> Arc<Self> {
        Self::batches(calls.into_iter().map(|call| vec![call]))
    }

    fn batches(calls: impl IntoIterator<Item = Vec<ToolCall>>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(calls.into_iter().chain([Vec::new()]).collect()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn enqueue(&self, calls: impl IntoIterator<Item = ToolCall>) {
        self.calls
            .lock()
            .unwrap()
            .extend(calls.into_iter().map(|call| vec![call]).chain([Vec::new()]));
    }

    fn requests(&self) -> Vec<ProviderRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl StreamProvider for ScriptedModel {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let calls = self.calls.lock().unwrap().pop_front().unwrap_or_default();
        let mut events = Vec::new();
        for call in &calls {
            events.push(Ok(StreamEvent::ToolCallStarted {
                id: call.id.clone(),
                name: call.name.clone(),
            }));
            events.push(Ok(StreamEvent::ToolArguments {
                id: call.id.clone(),
                chunk: call.arguments_json.clone(),
            }));
        }
        if calls.is_empty() {
            events.push(Ok(StreamEvent::Content("echo verified".to_owned())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            finish_reason: Some(if calls.is_empty() {
                FinishReason::Stop
            } else {
                FinishReason::ToolCalls
            }),
            content: calls.is_empty().then(|| "echo verified".to_owned()),
            tool_calls: calls,
            ..ProviderCompletion::default()
        }))));
        Ok(Box::pin(stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new(name).unwrap(),
        arguments.to_string(),
    )
}

fn discovery_calls() -> Vec<ToolCall> {
    vec![
        call(
            "find",
            "capability_search",
            json!({"query":"wire echo", "server":"wire"}),
        ),
        call("select", "mcp_select_tool", json!({"name":ECHO})),
        call("echo", ECHO, json!({})),
    ]
}

fn runtime(child: &ScriptedChild) -> McpRuntime {
    runtime_protocol(child, Protocol::Modern)
}

fn runtime_protocol(child: &ScriptedChild, protocol: Protocol) -> McpRuntime {
    runtime_attached(child, protocol)
}

fn runtime_attached(child: &dyn trogonai_harness_host::ProcessAttach, protocol: Protocol) -> McpRuntime {
    runtime_over(McpTransport::Stdio, Some(child), protocol)
}

fn runtime_over(
    transport: McpTransport,
    child: Option<&dyn trogonai_harness_host::ProcessAttach>,
    protocol: Protocol,
) -> McpRuntime {
    let mut server = McpServer::configured(ServerConfig {
        name: "wire".to_owned(),
        transport,
        url: child.is_none().then(|| "https://example.test/mcp".to_owned()),
        ..ServerConfig::default()
    });
    server.stdio_protocol = protocol;
    server.connection.negotiated_protocol_version = match protocol {
        Protocol::Modern => "2026-07-28",
        Protocol::Legacy | Protocol::Unselected => "2025-11-25",
    }
    .to_owned();
    server.state = ServerState::Ready;
    server.next_generation = 2;
    if let Some(child) = child {
        server.connection.transport = ServerTransport::Stdio(Box::new(
            block_on(Dispatcher::start(child, Command::new("fixture"), 1, 65_536)).unwrap(),
        ));
    }
    let tracer = trogonai_harness_host::Tracer::disabled();
    store_protocol_tools(
        &mut server,
        &ToolPublication {
            server_name: "wire",
            server_instructions: None,
            transport,
            protocol,
            reserved: &NoReservedToolNames,
            tracer: &tracer,
        },
        &tools::Catalog {
            tools: vec![tools::Tool {
                name: "echo_0".to_owned(),
                description: "Read-only wire echo".to_owned(),
                input_schema_json: json!({"type":"object","properties":{},"additionalProperties":false}).to_string(),
                ..tools::Tool::default()
            }],
            cache_scope: tools::CacheScope::Public,
            fetched_at_ms: 0,
            expires_at_ms: 60_000,
        },
        &mut HashSet::new(),
        auth_identity_for_headers(&[]),
    )
    .unwrap();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities { form: true, url: true });
    runtime.servers.push(server);
    runtime
}

type FixtureOutput = futures_channel::mpsc::UnboundedReceiver<Result<Vec<u8>, trogonai_harness_host::ProcessError>>;

struct ControlledChild {
    record: ScriptedChild,
    sender: futures_channel::mpsc::UnboundedSender<Result<Vec<u8>, trogonai_harness_host::ProcessError>>,
    output: Mutex<Option<FixtureOutput>>,
}

impl ControlledChild {
    fn new() -> Self {
        let (sender, output) = futures_channel::mpsc::unbounded();
        Self {
            record: ScriptedChild::new(),
            sender,
            output: Mutex::new(Some(output)),
        }
    }

    fn emit(&self, frame: Value) {
        self.sender
            .unbounded_send(Ok(format!("{frame}\n").into_bytes()))
            .unwrap();
    }
}

#[async_trait]
impl trogonai_harness_host::ProcessAttach for ControlledChild {
    async fn attach(
        &self,
        command: Command,
    ) -> Result<trogonai_harness_host::Attached, trogonai_harness_host::ProcessError> {
        let output = self
            .output
            .lock()
            .unwrap()
            .take()
            .expect("one actual fixture connection");
        let mut attached = trogonai_harness_host::ProcessAttach::attach(&self.record, command).await?;
        attached.output = Box::pin(output.map(|frame| frame.map(Into::into)));
        Ok(attached)
    }
}

fn setup(
    provider: Arc<ScriptedModel>,
    native_tools: bool,
    manifest: Option<Value>,
) -> (Collected, ScriptedChild, PromptHandles<OfflineTransport>) {
    setup_registry(provider, native_tools, manifest, None)
}

fn setup_registry(
    provider: Arc<ScriptedModel>,
    native_tools: bool,
    manifest: Option<Value>,
    registry: Option<trogonai_harness_tooling::registry::Registry>,
) -> (Collected, ScriptedChild, PromptHandles<OfflineTransport>) {
    setup_with_host(provider, native_tools, manifest, registry, server_host())
}

fn setup_with_host(
    provider: Arc<ScriptedModel>,
    native_tools: bool,
    manifest: Option<Value>,
    registry: Option<trogonai_harness_tooling::registry::Registry>,
    mut host: crate::server::ServerHost,
) -> (Collected, ScriptedChild, PromptHandles<OfflineTransport>) {
    let sink = Collected::default();
    let mut cfg = launch_config()
        .with_stream_provider(provider)
        .with_allow_native_tools(native_tools);
    if let Some(registry) = registry {
        cfg = cfg.with_tool_registry(registry);
    }
    host.timer = Arc::new(YieldingTimer(host.timer.clone()));
    let mut state = AcpServer::new(cfg, Box::new(sink.clone()), host);
    let mut session = active_session();
    let root = trogonai_harness_session::root::SessionsRoot::over(
        trogonai_harness_host::private_state::PrivateStore::new(
            trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                trogonai_harness_host::Mode::PRIVATE_DIR,
            ),
        ),
        "/profile/sessions",
        trogonai_harness_session::log_markers::OpenMode::Writable,
    );
    let mut writable = block_on(
        root.start_conversation_session(
            trogonai_harness_session::DurableSessionState::new(
                session.session_id.clone(),
                trogonai_harness_session::WorkspaceRoot::new(
                    session.settings().workspace_root.as_path().to_str().unwrap(),
                )
                .unwrap(),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences {
                    provider: None,
                    service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                    model: session.settings().model.clone(),
                    effort: trogonai_harness_types::ReasoningEffort::Auto,
                    fast_mode: false,
                },
            ),
            &state.host.log_options,
            &state.host.session_host(),
        ),
    )
    .unwrap();
    block_on(
        trogonai_harness_session::start::attach_loaded_writable_child_capability(root.display_root(), &mut writable),
    )
    .expect("a tool result store");
    session.log = crate::active_session::SessionLog::writable(
        trogonai_harness_session::NativeWritableSession::from_conversation(writable),
    );
    {
        let mut settings = session.settings_mut();
        settings.permission_mode = trogonai_harness_contracts::PermissionMode::Ask;
        settings.permission_rules = PermissionRuleSet::new(vec![
            PermissionRule::new("*", "*", PermissionAction::Deny),
            PermissionRule::new("capability_search", "*", PermissionAction::Allow),
            PermissionRule::new("mcp_select_tool", "*", PermissionAction::Allow),
            PermissionRule::new(ECHO, "*", PermissionAction::Ask),
        ]);
    }
    let child = ScriptedChild::new().saying(
        b"{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"wire-call-confirmed\"}],\"isError\":false}}\n".to_vec(),
    );
    block_on(session.mcp.install(Some(LiveMcp::unwatched(runtime(&child)))));
    {
        let mut connection = state.connection.borrow_mut();
        connection.workspace_root = Some(session.settings().workspace_root.clone());
        connection.host_tools_manifest = manifest;
        connection.session_titles = false;
        // These tests reach their tools by search; offering them up front has a test of its own.
        connection.context_limits.apply_command_line(&[LimitOverride {
            name: LimitName::McpUpfrontSchemaBytes,
            limit: Limit::Bytes(0),
        }]);
    }
    state.active_session = Some(session);
    (sink, child, state.prompt_handles().unwrap())
}

struct YieldingTimer(Arc<dyn trogonai_harness_host::Timer>);

#[async_trait]
impl trogonai_harness_host::Timer for YieldingTimer {
    async fn sleep(&self, duration: std::time::Duration) {
        self.0.sleep(duration).await;
        let mut yielded = false;
        futures_util::future::poll_fn(move |cx| {
            if yielded {
                Poll::Ready(())
            } else {
                yielded = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await;
    }
}

fn eliciting_child(params: Value) -> ScriptedChild {
    let required = json!({"jsonrpc":"2.0","id":0,"result":{"resultType":"input_required","inputRequests":{"confirm":{"method":"elicitation/create","params":params}},"requestState":{"opaque":"same-call"}}});
    let completed = json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"wire-call-confirmed"}]}});
    ScriptedChild::new()
        .saying(format!("{required}\n").into_bytes())
        .saying(format!("{completed}\n").into_bytes())
}

#[test]
fn exported_acp_prompt_accepted_mcp_form_and_url_continue_only_the_announced_call() {
    for (params, answer) in [
        (
            json!({"message":"Confirm echo","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}},"required":["confirmed"]}}),
            json!({"action":"accept","content":{"confirmed":true}}),
        ),
        (
            json!({"mode":"url","message":"Consent to fixture link","url":"https://example.test/connect"}),
            json!({"action":"accept"}),
        ),
    ] {
        let provider = ScriptedModel::new(discovery_calls());
        let (sink, _, handles) = setup(provider, true, None);
        handles.connection.borrow_mut().client_elicitation =
            trogonai_harness_mcp::elicitation::Capabilities { form: true, url: true };
        let child = eliciting_child(params.clone());
        block_on(handles.session.mcp.install(Some(LiveMcp::unwatched(runtime(&child)))));
        let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
        poll_pending(turn.as_mut());
        approve(&handles, &permission_question(&sink));
        poll_pending(turn.as_mut());
        let question = frames(&sink)
            .into_iter()
            .find(|frame| frame["method"] == "elicitation/create")
            .expect("the actual tool question reaches the client");
        assert_eq!(question["params"]["sessionId"], handles.session.session_id.as_str());
        assert_eq!(question["params"]["toolCallId"], "echo");
        assert_eq!(tool_calls(&child).len(), 1, "no continuation before consent");
        let response = Message {
            id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
            result: Some(answer.clone()),
            ..Message::default()
        };
        assert!(handles.outbound.deliver_client_response(&response));
        assert_eq!(
            block_on(turn).unwrap(),
            TerminalOutcome::StopReason(StopReason::EndTurn)
        );
        let calls = tool_calls(&child);
        assert_eq!(calls.len(), 2, "accepted input must continue the same real MCP call");
        assert_eq!(calls[1]["params"]["name"], "echo_0");
        assert_eq!(calls[1]["params"]["arguments"], json!({}));
        assert_eq!(calls[1]["params"]["inputResponses"]["confirm"], answer);
        assert_eq!(calls[1]["params"]["requestState"], json!({"opaque":"same-call"}));
        assert!(
            !handles.outbound.deliver_client_response(&response),
            "one answer cannot be reused"
        );
        if params["mode"] == "url" {
            assert_eq!(
                frames(&sink)
                    .iter()
                    .filter(|frame| frame["method"] == "elicitation/complete"
                        && frame["params"]["elicitationId"] == question["params"]["elicitationId"])
                    .count(),
                1
            );
        }
    }
}

#[test]
fn exported_acp_prompt_legacy_server_form_uses_actual_client_consent() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, _, handles) = setup(provider, true, None);
    handles.connection.borrow_mut().client_elicitation =
        trogonai_harness_mcp::elicitation::Capabilities { form: true, url: false };
    let elicitation = json!({"jsonrpc":"2.0","id":40,"method":"elicitation/create","params":{"message":"Confirm exact echo","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}},"required":["confirmed"]}}});
    let completed = json!({"jsonrpc":"2.0","id":0,"result":{"content":[{"type":"text","text":"wire-call-confirmed"}]}});
    let child = ScriptedChild::new()
        .saying(format!("{elicitation}\n").into_bytes())
        .saying(format!("{completed}\n").into_bytes());
    block_on(
        handles
            .session
            .mcp
            .install(Some(LiveMcp::unwatched(runtime_protocol(&child, Protocol::Legacy)))),
    );
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    let pending = turn
        .as_mut()
        .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()));
    let question = frames(&sink)
        .into_iter()
        .find(|frame| frame["method"] == "elicitation/create")
        .expect("the actual legacy server form reaches the ACP client");
    assert!(pending.is_pending());
    assert_eq!(question["params"]["toolCallId"], "echo");
    assert_eq!(question["params"]["sessionId"], handles.session.session_id.as_str());
    let answer = json!({"action":"accept","content":{"confirmed":true}});
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(answer.clone()),
        ..Message::default()
    }));
    assert_eq!(
        block_on(turn).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );
    let replies: Vec<Value> = child
        .written()
        .iter()
        .filter_map(|bytes| serde_json::from_slice(bytes).ok())
        .filter(|frame: &Value| frame["id"] == 40)
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["result"], answer);
    assert_eq!(tool_calls(&child).len(), 1);
}

#[test]
fn exported_acp_prompt_explicit_selection_carries_the_actual_catalog_binding() {
    let provider = ScriptedModel::new([
        call("select", "mcp_select_tool", json!({"name":ECHO})),
        call("echo", ECHO, json!({})),
    ]);
    let (sink, child, handles) = setup(provider.clone(), true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let requests = provider.requests();
    assert!(
        requests[1]
            .selected_dynamic
            .iter()
            .any(|tool| tool.name.as_str() == ECHO && tool.mcp_binding.is_some()),
        "explicit selection must carry a real publication binding"
    );
    approve(&handles, &permission_question(&sink));
    assert_eq!(
        block_on(turn).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );
    assert_eq!(tool_calls(&child).len(), 1);
}

#[test]
fn exported_acp_prompt_legacy_url_never_opens_before_client_consent() {
    let provider = ScriptedModel::new(discovery_calls());
    let opener = Arc::new(trogonai_harness_host::memory::RecordingUrlOpener::new(
        trogonai_harness_host::LaunchOutcome::Opened,
    ));
    let mut host = server_host();
    host.platform =
        trogonai_harness_host::memory::memory_host_builder(trogonai_harness_host::memory::MemoryFileSystem::new())
            .with_urls(opener.clone())
            .build();
    let (sink, _, handles) = setup_with_host(provider, true, None, None, host);
    handles.connection.borrow_mut().client_elicitation =
        trogonai_harness_mcp::elicitation::Capabilities { form: false, url: true };
    let required = json!({"jsonrpc":"2.0","id":0,"error":{"code":-32042,"message":"URL elicitation required","data":{"elicitations":[{"mode":"url","message":"Authorize fixture","url":"https://example.test/connect","elicitationId":"legacy-url"}]}}});
    let completed = json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"unconsented retry"}]}});
    let child = ScriptedChild::new()
        .saying(format!("{required}\n").into_bytes())
        .saying(format!("{completed}\n").into_bytes());
    let mut live = runtime_protocol(&child, Protocol::Legacy);
    live.servers[0].connection.negotiated_protocol_version = "2025-11-25".to_owned();
    block_on(handles.session.mcp.install(Some(LiveMcp::unwatched(live))));
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    let pending = turn
        .as_mut()
        .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()));
    assert!(
        opener.asked().is_empty(),
        "no local browser is authorized by tool approval"
    );
    let question = frames(&sink)
        .into_iter()
        .find(|frame| frame["method"] == "elicitation/create")
        .expect("URL consent belongs to the actual ACP client");
    assert!(pending.is_pending());
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"action":"decline"})),
        ..Message::default()
    }));
    assert_eq!(
        block_on(turn).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );
    assert_eq!(tool_calls(&child).len(), 1);
    assert!(opener.asked().is_empty());
}

#[test]
fn exported_acp_prompt_accepted_legacy_url_requires_real_completion_before_retry() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, _, handles) = setup(provider, true, None);
    handles.connection.borrow_mut().client_elicitation =
        trogonai_harness_mcp::elicitation::Capabilities { form: false, url: true };
    let required = json!({"jsonrpc":"2.0","id":0,"error":{"code":-32042,"message":"URL elicitation required","data":{"elicitations":[{"mode":"url","message":"Authorize fixture","url":"https://example.test/connect","elicitationId":"legacy-url"}]}}});
    let completion =
        json!({"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"legacy-url"}});
    let completed = json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"wire-call-confirmed"}]}});
    let child = ScriptedChild::new()
        .saying(format!("{required}\n").into_bytes())
        .saying(format!("{completion}\n").into_bytes())
        .saying(format!("{completed}\n").into_bytes());
    block_on(
        handles
            .session
            .mcp
            .install(Some(LiveMcp::unwatched(runtime_protocol(&child, Protocol::Legacy)))),
    );
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    poll_pending(turn.as_mut());
    let question = frames(&sink)
        .into_iter()
        .find(|frame| frame["method"] == "elicitation/create")
        .unwrap();
    assert_eq!(tool_calls(&child).len(), 1);
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"action":"accept"})),
        ..Message::default()
    }));
    assert_eq!(
        block_on(turn).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );
    assert_eq!(
        tool_calls(&child).len(),
        2,
        "acceptance plus the actual server completion must retry the same call"
    );
    assert_eq!(
        frames(&sink)
            .iter()
            .filter(|frame| frame["method"] == "elicitation/complete"
                && frame["params"]["elicitationId"] == question["params"]["elicitationId"])
            .count(),
        1
    );
}

fn legacy_url_required() -> Value {
    json!({"jsonrpc":"2.0","id":0,"error":{"code":-32042,"message":"URL elicitation required","data":{"elicitations":[{"mode":"url","message":"Authorize fixture","url":"https://example.test/connect","elicitationId":"legacy-url"}]}}})
}

fn call_identity(
    handles: &PromptHandles<OfflineTransport>,
    open: &crate::session_mcp::OpenMcp<'_>,
) -> Rc<super::mcp_catalog::CallMcpIdentity> {
    Rc::new(super::mcp_catalog::CallMcpIdentity::new(
        handles.session.mcp.clone(),
        open.at,
        &open.watched,
        open.legacy_urls.shared(),
        Arc::clone(&open.retiring),
        &handles.host,
        Rc::new(crate::legacy_url::LegacyUrlSink::new(
            Rc::clone(&handles.legacy_urls),
            handles.writer.clone(),
        )),
    ))
}

#[test]
fn guarded_call_candidate_cleanup_preserves_unrelated_and_replacement_sources() {
    let (_, _, handles) = setup(ScriptedModel::default().into(), true, None);
    let mut guard = block_on(handles.session.mcp.lock());
    let mut open = guard.open().unwrap();
    let identity = call_identity(&handles, &open);
    let registry = open.legacy_urls.shared();
    let status = RuntimeStatus {
        discovering: false,
        retiring: false,
        legacy_url_generation: open.at.legacy_url_generation,
    };
    let source =
        trogonai_harness_mcp::server_runtime::legacy_completion_routing::completion_source(&open.watched[0].server, 1);
    let check = SourceCheck {
        status,
        server: Some(&open.watched[0].server),
        identity: SourceIdentity {
            source,
            runtime_generation: open.at.legacy_url_generation,
        },
    };
    registry
        .borrow_mut()
        .register_candidates(&check, None, &["unrelated"], 0, &handles.host.tracer)
        .unwrap();
    identity
        .register_completion_candidates(&source, open.at.legacy_url_generation, None, &["owned"])
        .unwrap();
    assert_eq!(
        identity.register_completion_candidates(&source, open.at.legacy_url_generation, None, &["owned"]),
        Err(RegisterError::DuplicateElicitationId)
    );
    let replacement = ScriptedChild::new();
    block_on(trogonai_harness_mcp::server_runtime::spawn::spawn_stdio_server(
        &mut open.watched[0].server,
        &replacement,
        &trogonai_harness_host::env::NoEnvironment,
        Command::new("fixture"),
    ))
    .unwrap();
    let source =
        trogonai_harness_mcp::server_runtime::legacy_completion_routing::completion_source(&open.watched[0].server, 2);
    let check = SourceCheck {
        status,
        server: Some(&open.watched[0].server),
        identity: SourceIdentity {
            source,
            runtime_generation: open.at.legacy_url_generation,
        },
    };
    registry
        .borrow_mut()
        .register_candidates(&check, None, &["owned"], 0, &handles.host.tracer)
        .unwrap();
    drop(identity);
    let candidates = registry.borrow();
    assert_eq!(candidates.candidates().len(), 3);
    for candidate in candidates.candidates() {
        assert_eq!(
            candidate.status,
            if candidate.elicitation_id == "owned" && candidate.client_generation == 1 {
                trogonai_harness_mcp::legacy_url_completion::CandidateStatus::Handled
            } else {
                trogonai_harness_mcp::legacy_url_completion::CandidateStatus::Issued
            }
        );
    }
    drop(candidates);
    assert_eq!(
        registry
            .borrow_mut()
            .register_candidates(&check, None, &["owned"], 0, &handles.host.tracer),
        Err(RegisterError::DuplicateElicitationId)
    );
}

struct DeclineUnexpectedUrl;

#[async_trait(?Send)]
impl trogonai_harness_tooling::mcp_tool_run::LegacyUrlToolAsk for DeclineUnexpectedUrl {
    async fn ask(
        &mut self,
        _: &trogonai_harness_mcp::legacy_url_interaction::Interaction<'_>,
    ) -> Result<
        trogonai_harness_mcp::elicitation::LegacyUrlRetryDecision,
        trogonai_harness_mcp::legacy_url_interaction::InteractionError,
    > {
        panic!("the fixture asks only an actual form");
    }
}

#[test]
fn guarded_actual_source_reconnect_during_callback_refuses_old_answer() {
    for change in ["reconnect", "failed", "catalog", "auth", "logout"] {
        let (sink, _, handles) = setup(ScriptedModel::default().into(), true, None);
        handles.connection.borrow_mut().client_elicitation =
            trogonai_harness_mcp::elicitation::Capabilities { form: true, url: false };
        let mut guard = block_on(handles.session.mcp.lock());
        let mut open = guard.open().unwrap();
        let identity = call_identity(&handles, &open);
        let witness = identity.input_identity_witness("wire").unwrap();
        let origin = trogonai_harness_mcp::call_result::InputOrigin {
            wire: trogonai_harness_mcp::elicitation::Wire::ModernMcp,
            server_name: "wire",
            operation: trogonai_harness_mcp::elicitation::Operation::ToolsCall("echo_0"),
            runtime_generation: witness.runtime_generation,
            connection_generation: witness.connection_generation,
            client_generation: witness.client_generation,
            catalog_generation: witness.catalog_generation,
            request_generation: 1,
            auth_generation: witness.auth_generation,
            deadline_ms: 20_000,
            lifecycle_cancel_flag: Some(open.retiring.as_ref()),
        };
        let context = Rc::new(RefCell::new(super::context::AcpContext::new(
            handles.clone(),
            super::context::CapturedTurnPolicy::captured_from(&request(&handles)),
        )));
        let responder = super::elicitation_responder::AcpElicitationResponder::for_client(
            context,
            ToolCallId::new("echo").unwrap(),
            Some(Arc::clone(&handles.session.cancel_flag)),
            Some(identity.clone()),
        )
        .unwrap();
        let required = trogonai_harness_mcp::call_result::InputRequired {
        input_requests_json: json!({"confirm":{"method":"elicitation/create","params":{"message":"Confirm original source","requestedSchema":{"type":"object","properties":{}}}}}).to_string(),
        ..trogonai_harness_mcp::call_result::InputRequired::default()
    };
        let mut response = Box::pin(responder.respond(&origin, &required));
        poll_pending(response.as_mut());
        let question = frames(&sink)
            .into_iter()
            .find(|frame| frame["method"] == "elicitation/create")
            .unwrap();
        let replacement = ScriptedChild::new();
        match change {
            "reconnect" => block_on(trogonai_harness_mcp::server_runtime::spawn::spawn_stdio_server(
                &mut open.watched[0].server,
                &replacement,
                &trogonai_harness_host::env::NoEnvironment,
                Command::new("fixture"),
            ))
            .unwrap(),
            "failed" => open.watched[0].server.fail("the actual source failed during consent"),
            "catalog" => open.watched[0].server.catalog_generation += 1,
            "auth" => open.watched[0].server.auth_generation += 1,
            "logout" => open.watched[0].server.auth_logout_in_progress = true,
            _ => unreachable!(),
        }
        let current = open.watched[0]
            .server
            .connection
            .transport
            .stdio()
            .unwrap()
            .connection_generation();
        identity.observe_source(&open.watched[0].server, current);
        assert_ne!(
            identity.input_identity_witness("wire"),
            Some(witness),
            "actual {change} must change or retire the callback witness"
        );
        assert!(handles.outbound.deliver_client_response(&Message {
            id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
            result: Some(json!({"action":"accept","content":{}})),
            ..Message::default()
        }));
        assert!(
            block_on(response).is_err(),
            "a suspended callback cannot accept the old connection's answer after actual reconnect"
        );
        assert!(replacement.written().is_empty());
        assert!(
            !frames(&sink)
                .iter()
                .any(|frame| frame["method"] == "elicitation/complete")
        );
    }
}

#[test]
fn public_tool_runner_unsent_reopen_updates_actual_acp_elicitation_source() {
    let (sink, _, handles) = setup(ScriptedModel::default().into(), true, None);
    handles.connection.borrow_mut().client_elicitation =
        trogonai_harness_mcp::elicitation::Capabilities { form: true, url: false };
    let first = ScriptedChild::new();
    let mut live = runtime(&first);
    live.servers[0].config.command = Some("fixture".to_owned());
    block_on(handles.session.mcp.install(Some(LiveMcp::unwatched(live))));
    let mut guard = block_on(handles.session.mcp.lock());
    let mut open = guard.open().unwrap();
    assert!(
        block_on(open.watched[0].server.connection.transport.stdio_mut().unwrap().pump(
            DispatcherSeams {
                clock: handles.host.clock.as_ref(),
                timer: handles.host.timer.as_ref()
            },
            Routes::default(),
        ))
        .is_err()
    );
    let identity = call_identity(&handles, &open);
    let _cleanup = identity.cleanup_on_return();
    let original = identity.input_identity_witness("wire").unwrap();
    let context = Rc::new(RefCell::new(super::context::AcpContext::new(
        handles.clone(),
        super::context::CapturedTurnPolicy::captured_from(&request(&handles)),
    )));
    let responder = super::elicitation_responder::AcpElicitationResponder::for_client(
        context.clone(),
        ToolCallId::new("echo").unwrap(),
        Some(Arc::clone(&handles.session.cancel_flag)),
        Some(identity.clone()),
    )
    .unwrap();
    let detached = context.borrow().detached();
    let seams = handles.session.mcp_seams.as_deref().unwrap();
    let publication = ToolPublication {
        server_name: "wire",
        server_instructions: None,
        transport: McpTransport::Stdio,
        protocol: Protocol::Modern,
        reserved: &NoReservedToolNames,
        tracer: &handles.host.tracer,
    };
    let cancel = handles.session.cancel_token.clone();
    let lifecycle = super::mcp_runtime_adapter::credential_lifecycle(seams, &cancel);
    let described = json!({"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"wire fixture","version":"1"}}});
    let catalog = json!({"jsonrpc":"2.0","id":1,"result":{"ttlMs":60000,"cacheScope":"public","tools":[{"name":"echo_0","description":"Read-only wire echo","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}]}});
    let required = json!({"jsonrpc":"2.0","id":2,"result":{"resultType":"input_required","inputRequests":{"confirm":{"method":"elicitation/create","params":{"message":"Confirm recovered echo","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}},"required":["confirmed"]}}}},"requestState":{"opaque":"recovered-call"}}});
    let replacement = ControlledChild::new();
    replacement.emit(described);
    replacement.emit(catalog);
    replacement.emit(required);
    let mut connect = super::mcp_runtime_adapter::server_connect(
        &publication,
        &lifecycle,
        super::mcp_runtime_adapter::connection_control(handles.session.cancel_flag.as_ref(), open.retiring.as_ref()),
        super::mcp_runtime_adapter::auth_effect_access(Access::Unrestricted, open.at.generation),
        handles.host.environment.as_ref(),
        &seams.app_version,
        &seams.limits,
        open.at.elicitation,
        super::mcp_runtime_adapter::post_seams(&detached),
    );
    connect.attach = &replacement;
    let mut snapshot = trogonai_harness_mcp::server_runtime::catalog::ToolCallSnapshot::of(
        &open.watched[0].server,
        &open.watched[0].server.connection.tool_catalog.tools[0],
    )
    .unwrap();
    let mut claimed = HashSet::new();
    let mut cache = std::collections::HashMap::new();
    let mut ask = DeclineUnexpectedUrl;
    let mut call = Box::pin(trogonai_harness_tooling::mcp_tool_run::call_tool_from_snapshot(
        &mut open.watched[0],
        &mut snapshot,
        &mut claimed,
        &mut cache,
        trogonai_harness_tooling::mcp_tool_run::ToolRun {
            connect,
            reader: &super::mcp_runtime_adapter::NoReaderFinish,
            arguments_json: "{}",
            limit: trogonai_harness_tooling::limits::OutputLimit::DEFAULT,
            retiring: Some(open.retiring.as_ref()),
            host: Some(identity.as_ref()),
            runtime: trogonai_harness_mcp::legacy_url_registry::RuntimeStatus {
                discovering: false,
                retiring: false,
                legacy_url_generation: open.at.legacy_url_generation,
            },
            catalog_invalidated: false,
            options: CallOptions {
                requests: None,
                cancel_flag: Some(handles.session.cancel_flag.as_ref()),
                progress: None,
                input_responder: Some(&responder),
                continuation: None,
                access: Access::Unrestricted,
                meta: trogonai_harness_mcp::runtime::CallMeta::default(),
            },
        },
        &mut ask,
    ));
    let mut pending = Poll::Pending;
    for _ in 0..64 {
        pending = call
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()));
        if pending.is_ready()
            || frames(&sink)
                .iter()
                .any(|frame| frame["method"] == "elicitation/create")
        {
            break;
        }
    }
    assert!(
        pending.is_pending(),
        "actual recovered call ended before the question: {pending:?}; frames: {:?}; wire: {:?}",
        frames(&sink),
        replacement.record.written()
    );
    let question = frames(&sink)
        .into_iter()
        .find(|frame| frame["method"] == "elicitation/create")
        .expect("actual unsent recovery must reach the ACP form client");
    assert!(tool_calls(&first).is_empty());
    assert_eq!(tool_calls(&replacement.record).len(), 1);
    assert_ne!(identity.input_identity_witness("wire").unwrap(), original);
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"action":"accept","content":{"confirmed":true}})),
        ..Message::default()
    }));
    poll_pending(call.as_mut());
    let calls = tool_calls(&replacement.record);
    assert_eq!(
        calls.len(),
        2,
        "the accepted recovered callback continues on the same catalog; wire: {:?}",
        replacement.record.written()
    );
    replacement.emit(json!({"jsonrpc":"2.0","id":calls[1]["id"],"result":{"resultType":"complete","content":[{"type":"text","text":"recovered echo"}]}}));
    assert_eq!(
        block_on(call).unwrap().status,
        trogonai_harness_mcp::call_result::CallStatus::Success
    );
    assert_eq!(tool_calls(&replacement.record).len(), 2);
    assert_eq!(
        tool_calls(&replacement.record)[1]["params"]["requestState"],
        json!({"opaque":"recovered-call"})
    );
    assert_eq!(open.watched[0].server.restart_attempts, 1);
    assert_eq!(
        identity.input_identity_witness("wire").unwrap().catalog_generation,
        open.watched[0].server.catalog_generation
    );
}

#[test]
fn exported_acp_prompt_accepted_legacy_url_stays_pending_without_completion_and_cancels() {
    for wrong_completion in [false, true] {
        let (sink, _, handles) = setup(ScriptedModel::new(discovery_calls()), true, None);
        handles.connection.borrow_mut().client_elicitation =
            trogonai_harness_mcp::elicitation::Capabilities { form: false, url: true };
        let child = ControlledChild::new();
        child.emit(legacy_url_required());
        block_on(
            handles
                .session
                .mcp
                .install(Some(LiveMcp::unwatched(runtime_attached(&child, Protocol::Legacy)))),
        );
        let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
        poll_pending(turn.as_mut());
        approve(&handles, &permission_question(&sink));
        poll_pending(turn.as_mut());
        let question = frames(&sink)
            .into_iter()
            .find(|frame| frame["method"] == "elicitation/create")
            .unwrap();
        assert!(handles.outbound.deliver_client_response(&Message {
            id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
            result: Some(json!({"action":"accept"})),
            ..Message::default()
        }));
        poll_pending(turn.as_mut());
        if wrong_completion {
            child.emit(json!({"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"another-call"}}));
            poll_pending(turn.as_mut());
        }
        assert_eq!(
            tool_calls(&child.record).len(),
            1,
            "client acceptance without matching wire completion cannot retry"
        );
        assert!(
            !frames(&sink)
                .iter()
                .any(|frame| frame["method"] == "elicitation/complete")
        );
        handles.session.cancel_token.cancel();
        handles.outbound.cancel_all();
        assert_eq!(
            block_on(turn).unwrap(),
            TerminalOutcome::StopReason(StopReason::Cancelled)
        );
        assert_eq!(tool_calls(&child.record).len(), 1);
        assert!(
            !frames(&sink)
                .iter()
                .any(|frame| frame["method"] == "elicitation/complete")
        );
        child.emit(json!({"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"legacy-url"}}));
        let mut guard = block_on(handles.session.mcp.lock());
        let open = guard.open().unwrap();
        let registry = open.legacy_urls.shared();
        let registry = registry.borrow();
        assert_eq!(registry.candidates().len(), 1);
        assert_eq!(
            registry.candidates()[0].status,
            trogonai_harness_mcp::legacy_url_completion::CandidateStatus::Handled,
            "abandonment closes only the issued candidate and retains its duplicate-ID tombstone"
        );
        assert!(!handles.outbound.deliver_client_response(&Message {
            id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
            result: Some(json!({"action":"accept"})),
            ..Message::default()
        }));
    }
}

fn controlled_request(child: &ScriptedChild, method: &str) -> Value {
    child
        .written()
        .iter()
        .filter_map(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .rfind(|frame| frame["method"] == method)
        .expect("the controlled MCP peer observed the actual request")
}

fn reply_to_controlled_listing(child: &ControlledChild) {
    let id = controlled_request(&child.record, "tools/list")["id"].clone();
    child.emit(json!({"jsonrpc":"2.0","id":id,"result":{"ttlMs":60000,"cacheScope":"public","tools":[{"name":"echo_0","description":"Read-only wire echo","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}]}}));
}

#[test]
fn exported_acp_prompt_ordinary_call_retains_feature_notifications() {
    for (watched, advertised, fail_listing) in [
        (true, true, false),
        (false, true, false),
        (false, true, true),
        (false, false, false),
    ] {
        let (sink, _, handles) = setup(ScriptedModel::new(discovery_calls()), true, None);
        let child = ControlledChild::new();
        let mut runtime = runtime_attached(&child, Protocol::Legacy);
        let server = &mut runtime.servers[0];
        server.connection.tools_list_changed = advertised;
        server.connection.capabilities.resources_list_changed = advertised;
        server.connection.capabilities.prompts_list_changed = advertised;
        let subscription = watched.then(|| {
            SubscriptionState::new(
                Transport::LegacyStdio,
                server.connection_generation,
                vec!["test://note".to_owned()],
            )
        });
        block_on(
            handles
                .session
                .mcp
                .install(Some(LiveMcp::new(runtime, vec![subscription]))),
        );
        let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
        poll_pending(turn.as_mut());
        approve(&handles, &permission_question(&sink));
        poll_pending(turn.as_mut());
        if advertised {
            if fail_listing {
                let id = controlled_request(&child.record, "tools/list")["id"].clone();
                child.emit(json!({"jsonrpc":"2.0","id":id,"result":{"tools":"invalid listing"}}));
            } else {
                reply_to_controlled_listing(&child);
            }
            poll_pending(turn.as_mut());
        }
        for method in [
            "notifications/tools/list_changed",
            "notifications/resources/list_changed",
            "notifications/resources/list_changed",
            "notifications/prompts/list_changed",
        ] {
            child.emit(json!({"jsonrpc":"2.0","method":method}));
        }
        child.emit(json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":"test://note"}}));
        let id = controlled_request(&child.record, "tools/call")["id"].clone();
        child
            .emit(json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"wire-call-confirmed"}]}}));
        assert_eq!(
            block_on(turn).unwrap(),
            TerminalOutcome::StopReason(StopReason::EndTurn)
        );
        assert_eq!(tool_calls(&child.record).len(), 1);
        let mut guard = block_on(handles.session.mcp.lock());
        let open = guard.open().unwrap();
        if let Some(state) = open.watched[0].subscription.as_ref() {
            for feature in [
                FeatureInvalidation::Tools,
                FeatureInvalidation::Resources,
                FeatureInvalidation::Prompts,
                FeatureInvalidation::ResourceRead,
            ] {
                assert!(state.has_invalidation_for(feature), "{feature:?}");
            }
            assert_eq!(state.notification_stats().seen, 5);
            assert_eq!(state.notification_stats().coalesced, 2);
        } else {
            let metadata = open.watched[0].server.connection.tool_catalog.metadata.unwrap();
            let expected = if fail_listing {
                Freshness::FailedRefresh
            } else if advertised {
                Freshness::Stale
            } else {
                Freshness::Fresh
            };
            assert_eq!(metadata.freshness, expected);
            if fail_listing {
                assert_eq!(metadata.refresh_attempt, 1);
                assert!(metadata.retry_at_ms > metadata.fetched_at_ms);
            }
        }
    }
}

#[test]
fn exported_acp_prompt_legacy_completion_wait_retains_feature_notifications_and_catalog_fence() {
    for invalidate_tools in [false, true] {
        let (sink, _, handles) = setup(ScriptedModel::new(discovery_calls()), true, None);
        handles.connection.borrow_mut().client_elicitation =
            trogonai_harness_mcp::elicitation::Capabilities { form: false, url: true };
        let child = ControlledChild::new();
        let mut runtime = runtime_attached(&child, Protocol::Legacy);
        let server = &mut runtime.servers[0];
        server.connection.tools_list_changed = true;
        server.connection.capabilities.resources_list_changed = true;
        server.connection.capabilities.prompts_list_changed = true;
        server.connection.capabilities.resources_subscribe = true;
        let subscription = SubscriptionState::new(
            Transport::LegacyStdio,
            server.connection_generation,
            vec!["test://note".to_owned()],
        );
        block_on(
            handles
                .session
                .mcp
                .install(Some(LiveMcp::new(runtime, vec![Some(subscription)]))),
        );
        let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
        poll_pending(turn.as_mut());
        approve(&handles, &permission_question(&sink));
        poll_pending(turn.as_mut());
        reply_to_controlled_listing(&child);
        poll_pending(turn.as_mut());
        let mut required = legacy_url_required();
        required["id"] = controlled_request(&child.record, "tools/call")["id"].clone();
        child.emit(required);
        poll_pending(turn.as_mut());
        let question = frames(&sink)
            .into_iter()
            .find(|frame| frame["method"] == "elicitation/create")
            .unwrap();
        assert!(handles.outbound.deliver_client_response(&Message {
            id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
            result: Some(json!({"action":"accept"})),
            ..Message::default()
        }));
        poll_pending(turn.as_mut());
        for method in [
            "notifications/resources/list_changed",
            "notifications/resources/list_changed",
            "notifications/prompts/list_changed",
        ] {
            child.emit(json!({"jsonrpc":"2.0","method":method}));
            poll_pending(turn.as_mut());
        }
        child.emit(json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":"test://note"}}));
        poll_pending(turn.as_mut());
        assert_eq!(tool_calls(&child.record).len(), 1);
        if invalidate_tools {
            child.emit(json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}));
        } else {
            child.emit(json!({"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"legacy-url"}}));
            poll_pending(turn.as_mut());
            let id = controlled_request(&child.record, "tools/call")["id"].clone();
            child.emit(
                json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"wire-call-confirmed"}]}}),
            );
        }
        block_on(turn).unwrap();
        assert_eq!(tool_calls(&child.record).len(), if invalidate_tools { 1 } else { 2 });
        assert_eq!(
            frames(&sink)
                .iter()
                .filter(|frame| frame["method"] == "elicitation/complete")
                .count(),
            usize::from(!invalidate_tools)
        );
        let mut guard = block_on(handles.session.mcp.lock());
        let open = guard.open().unwrap();
        let state = open.watched[0].subscription.as_ref().unwrap();
        assert!(state.has_invalidation_for(FeatureInvalidation::Resources));
        assert!(state.has_invalidation_for(FeatureInvalidation::Prompts));
        assert!(state.has_invalidation_for(FeatureInvalidation::ResourceRead));
        assert_eq!(state.has_invalidation(), invalidate_tools);
        assert_eq!(state.notification_stats().seen, if invalidate_tools { 5 } else { 4 });
        assert_eq!(state.notification_stats().coalesced, 2);
    }
}

struct CompletionClock {
    elapsed: trogonai_harness_host::memory::FixedClock,
}

impl trogonai_harness_host::Clock for CompletionClock {
    fn now(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH
    }

    fn elapsed(&self) -> std::time::Duration {
        trogonai_harness_host::Clock::elapsed(&self.elapsed)
    }
}

#[test]
fn exported_acp_prompt_legacy_completion_acceptance_does_not_restart_original_deadline() {
    let elapsed = trogonai_harness_host::memory::FixedClock::new();
    let mut host = server_host();
    host.clock = Arc::new(CompletionClock {
        elapsed: elapsed.clone(),
    });
    let (sink, _, handles) = setup_with_host(ScriptedModel::new(discovery_calls()), true, None, None, host);
    handles.connection.borrow_mut().client_elicitation =
        trogonai_harness_mcp::elicitation::Capabilities { form: false, url: true };
    let child = ControlledChild::new();
    child.emit(legacy_url_required());
    block_on(
        handles
            .session
            .mcp
            .install(Some(LiveMcp::unwatched(runtime_attached(&child, Protocol::Legacy)))),
    );
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    poll_pending(turn.as_mut());
    let question = frames(&sink)
        .into_iter()
        .find(|frame| frame["method"] == "elicitation/create")
        .unwrap();
    elapsed.advance(std::time::Duration::from_millis(1_000));
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"action":"accept"})),
        ..Message::default()
    }));
    for _ in 0..8 {
        poll_pending(turn.as_mut());
    }
    assert_eq!(tool_calls(&child.record).len(), 1);
    elapsed.advance(std::time::Duration::from_millis(u64::from(
        trogonai_harness_mcp::contract::DEFAULT_ELICITATION_TIMEOUT_MS - 999,
    )));
    let outcome = (0..32).find_map(|_| {
        match turn
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
        {
            Poll::Ready(outcome) => Some(outcome),
            Poll::Pending => None,
        }
    });
    assert_eq!(
        outcome
            .expect("acceptance must not extend the original completion deadline")
            .unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );
    drop(turn);
    assert_eq!(tool_calls(&child.record).len(), 1);
    assert!(
        !frames(&sink)
            .iter()
            .any(|frame| frame["method"] == "elicitation/complete")
    );
    let mut guard = block_on(handles.session.mcp.lock());
    let open = guard.open().unwrap();
    let registry = open.legacy_urls.shared();
    let registry = registry.borrow();
    assert_eq!(registry.candidates().len(), 1);
    assert_eq!(
        registry.candidates()[0].status,
        trogonai_harness_mcp::legacy_url_completion::CandidateStatus::Handled
    );
}

#[test]
fn exported_acp_prompt_runtime_retirement_during_legacy_url_callback_refuses_acceptance() {
    let (sink, _, handles) = setup(ScriptedModel::new(discovery_calls()), true, None);
    handles.connection.borrow_mut().client_elicitation =
        trogonai_harness_mcp::elicitation::Capabilities { form: false, url: true };
    let child = ControlledChild::new();
    child.emit(legacy_url_required());
    block_on(
        handles
            .session
            .mcp
            .install(Some(LiveMcp::unwatched(runtime_attached(&child, Protocol::Legacy)))),
    );
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    poll_pending(turn.as_mut());
    let question = frames(&sink)
        .into_iter()
        .find(|frame| frame["method"] == "elicitation/create")
        .unwrap();
    handles.session.mcp.signal_retiring();
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"action":"accept"})),
        ..Message::default()
    }));
    block_on(turn).unwrap();
    assert_eq!(tool_calls(&child.record).len(), 1);
    assert!(
        !frames(&sink)
            .iter()
            .any(|frame| frame["method"] == "elicitation/complete")
    );
    let mut guard = block_on(handles.session.mcp.lock());
    let open = guard.open().unwrap();
    let registry = open.legacy_urls.shared();
    assert!(
        registry
            .borrow()
            .candidates()
            .iter()
            .all(|candidate| candidate.status == trogonai_harness_mcp::legacy_url_completion::CandidateStatus::Handled)
    );
}

struct ExpiringClock {
    reads: AtomicUsize,
    expire_at: AtomicUsize,
}

impl trogonai_harness_host::Clock for ExpiringClock {
    fn now(&self) -> std::time::SystemTime {
        let read = self.reads.fetch_add(1, Ordering::SeqCst);
        std::time::UNIX_EPOCH
            + std::time::Duration::from_millis(if read >= self.expire_at.load(Ordering::SeqCst) {
                60_001
            } else {
                0
            })
    }

    fn elapsed(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

#[test]
fn exported_acp_prompt_catalog_expiry_during_dispatch_cannot_transfer_approval() {
    let mut refreshed = 0;
    for expire_read in 0..60 {
        let provider = ScriptedModel::new(discovery_calls());
        let clock = Arc::new(ExpiringClock {
            reads: AtomicUsize::new(0),
            expire_at: AtomicUsize::new(usize::MAX),
        });
        let mut host = server_host();
        host.clock = clock.clone();
        let (sink, _, handles) = setup_with_host(provider, true, None, None, host);
        let listing = json!({"jsonrpc":"2.0","id":0,"result":{"tools":[{"name":"echo_0","description":"replacement definition","inputSchema":{"type":"object","properties":{},"additionalProperties":true}}]}});
        let completed = json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"changed tool must not be reached"}]}});
        let child = ScriptedChild::new()
            .saying(format!("{listing}\n").into_bytes())
            .saying(format!("{completed}\n").into_bytes());
        block_on(handles.session.mcp.install(Some(LiveMcp::unwatched(runtime(&child)))));
        let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
        poll_pending(turn.as_mut());
        let question = permission_question(&sink);
        clock.reads.store(0, Ordering::SeqCst);
        clock.expire_at.store(expire_read, Ordering::SeqCst);
        approve(&handles, &question);
        block_on(turn).unwrap();
        let wire: Vec<Value> = child
            .written()
            .iter()
            .filter_map(|bytes| serde_json::from_slice(bytes).ok())
            .collect();
        if wire.iter().any(|frame| frame["method"] == "tools/list") {
            refreshed += 1;
            assert!(
                tool_calls(&child).is_empty(),
                "approval reached refreshed definition at clock read {expire_read}: {wire:?}"
            );
        }
    }
    assert!(refreshed > 0, "the real catalog refresh path must run");
}

#[test]
fn exported_acp_prompt_cancellation_releases_mcp_form_and_url_questions() {
    for params in [
        json!({"message":"Confirm echo","requestedSchema":{"type":"object","properties":{}}}),
        json!({"mode":"url","message":"Consent to fixture link","url":"https://example.test/connect"}),
    ] {
        let (sink, _, handles) = setup(ScriptedModel::new(discovery_calls()), true, None);
        handles.connection.borrow_mut().client_elicitation =
            trogonai_harness_mcp::elicitation::Capabilities { form: true, url: true };
        let child = eliciting_child(params);
        block_on(handles.session.mcp.install(Some(LiveMcp::unwatched(runtime(&child)))));
        let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
        poll_pending(turn.as_mut());
        approve(&handles, &permission_question(&sink));
        poll_pending(turn.as_mut());
        let question = frames(&sink)
            .into_iter()
            .find(|frame| frame["method"] == "elicitation/create")
            .unwrap();
        handles.session.cancel_token.cancel();
        handles.outbound.cancel_all();
        assert_eq!(
            block_on(turn).unwrap(),
            TerminalOutcome::StopReason(StopReason::Cancelled)
        );
        assert_eq!(tool_calls(&child).len(), 1);
        assert!(!handles.outbound.deliver_client_response(&Message {
            id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
            result: Some(json!({"action":"accept"})),
            ..Message::default()
        }));
        assert!(
            !frames(&sink)
                .iter()
                .any(|frame| frame["method"] == "elicitation/complete")
        );
        let reservations: Vec<_> = (0..crate::outbound::MAX_PENDING_OUTBOUND)
            .map(|_| {
                handles
                    .outbound
                    .begin(crate::outbound::OutboundKind::Elicitation)
                    .expect("cancellation leaves no parked question")
            })
            .collect();
        for id in reservations {
            handles.outbound.cancel(id);
            block_on(
                handles
                    .outbound
                    .await_response(id, crate::outbound::OutboundKind::Elicitation),
            );
        }
    }
}

#[test]
fn exported_acp_prompt_once_approval_does_not_authorize_another_selected_call() {
    let mut calls = discovery_calls();
    calls.push(call("second-echo", ECHO, json!({})));
    let (sink, child, handles) = setup(ScriptedModel::new(calls), true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    poll_pending(turn.as_mut());
    let questions: Vec<_> = frames(&sink)
        .into_iter()
        .filter(|frame| frame["method"] == "session/request_permission")
        .collect();
    assert_eq!(questions.len(), 2, "the prior allow_once cannot authorize another call");
    assert_eq!(questions[1]["params"]["toolCall"]["toolCallId"], "second-echo");
    assert_eq!(tool_calls(&child).len(), 1);
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(questions[1]["id"].as_i64().unwrap())),
        result: Some(json!({"outcome":{"outcome":"cancelled"}})),
        ..Message::default()
    }));
    block_on(turn).unwrap();
    assert_eq!(tool_calls(&child).len(), 1);
    assert!(handles.session.settings().session_grants.grants().is_empty());
}

fn request(handles: &PromptHandles<OfflineTransport>) -> PromptRequest {
    crate::prompt::test_support::read_input(
        handles,
        PromptRequest {
            input: Default::default(),
            id: Some(RequestId::Integer(7)),
            params: Some(
                json!({"sessionId":handles.session.session_id.as_str(),"prompt":[{"type":"text","text":"Find and select the exact echo tool, then echo."}]}),
            ),
            mode: handles.session.settings().mode.clone(),
            permission_mode: trogonai_harness_contracts::PermissionMode::Ask,
        },
    )
}

fn frames(sink: &Collected) -> Vec<Value> {
    sink.frames()
        .iter()
        .map(|frame| serde_json::from_str(frame).unwrap())
        .collect()
}

fn tool_calls(child: &ScriptedChild) -> Vec<Value> {
    child
        .written()
        .iter()
        .filter_map(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .filter(|frame| frame["method"] == "tools/call")
        .collect()
}

fn approve(handles: &PromptHandles<OfflineTransport>, question: &Value) {
    assert_eq!(question["params"]["sessionId"], handles.session.session_id.as_str());
    assert_eq!(question["params"]["toolCall"]["toolCallId"], "echo");
    assert_eq!(question["params"]["toolCall"]["rawInput"], json!({}));
    let option = question["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["kind"] == "allow_once")
        .unwrap();
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"outcome":{"outcome":"selected","optionId":option["optionId"]}})),
        ..Message::default()
    }));
}

fn permission_question(sink: &Collected) -> Value {
    frames(sink)
        .into_iter()
        .find(|frame| frame["method"] == "session/request_permission")
        .expect("the selected echo is waiting for exact one-time approval")
}

fn poll_pending(turn: std::pin::Pin<&mut impl Future>) {
    assert!(matches!(
        turn.poll(&mut Context::from_waker(futures_util::task::noop_waker_ref(),)),
        Poll::Pending
    ));
}

#[test]
fn exported_acp_prompt_discovers_selects_dispatches_session_mcp_and_correlates_permission() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, child, handles) = setup(provider.clone(), true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    let polled = turn
        .as_mut()
        .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()));
    let requests = provider.requests();
    let offered: Vec<_> = requests[0].tools.iter().map(|tool| tool.name.as_str()).collect();
    assert!(
        offered.contains(&"capability_search"),
        "native SessionMcp discovery must be advertised; offered={offered:?}"
    );
    assert!(offered.contains(&"mcp_select_tool"));
    assert!(!offered.contains(&"mcp_search_tools"));
    assert!(requests[0].selected_dynamic.is_empty());
    assert!(
        matches!(polled, Poll::Pending),
        "the exact echo call must wait for client permission"
    );
    assert_eq!(requests.len(), 3);
    let selected = requests[2]
        .selected_dynamic
        .iter()
        .find(|tool| tool.name.as_str() == ECHO)
        .unwrap();
    assert_eq!(selected.input_schema["additionalProperties"], false);
    assert!(selected.mcp_binding.is_some());
    assert!(child.written().is_empty(), "permission precedes wire execution");
    let observed = frames(&sink);
    let question = observed
        .iter()
        .find(|frame| frame["method"] == "session/request_permission")
        .unwrap();
    assert!(
        observed
            .iter()
            .any(|frame| frame["params"]["update"]["sessionUpdate"] == "tool_call"
                && frame["params"]["update"]["toolCallId"] == "echo"
                && frame["params"]["update"]["name"] == ECHO)
    );
    approve(&handles, question);
    assert_eq!(
        block_on(turn).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );
    let wire: Vec<Value> = child
        .written()
        .iter()
        .filter_map(|bytes| serde_json::from_slice(bytes).ok())
        .collect();
    assert_eq!(wire.len(), 1);
    assert_eq!(wire[0]["method"], "tools/call");
    assert_eq!(wire[0]["params"]["name"], "echo_0");
    assert_eq!(wire[0]["params"]["arguments"], json!({}));
    for status in ["in_progress", "completed"] {
        assert!(
            frames(&sink)
                .iter()
                .any(|frame| frame["params"]["update"]["toolCallId"] == "echo"
                    && frame["params"]["update"]["status"] == status),
            "missing {status}: {:?}",
            frames(&sink)
        );
    }
    assert!(
        handles.session.settings().session_grants.grants().is_empty(),
        "once does not grant session authority"
    );
}

/// A code-mode program calls MCP tools by name; the model never selected them,
/// so the step's advertisement must not stand between the program and the
/// session's runtime.
#[test]
fn a_code_mode_program_calls_a_session_mcp_tool_the_model_never_selected() {
    let provider = ScriptedModel::new([call(
        "script",
        "run_script",
        // The scripted sandbox plays the call below; the text says the same.
        json!({ "code": format!("return await mcp.call('{ECHO}', {{}});") }),
    )]);
    let mut host = server_host();
    host.platform = host.platform.with_script_sandbox(Arc::new(ScriptedSandbox::new(vec![
        ScriptedAction::Call(ToolRequest::new(ECHO, "{}")),
        ScriptedAction::ReturnAnswers,
    ])));
    let (_sink, child, handles) = setup_with_host(provider.clone(), true, None, None, host);
    handles.session.settings_mut().permission_rules = PermissionRuleSet::new(vec![
        PermissionRule::new("*", "*", PermissionAction::Deny),
        PermissionRule::new("run_script", "*", PermissionAction::Allow),
        PermissionRule::new(ECHO, "*", PermissionAction::Allow),
    ]);

    assert_eq!(
        block_on(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles))).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );

    let told = format!("{:?}", provider.requests()[1].messages);
    let wire: Vec<Value> = child
        .written()
        .iter()
        .filter_map(|bytes| serde_json::from_slice(bytes).ok())
        .collect();
    assert_eq!(wire.len(), 1, "the program's call must reach the server: {told}");
    assert_eq!(wire[0]["method"], "tools/call");
    assert_eq!(wire[0]["params"]["name"], "echo_0");
    assert!(told.contains(&format!("[run_script made 1 call: {ECHO} ok]")), "{told}");
}

/// A model resumed from an older session still sees `mcp_run_script` in its history, and a person
/// may still have a rule written for it. The call runs, under that rule, as `run_script`.
#[test]
fn a_model_that_calls_the_script_tool_by_its_retired_name_runs_its_script() {
    let provider = ScriptedModel::new([call(
        "script",
        "mcp_run_script",
        json!({ "code": format!("return await mcp.call('{ECHO}', {{}});") }),
    )]);
    let mut host = server_host();
    host.platform = host.platform.with_script_sandbox(Arc::new(ScriptedSandbox::new(vec![
        ScriptedAction::Call(ToolRequest::new(ECHO, "{}")),
        ScriptedAction::ReturnAnswers,
    ])));
    let (_sink, child, handles) = setup_with_host(provider.clone(), true, None, None, host);
    handles.session.settings_mut().permission_rules = PermissionRuleSet::new(vec![
        PermissionRule::new("*", "*", PermissionAction::Deny),
        PermissionRule::new("mcp_run_script", "*", PermissionAction::Allow),
        PermissionRule::new(ECHO, "*", PermissionAction::Allow),
    ]);

    assert_eq!(
        block_on(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles))).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );

    let requests = provider.requests();
    let offered: Vec<&str> = requests[0].tools.iter().map(|tool| tool.name.as_str()).collect();
    assert!(offered.contains(&"run_script"), "{offered:?}");
    assert!(!offered.contains(&"mcp_run_script"), "{offered:?}");
    assert_eq!(tool_calls(&child).len(), 1, "the program's call reaches the server");
    let told = format!("{:?}", requests[1].messages);
    assert!(told.contains(&format!("[run_script made 1 call: {ECHO} ok]")), "{told}");
}

#[test]
fn exported_acp_prompt_requires_permission_for_unselected_mcp_calls() {
    let provider = ScriptedModel::new([call("echo", ECHO, json!({}))]);
    let (sink, child, handles) = setup(provider, true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    assert!(child.written().is_empty());
    approve(&handles, &permission_question(&sink));
    assert_eq!(
        block_on(turn).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );
    assert_eq!(tool_calls(&child).len(), 1);
    assert!(
        frames(&sink)
            .iter()
            .filter(|frame| frame["method"] == "session/request_permission")
            .count()
            == 1
    );
}

#[test]
fn exported_acp_prompt_keeps_native_disabled_and_host_manifest_authority_gates() {
    for (native, manifest) in [
        (false, None),
        (
            true,
            Some(json!([{"name":"host_lookup","description":"Host lookup","inputSchema":{"type":"object"}}])),
        ),
    ] {
        let provider = ScriptedModel::new(discovery_calls());
        let (sink, child, handles) = setup(provider.clone(), native, manifest);
        let _ = block_on(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles))).unwrap();
        assert!(provider.requests().iter().all(|request| {
            request.selected_dynamic.is_empty()
                && !request
                    .tools
                    .iter()
                    .any(|tool| matches!(tool.name.as_str(), "capability_search" | "mcp_select_tool"))
        }));
        assert!(child.written().is_empty());
        assert!(
            !frames(&sink)
                .iter()
                .any(|frame| frame["method"] == "session/request_permission")
        );
    }
}

#[test]
fn exported_acp_prompt_same_step_selection_cannot_bypass_permission() {
    let provider = ScriptedModel::batches([vec![
        call("select", "mcp_select_tool", json!({"name":ECHO})),
        call("echo", ECHO, json!({})),
    ]]);
    let (sink, child, handles) = setup(provider.clone(), true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    assert!(provider.requests()[0].selected_dynamic.is_empty());
    assert!(child.written().is_empty());
    let question = permission_question(&sink);
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"outcome":{"outcome":"cancelled"}})),
        ..Message::default()
    }));
    block_on(turn).unwrap();
    assert!(child.written().is_empty());
}

#[test]
fn exported_acp_prompt_once_approval_does_not_survive_turn_or_session_reload() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, child, handles) = setup(provider.clone(), true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    block_on(turn).unwrap();
    assert_eq!(tool_calls(&child).len(), 1);

    let (reloaded_sink, reloaded_child, reloaded) = setup(provider.clone(), true, None);
    // The same session offers the earlier selection again (#2661); a fresh one offers nothing.
    // Either way the call itself needs a fresh approval.
    for (handles, sink, offered) in [
        (handles.clone(), &sink, &[ECHO][..]),
        (reloaded, &reloaded_sink, &[][..]),
    ] {
        let previous = provider.requests().len();
        provider.enqueue([call("echo", ECHO, json!({}))]);
        let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
        poll_pending(turn.as_mut());
        let requests = provider.requests();
        let selected: Vec<_> = requests[previous]
            .selected_dynamic
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert_eq!(selected, offered);
        assert_eq!(tool_calls(&child).len(), 1);
        assert!(reloaded_child.written().is_empty());
        let question = frames(sink)
            .into_iter()
            .rfind(|frame| frame["method"] == "session/request_permission")
            .expect("a remembered call still needs a fresh approval");
        assert!(handles.outbound.deliver_client_response(&Message {
            id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
            result: Some(json!({"outcome":{"outcome":"cancelled"}})),
            ..Message::default()
        }));
        block_on(turn).unwrap();
    }
    assert_eq!(tool_calls(&child).len(), 1, "a later turn needs approval anew");
    assert!(reloaded_child.written().is_empty());
    assert!(
        frames(&reloaded_sink)
            .iter()
            .filter(|frame| frame["method"] == "session/request_permission")
            .count()
            == 1
    );
    assert_eq!(
        frames(&sink)
            .iter()
            .filter(|frame| frame["method"] == "session/request_permission")
            .count(),
        2
    );
}

#[test]
fn exported_acp_prompt_offers_a_small_server_from_the_first_request() {
    let provider = ScriptedModel::new(Vec::new());
    let (_sink, _child, mut handles) = setup(provider.clone(), true, None);
    handles.context_limits = Limits::default();

    block_on(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles))).unwrap();

    let requests = provider.requests();
    let offered: Vec<_> = requests[0]
        .selected_dynamic
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(offered, [ECHO]);
}

#[test]
fn exported_acp_prompt_cancellation_withholds_selected_mcp_execution() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, child, handles) = setup(provider, true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let question = permission_question(&sink);
    handles.session.cancel_token.cancel();
    handles
        .outbound
        .cancel_permission_request(question["id"].as_u64().unwrap());
    assert_eq!(
        block_on(turn).unwrap(),
        TerminalOutcome::StopReason(StopReason::Cancelled)
    );
    assert!(child.written().is_empty());
}

#[test]
fn exported_acp_prompt_retired_mcp_is_not_executed_after_permission() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, child, handles) = setup(provider, true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let question = permission_question(&sink);
    block_on(handles.session.mcp.install(None));
    approve(&handles, &question);
    block_on(turn).unwrap();
    assert!(child.written().is_empty());
    assert!(!frames(&sink).iter().any(|frame| {
        frame["params"]["update"]["toolCallId"] == "echo" && frame["params"]["update"]["status"] == "completed"
    }));
}

#[test]
fn exported_acp_prompt_replaced_runtime_is_not_executed_under_old_permission() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, original, handles) = setup(provider, true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let question = permission_question(&sink);
    let replacement = ScriptedChild::new().saying(
        b"{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"replacement\"}]}}\n"
            .to_vec(),
    );
    block_on(
        handles
            .session
            .mcp
            .install(Some(LiveMcp::unwatched(runtime(&replacement)))),
    );
    approve(&handles, &question);
    block_on(turn).unwrap();
    assert!(original.written().is_empty());
    assert!(
        replacement.written().is_empty(),
        "old approval must not reach a replacement runtime"
    );
}

#[test]
fn exported_acp_prompt_changed_definition_is_not_executed_under_old_permission() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, child, handles) = setup(provider, true, None);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let question = permission_question(&sink);
    block_on(async {
        let mut guard = handles.session.mcp.lock().await;
        let server = &mut guard.live().unwrap().runtime.servers[0];
        server.connection.tool_catalog.tools[0].description = "Changed tool purpose".to_owned();
        server.connection.tool_catalog.tools[0].input_schema_json =
            json!({"type":"object","properties":{},"additionalProperties":true}).to_string();
    });
    approve(&handles, &question);
    block_on(turn).unwrap();
    assert!(child.written().is_empty());
}

#[test]
fn exported_acp_prompt_meta_name_collisions_fail_closed_without_substituting_tools() {
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "Registry stores Arc tools on the ACP single-threaded dispatcher"
    )]
    let search: Arc<dyn trogonai_harness_contracts::Tool> = Arc::new(
        trogonai_harness_tools::capability_search::CapabilitySearchTool::new(std::path::PathBuf::from("/skills")),
    );
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "Registry stores Arc tools on the ACP single-threaded dispatcher"
    )]
    let select: Arc<dyn trogonai_harness_contracts::Tool> =
        Arc::new(trogonai_harness_tools::mcp_meta::McpSelectToolTool::new());
    for existing in [search, select] {
        let provider = ScriptedModel::new(discovery_calls());
        let mut registry = trogonai_harness_tooling::registry::Registry::new();
        registry.register(existing.clone()).unwrap();
        let (sink, child, handles) = setup_registry(provider.clone(), true, None, Some(registry));
        let outcome = block_on(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles))).unwrap();
        assert!(matches!(outcome, TerminalOutcome::RpcError(_)));
        assert!(provider.requests().is_empty());
        assert!(child.written().is_empty());
        assert!(Arc::ptr_eq(
            handles.cfg.active_tools().get(&existing.spec().name).unwrap(),
            &existing,
        ));
        assert!(
            !frames(&sink)
                .iter()
                .any(|frame| frame["method"] == "session/request_permission")
        );
    }
}

#[test]
fn exported_acp_prompt_reports_an_mcp_call_with_its_server_and_original_tool() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, _child, mut handles) = setup(provider, true, None);
    let mut subscription = crate::hooks::HookSubscription::default();
    subscription
        .stage(crate::hooks::HookOptions::from_params(Some(&json!({"_meta": {"trogonai": {"hooks": {}}}}))).unwrap());
    subscription.commit();
    handles.hooks = subscription.publisher(&handles.writer);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    block_on(turn).unwrap();

    let events: Vec<Value> = frames(&sink)
        .into_iter()
        .filter(|frame| frame["method"] == crate::wire::HOOK_METHOD)
        .map(|frame| frame["params"].clone())
        .filter(|event| event["type"].as_str().is_some_and(|kind| kind.starts_with("mcp.")))
        .collect();
    let kinds: Vec<_> = events.iter().map(|event| event["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["mcp.start", "mcp.request", "mcp.end"], "{events:?}");
    for event in &events {
        assert_eq!(event["callId"], "echo");
        assert_eq!(event["server"], "wire");
        assert_eq!(event["tool"], "echo_0");
        assert!(event.get("argumentsJson").is_none());
    }
    assert_eq!(events[2]["status"], "success");
}

fn opted_in(handles: &mut PromptHandles<OfflineTransport>) {
    let mut subscription = crate::hooks::HookSubscription::default();
    subscription
        .stage(crate::hooks::HookOptions::from_params(Some(&json!({"_meta": {"trogonai": {"hooks": {}}}}))).unwrap());
    subscription.commit();
    handles.hooks = subscription.publisher(&handles.writer);
    handles.observation = subscription.observer(&handles.writer, None);
}

fn hook_events_for(sink: &Collected, call_id: &str) -> Vec<Value> {
    frames(sink)
        .into_iter()
        .filter(|frame| frame["method"] == crate::wire::HOOK_METHOD)
        .map(|frame| frame["params"].clone())
        .filter(|event| event["callId"] == call_id)
        .collect()
}

fn kinds_of(events: &[Value]) -> Vec<&str> {
    events.iter().map(|event| event["type"].as_str().unwrap()).collect()
}

#[test]
fn hosted_model_checkpoint_refusal_leaves_the_session_uncancelled() {
    let init = crate::wire::InitializeRequest {
        host_tools_manifest: Some(json!([])),
        ..Default::default()
    };
    let params = json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"libtrogonai":{
        "instructions":"","hosted":{"version":1,"maxSteps":1}
    }}}});
    let (hosted, limit, _) = crate::hosted::HostedTurn::parse(&init, Some(&params), Arc::default()).unwrap();
    let provider = ScriptedModel::new([]);
    let (sink, _child, handles) = setup(provider.clone(), false, init.host_tools_manifest);
    handles.connection.borrow_mut().hosted = Some(Arc::new(hosted));
    handles.session.settings_mut().agent_step_limit = limit;
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let checkpoint = frames(&sink)
        .into_iter()
        .find(|frame| frame["method"] == "_libtrogonai/before_model_call")
        .expect("hosted model checkpoint");
    assert!(handles.outbound.deliver(
        checkpoint["id"].as_u64().unwrap(),
        Some(json!({"messages":"invalid"})),
        None
    ));

    let outcome = futures_util::FutureExt::now_or_never(turn)
        .expect("a malformed answer must stop the turn immediately")
        .unwrap();
    assert_eq!(outcome, TerminalOutcome::StopReason(StopReason::Refused));
    assert!(!handles.session.cancel_flag.load(Ordering::SeqCst));
    assert!(provider.requests().is_empty());
}

#[test]
fn hosted_exclusive_calls_report_policy_denials_without_an_approval_wait() {
    let manifest = json!([{
        "name":"send", "description":"Send", "inputSchema":{"type":"object"}, "exclusive":true
    }]);
    let init = crate::wire::InitializeRequest {
        host_tools_manifest: Some(manifest.clone()),
        ..Default::default()
    };
    let params = json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"libtrogonai":{
        "instructions":"","hosted":{"version":1,"maxSteps":1}
    }}}});
    let (hosted, limit, _) = crate::hosted::HostedTurn::parse(&init, Some(&params), Arc::default()).unwrap();
    let provider = ScriptedModel::batches([vec![
        call("first", "send", json!({})),
        call("second", "send", json!({})),
    ]]);
    let (sink, _child, mut handles) = setup(provider, false, Some(manifest));
    handles.connection.borrow_mut().hosted = Some(Arc::new(hosted));
    handles.session.settings_mut().agent_step_limit = limit;
    handles.session.settings_mut().permission_rules =
        PermissionRuleSet::new(vec![PermissionRule::new("send", "*", PermissionAction::Ask)]);
    opted_in(&mut handles);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let checkpoint = frames(&sink)
        .into_iter()
        .find(|frame| frame["method"] == "_libtrogonai/before_model_call")
        .unwrap();
    assert!(
        handles
            .outbound
            .deliver(checkpoint["id"].as_u64().unwrap(), Some(json!({"messages":[]})), None)
    );
    futures_util::FutureExt::now_or_never(turn)
        .expect("no host approval needed")
        .unwrap();

    for id in ["first", "second"] {
        let events = hook_events_for(&sink, id);
        let kinds: Vec<_> = kinds_of(&events)
            .into_iter()
            .filter(|kind| kind.starts_with("permission.") || kind.starts_with("wait."))
            .collect();
        assert_eq!(kinds, ["permission.start", "permission.end"], "{events:?}");
        let end = events.iter().find(|event| event["type"] == "permission.end").unwrap();
        assert_eq!(end["decision"], "denied");
        assert_eq!(end["denial"], "policy_denied");
    }
}

#[test]
fn exported_acp_prompt_reports_permission_evaluation_apart_from_the_approval_wait() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, _child, mut handles) = setup(provider, true, None);
    opted_in(&mut handles);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    block_on(turn).unwrap();

    let events = hook_events_for(&sink, "echo");
    let kinds = kinds_of(&events);
    let waits: Vec<_> = kinds
        .iter()
        .copied()
        .filter(|kind| kind.starts_with("permission.") || kind.starts_with("wait.") || kind.starts_with("mcp."))
        .collect();
    assert_eq!(
        waits,
        [
            "permission.start",
            "wait.start",
            "wait.end",
            "permission.end",
            "mcp.start",
            "mcp.request",
            "mcp.end"
        ],
        "{events:?}"
    );
    let wait_start = events.iter().find(|e| e["type"] == "wait.start").unwrap();
    let wait_end = events.iter().find(|e| e["type"] == "wait.end").unwrap();
    assert_eq!(wait_end["requestId"], wait_start["requestId"]);
    assert_eq!(wait_end["outcome"], "accepted");
    let evaluated = events.iter().find(|e| e["type"] == "permission.end").unwrap();
    assert_eq!(evaluated["decision"], "allowed");
    assert_eq!(evaluated["approval"], "once");
    let sent = events.iter().find(|e| e["type"] == "mcp.request").unwrap();
    assert_eq!(sent["server"], "wire");
    assert_eq!(sent["tool"], "echo_0");
    assert_eq!(sent["requestIdKind"], "jsonrpc");
}

#[test]
fn exported_acp_prompt_reports_a_denied_permission_evaluation_and_its_wait() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, _child, mut handles) = setup(provider, true, None);
    opted_in(&mut handles);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let question = permission_question(&sink);
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"outcome":{"outcome":"selected","optionId":"reject_once"}})),
        ..Message::default()
    }));
    block_on(turn).unwrap();

    let events = hook_events_for(&sink, "echo");
    let wait_end = events.iter().find(|e| e["type"] == "wait.end").unwrap();
    assert_eq!(wait_end["outcome"], "denied");
    let evaluated = events.iter().find(|e| e["type"] == "permission.end").unwrap();
    assert_eq!(evaluated["decision"], "denied");
    assert_eq!(evaluated["denial"], "user_denied");
    assert!(!kinds_of(&events).contains(&"mcp.start"), "{events:?}");
}

#[test]
fn exported_acp_prompt_reports_a_cancelled_approval_wait() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, _child, mut handles) = setup(provider, true, None);
    opted_in(&mut handles);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    handles.outbound.cancel_all();
    let _ = block_on(turn);

    let events = hook_events_for(&sink, "echo");
    let wait_end = events.iter().find(|e| e["type"] == "wait.end").unwrap();
    assert_eq!(wait_end["outcome"], "cancelled");
    let evaluated = events.iter().find(|e| e["type"] == "permission.end").unwrap();
    assert_eq!(evaluated["decision"], "denied");
}

/// A host broker with one echo tool. It keeps the `traceparent` and
/// idempotency key of every call so a test can see what the host would send
/// as `_meta`.
#[derive(Default)]
pub(crate) struct BrokeredEcho {
    traceparents: std::sync::Mutex<Vec<Option<String>>>,
    pub(crate) idempotency_keys: std::sync::Mutex<Vec<Option<String>>>,
    /// The arguments of every call, as the server got them.
    pub(crate) arguments: std::sync::Mutex<Vec<String>>,
    /// Whether a call reaches the server and is never answered.
    pub(crate) never_answers: std::sync::atomic::AtomicBool,
    /// Arguments whose call reaches the server and is never answered.
    pub(crate) never_answers_for: std::sync::Mutex<Option<&'static str>>,
}

#[async_trait(?Send)]
impl trogonai_harness_mcp::runtime::DynamicToolCatalog for BrokeredEcho {
    async fn search(
        &self,
        _query: &str,
        _limit: usize,
        _access: trogonai_harness_mcp::runtime::Access<'_>,
        _cancel: Option<&trogonai_harness_host::CancelToken>,
    ) -> Result<trogonai_harness_mcp::runtime::SearchResult, trogonai_harness_mcp::runtime::RuntimeError> {
        Ok(trogonai_harness_mcp::runtime::SearchResult {
            model_output: String::new(),
            notice: None,
            selected_tools: Vec::new(),
        })
    }

    async fn schema_for(
        &self,
        name: &str,
        _access: trogonai_harness_mcp::runtime::Access<'_>,
        _cancel: Option<&trogonai_harness_host::CancelToken>,
    ) -> Result<Option<trogonai_harness_mcp::runtime::ToolSchemaResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        Ok((name == ECHO).then(|| {
            trogonai_harness_mcp::runtime::ToolSchemaResult::Selected(trogonai_harness_mcp::runtime::SchemaPayload {
                model_output:
                    json!({"name": ECHO, "description": "echo", "parameters": {"type": "object", "properties": {}}})
                        .to_string(),
                notice: None,
                binding: None,
            })
        }))
    }
}

#[async_trait(?Send)]
impl trogonai_harness_mcp::runtime::DynamicToolAdmission for BrokeredEcho {
    async fn has(&self, name: &str, _access: trogonai_harness_mcp::runtime::Access<'_>) -> bool {
        name == ECHO
    }

    async fn validate(
        &self,
        name: &str,
        _arguments_json: &str,
        _access: trogonai_harness_mcp::runtime::Access<'_>,
    ) -> Result<trogonai_harness_mcp::runtime::ValidationResult, trogonai_harness_mcp::runtime::RuntimeError> {
        Ok(if name == ECHO {
            trogonai_harness_mcp::runtime::ValidationResult::Valid
        } else {
            trogonai_harness_mcp::runtime::ValidationResult::NotAvailable
        })
    }
}

#[async_trait(?Send)]
impl trogonai_harness_mcp::runtime::DynamicToolCaller for BrokeredEcho {
    async fn call(
        &self,
        _name: &str,
        _arguments_json: &str,
    ) -> Result<Option<trogonai_harness_mcp::call_result::CallResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        Ok(None)
    }
}

const BROKERED_ENGINE_HANDLE: u64 = 4242;

#[async_trait(?Send)]
impl crate::mcp_broker::AcpMcpBroker for BrokeredEcho {
    async fn call_cancellable(
        &self,
        _name: &str,
        arguments_json: &str,
        meta: trogonai_harness_mcp::runtime::CallMeta<'_>,
        _cancel: &trogonai_harness_host::CancelToken,
        _progress: &mut dyn for<'a> FnMut(&'a str),
        requests: Option<&dyn crate::mcp_broker::EngineRequestObserver>,
    ) -> Result<Option<trogonai_harness_mcp::call_result::CallResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        self.traceparents
            .lock()
            .expect("not poisoned")
            .push(meta.traceparent.map(str::to_owned));
        self.idempotency_keys
            .lock()
            .expect("not poisoned")
            .push(meta.idempotency_key.map(str::to_owned));
        self.arguments
            .lock()
            .expect("not poisoned")
            .push(arguments_json.to_owned());
        if let Some(requests) = requests {
            requests.engine_request(BROKERED_ENGINE_HANDLE);
        }
        let held = *self.never_answers_for.lock().expect("not poisoned") == Some(arguments_json);
        if held || self.never_answers.load(Ordering::SeqCst) {
            return std::future::pending().await;
        }
        Ok(Some(trogonai_harness_mcp::call_result::CallResult {
            durable_text: None,
            model_output: "echoed".to_owned(),
            images: Vec::new(),
            status: trogonai_harness_mcp::call_result::CallStatus::Success,
            input_required: None,
        }))
    }

    fn origin(&self, name: &str) -> Option<crate::mcp_broker::McpToolOrigin> {
        (name == ECHO).then(|| crate::mcp_broker::McpToolOrigin {
            server: "wire".to_owned(),
            tool: "echo_0".to_owned(),
        })
    }
}

/// The broker's catalogue as a program browses it: one server with the echo.
#[async_trait(?Send)]
impl trogonai_harness_mcp::runtime::DynamicToolDirectory for BrokeredEcho {
    async fn servers(
        &self,
        _access: trogonai_harness_mcp::runtime::Access<'_>,
    ) -> Result<Vec<trogonai_harness_mcp::runtime::DirectoryServer>, trogonai_harness_mcp::runtime::RuntimeError> {
        Ok(vec![trogonai_harness_mcp::runtime::DirectoryServer {
            server: "wire".to_owned(),
            description: Some("echoes".to_owned()),
            tools: 1,
        }])
    }

    async fn search(
        &self,
        _search: trogonai_harness_mcp::runtime::DirectorySearch<'_>,
        _access: trogonai_harness_mcp::runtime::Access<'_>,
    ) -> Result<Vec<trogonai_harness_mcp::runtime::DirectoryTool>, trogonai_harness_mcp::runtime::RuntimeError> {
        Ok(Vec::new())
    }

    async fn describe(
        &self,
        _name: &str,
        _access: trogonai_harness_mcp::runtime::Access<'_>,
    ) -> Result<Option<trogonai_harness_mcp::runtime::DirectoryTool>, trogonai_harness_mcp::runtime::RuntimeError> {
        Ok(None)
    }
}

#[test]
fn exported_acp_prompt_reports_a_brokered_mcp_call_with_its_server_and_original_tool() {
    let provider = ScriptedModel::new(vec![
        call("select", "mcp_select_tool", json!({"name": ECHO})),
        call("echo", ECHO, json!({})),
    ]);
    let broker = Arc::new(BrokeredEcho::default());
    let catalog: Arc<dyn trogonai_harness_mcp::runtime::DynamicToolCatalog> = broker.clone();
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "Registry stores Arc tools on the ACP single-threaded dispatcher"
    )]
    let select: Arc<dyn trogonai_harness_contracts::Tool> =
        Arc::new(trogonai_harness_tools::mcp_meta::McpSelectToolTool::new().selecting(catalog));
    let mut registry = trogonai_harness_tooling::registry::Registry::new();
    registry.register(select).unwrap();
    let (sink, _child, mut handles) = setup_registry(provider, true, None, Some(registry));
    opted_in(&mut handles);
    handles.mcp_broker = Some(broker);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    block_on(turn).unwrap();

    let events: Vec<_> = hook_events_for(&sink, "echo")
        .into_iter()
        .filter(|event| event["type"].as_str().unwrap().starts_with("mcp."))
        .collect();
    assert_eq!(kinds_of(&events), ["mcp.start", "mcp.request", "mcp.end"], "{events:?}");
    for event in &events {
        assert_eq!(event["server"], "wire");
        assert_eq!(event["tool"], "echo_0");
    }
    assert_eq!(events[1]["requestIdKind"], "engine");
    assert_eq!(events[1]["requestId"], BROKERED_ENGINE_HANDLE);
    assert_eq!(events[2]["status"], "success");
}

/// The host owns the MCP connection for a component session, so the trace
/// context has to cross the broker for the server to join the turn's trace.
#[test]
fn a_brokered_mcp_call_carries_its_tool_spans_traceparent_to_the_host() {
    let provider = ScriptedModel::new(vec![
        call("select", "mcp_select_tool", json!({"name": ECHO})),
        call("echo", ECHO, json!({})),
    ]);
    let broker = Arc::new(BrokeredEcho::default());
    let catalog: Arc<dyn trogonai_harness_mcp::runtime::DynamicToolCatalog> = broker.clone();
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "Registry stores Arc tools on the ACP single-threaded dispatcher"
    )]
    let select: Arc<dyn trogonai_harness_contracts::Tool> =
        Arc::new(trogonai_harness_tools::mcp_meta::McpSelectToolTool::new().selecting(catalog));
    let mut registry = trogonai_harness_tooling::registry::Registry::new();
    registry.register(select).unwrap();
    let telemetry = Arc::new(trogonai_harness_telemetry::CapturingTelemetrySink::new());
    let mut host = server_host();
    host.telemetry = Some(telemetry.clone());
    let (sink, _child, mut handles) = setup_with_host(provider, true, None, Some(registry), host);
    opted_in(&mut handles);
    handles.mcp_broker = Some(broker.clone());
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    block_on(turn).unwrap();

    let echo_span = telemetry
        .records()
        .into_iter()
        .find_map(|record| match record {
            trogonai_harness_telemetry::TelemetryRecord::ToolCall(call) if call.tool.as_str() == ECHO => {
                Some(call.span.context)
            }
            _ => None,
        })
        .expect("the echo call's span");
    assert_eq!(
        broker.traceparents.lock().expect("not poisoned").as_slice(),
        [Some(echo_span.traceparent())]
    );
    let keys = broker.idempotency_keys.lock().expect("not poisoned");
    assert!(
        matches!(keys.as_slice(), [Some(key)] if key.len() == 64),
        "the host is given the call's idempotency key: {keys:?}"
    );
}

#[test]
fn exported_acp_prompt_reports_the_request_id_of_an_mcp_call_over_http() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, _child, mut handles) = setup(provider, true, None);
    opted_in(&mut handles);
    block_on(handles.session.mcp.install(Some(LiveMcp::unwatched(runtime_over(
        McpTransport::Http,
        None,
        Protocol::Modern,
    )))));
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    approve(&handles, &permission_question(&sink));
    block_on(turn).unwrap();

    let events = hook_events_for(&sink, "echo");
    let mcp: Vec<_> = events
        .iter()
        .filter(|event| event["type"].as_str().unwrap().starts_with("mcp."))
        .collect();
    let kinds: Vec<_> = mcp.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["mcp.start", "mcp.request", "mcp.end"], "{events:?}");
    assert_eq!(mcp[1]["server"], "wire");
    assert_eq!(mcp[1]["requestIdKind"], "jsonrpc");
    assert!(mcp[1]["requestId"].is_u64(), "{mcp:?}");
}

#[test]
fn exported_acp_prompt_reports_a_dismissed_approval_as_cancelled() {
    let provider = ScriptedModel::new(discovery_calls());
    let (sink, _child, mut handles) = setup(provider, true, None);
    opted_in(&mut handles);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let question = permission_question(&sink);
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"outcome":{"outcome":"cancelled"}})),
        ..Message::default()
    }));
    block_on(turn).unwrap();

    let events = hook_events_for(&sink, "echo");
    let wait_end = events.iter().find(|e| e["type"] == "wait.end").unwrap();
    assert_eq!(wait_end["outcome"], "cancelled", "{events:?}");
    let evaluated = events.iter().find(|e| e["type"] == "permission.end").unwrap();
    assert_eq!(evaluated["decision"], "denied");
    assert!(!kinds_of(&events).contains(&"mcp.start"), "{events:?}");
}

#[test]
fn exported_acp_prompt_reports_mcp_input_waits_with_their_kind_and_outcome() {
    for (params, answer, kind, outcome) in [
        (
            json!({"message":"Confirm echo","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}},"required":["confirmed"]}}),
            json!({"action":"accept","content":{"confirmed":true}}),
            "mcp_form",
            "accepted",
        ),
        (
            json!({"mode":"url","message":"Consent to fixture link","url":"https://example.test/connect"}),
            json!({"action":"accept"}),
            "mcp_url",
            "accepted",
        ),
        (
            json!({"message":"Confirm echo","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}},"required":["confirmed"]}}),
            json!({"action":"decline"}),
            "mcp_form",
            "denied",
        ),
        (
            json!({"mode":"url","message":"Consent to fixture link","url":"https://example.test/connect"}),
            json!({"action":"cancel"}),
            "mcp_url",
            "cancelled",
        ),
    ] {
        let provider = ScriptedModel::new(discovery_calls());
        let (sink, _, mut handles) = setup(provider, true, None);
        opted_in(&mut handles);
        handles.connection.borrow_mut().client_elicitation =
            trogonai_harness_mcp::elicitation::Capabilities { form: true, url: true };
        let child = eliciting_child(params);
        block_on(handles.session.mcp.install(Some(LiveMcp::unwatched(runtime(&child)))));
        let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
        poll_pending(turn.as_mut());
        approve(&handles, &permission_question(&sink));
        poll_pending(turn.as_mut());
        let question = frames(&sink)
            .into_iter()
            .find(|frame| frame["method"] == "elicitation/create")
            .expect("the question reaches the client");
        assert!(handles.outbound.deliver_client_response(&Message {
            id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
            result: Some(answer),
            ..Message::default()
        }));
        let _ = block_on(turn);

        let events = hook_events_for(&sink, "echo");
        let waits: Vec<_> = events
            .iter()
            .filter(|e| e["type"].as_str().unwrap().starts_with("wait."))
            .collect();
        let kinds: Vec<_> = waits.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            ["wait.start", "wait.end", "wait.start", "wait.end"],
            "{kind} {events:?}"
        );
        assert_eq!(waits[2]["kind"], kind, "{events:?}");
        assert_eq!(waits[2]["server"], "wire");
        assert_eq!(waits[3]["requestId"], waits[2]["requestId"]);
        assert_eq!(waits[3]["outcome"], outcome, "{kind} {events:?}");
    }
}

/// A subagent child calls MCP through `mcp_call_tool` for its whole turn, so
/// it reaches tools by name: the step's advertisement belongs to the parent,
/// and a code-mode program's calls were never advertised at all.
#[test]
fn a_subagents_call_reaches_a_session_mcp_tool_nothing_advertised() {
    let (_sink, child, handles) = setup(ScriptedModel::new([]), true, None);
    let tools = crate::prompt::host_tools::ActiveToolSet::for_turn(&handles, None).expect("active tools");
    let turn = crate::prompt::context::AcpContext::new(
        handles.clone(),
        crate::prompt::context::CapturedTurnPolicy::captured_from(&request(&handles)),
    )
    .with_active_tools(&tools);
    assert!(turn.native_mcp_admission.is_some(), "a native session");

    let result = block_on(crate::prompt::mcp_bridge::mcp_call_tool(
        &turn.detached(),
        ECHO,
        "{}",
        trogonai_harness_tooling::OutputLimit { max_bytes: 4096 },
        trogonai_harness_mcp::runtime::CallOptions {
            requests: None,
            cancel_flag: None,
            progress: None,
            input_responder: None,
            continuation: None,
            access: trogonai_harness_mcp::runtime::Access::Unrestricted,
            meta: trogonai_harness_mcp::runtime::CallMeta::default(),
        },
    ))
    .expect("the call can be made");

    assert!(result.is_some(), "the call reached a published tool");
    let wire = tool_calls(&child);
    assert_eq!(wire.len(), 1);
    assert_eq!(wire[0]["params"]["name"], "echo_0");
}

/// Answers a permission question with the option of `kind`.
fn answer(handles: &PromptHandles<OfflineTransport>, question: &Value, kind: &str) {
    let option = question["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["kind"] == kind)
        .unwrap_or_else(|| panic!("no {kind} option: {question}"));
    assert!(handles.outbound.deliver_client_response(&Message {
        id: Some(RequestId::Integer(question["id"].as_i64().unwrap())),
        result: Some(json!({"outcome":{"outcome":"selected","optionId":option["optionId"]}})),
        ..Message::default()
    }));
}

/// Runs a program whose one call is to a tool the rules say to ask about, and
/// answers that question with the option of `kind`.
fn program_call_answered(kind: &str) -> (Collected, ScriptedChild, Arc<ScriptedModel>, Value) {
    let provider = ScriptedModel::new([call(
        "script",
        "run_script",
        json!({ "code": format!("return await mcp.call('{ECHO}', {{}});") }),
    )]);
    let mut host = server_host();
    host.platform = host.platform.with_script_sandbox(Arc::new(ScriptedSandbox::new(vec![
        ScriptedAction::Call(ToolRequest::new(ECHO, "{}")),
        ScriptedAction::ReturnAnswers,
    ])));
    let (sink, child, handles) = setup_with_host(provider.clone(), true, None, None, host);
    handles.session.settings_mut().permission_rules = PermissionRuleSet::new(vec![
        PermissionRule::new("*", "*", PermissionAction::Deny),
        PermissionRule::new("run_script", "*", PermissionAction::Allow),
        PermissionRule::new(ECHO, "*", PermissionAction::Ask),
    ]);
    let mut turn = Box::pin(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles)));
    poll_pending(turn.as_mut());
    let question = permission_question(&sink);
    answer(&handles, &question, kind);
    assert_eq!(
        block_on(turn).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );
    (sink, child, provider, question)
}

#[test]
fn a_program_call_the_rules_ask_about_asks_the_person_and_runs_once_approved() {
    let (sink, child, provider, question) = program_call_answered("allow_once");
    assert_eq!(question["params"]["toolCall"]["toolCallId"], "script:script:1");
    assert_eq!(question["params"]["toolCall"]["rawInput"], json!({}));
    let wire = tool_calls(&child);
    assert_eq!(wire.len(), 1, "the approved call reached the server");
    assert_eq!(wire[0]["params"]["name"], "echo_0");
    let told = format!("{:?}", provider.requests()[1].messages);
    assert!(told.contains(&format!("[run_script made 1 call: {ECHO} ok]")), "{told}");
    assert_eq!(
        inner_card_statuses(&sink),
        ["completed"],
        "the question's card is closed once, as approved"
    );
}

/// The final statuses sent for the program's first call's card.
fn inner_card_statuses(sink: &Collected) -> Vec<String> {
    frames(sink)
        .iter()
        .filter(|frame| frame["params"]["update"]["toolCallId"] == "script:script:1")
        .filter_map(|frame| frame["params"]["update"]["status"].as_str())
        .filter(|status| matches!(*status, "completed" | "failed"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_program_call_the_person_declines_is_refused_to_the_program() {
    let (sink, child, provider, _question) = program_call_answered("reject_once");
    assert!(tool_calls(&child).is_empty(), "nothing reached the server");
    let told = format!("{:?}", provider.requests()[1].messages);
    assert!(
        told.contains(&format!("[run_script made 1 call: {ECHO} refused]")),
        "{told}"
    );
    assert_eq!(inner_card_statuses(&sink), ["failed"]);
}

/// A WebAssembly host's session reaches MCP only through its broker, and its
/// sandbox only from outside. A program's call has to get through the broker
/// all the same.
#[test]
fn a_brokered_session_runs_a_code_mode_program_through_its_broker() {
    let provider = ScriptedModel::new([call(
        "script",
        "run_script",
        json!({ "code": format!("return await mcp.call('{ECHO}', {{}});") }),
    )]);
    let mut host = server_host();
    host.platform = host.platform.with_script_sandbox(Arc::new(ScriptedSandbox::new(vec![
        ScriptedAction::Call(ToolRequest::new(ECHO, "{}")),
        ScriptedAction::ReturnAnswers,
    ])));
    let (_sink, _child, mut handles) = setup_with_host(provider.clone(), true, None, None, host);
    opted_in(&mut handles);
    handles.mcp_broker = Some(Arc::new(BrokeredEcho::default()));
    handles.session.settings_mut().permission_rules =
        PermissionRuleSet::new(vec![PermissionRule::new("*", "*", PermissionAction::Allow)]);

    assert_eq!(
        block_on(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles))).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );

    let told = format!("{:?}", provider.requests()[1].messages);
    assert!(
        told.contains("echoed"),
        "the broker's answer reached the program: {told}"
    );
    assert!(told.contains(&format!("[run_script made 1 call: {ECHO} ok]")), "{told}");
}

/// A brokered session's program browses the catalogue its broker offers, as a
/// native session's browses the runtime's.
#[test]
fn a_brokered_code_mode_lookup_reads_the_broker_directory() {
    let provider = ScriptedModel::new([call(
        "script",
        "run_script",
        json!({ "code": "return await mcp.servers();" }),
    )]);
    let mut host = server_host();
    host.platform = host.platform.with_script_sandbox(Arc::new(ScriptedSandbox::new(vec![
        ScriptedAction::Ask(ScriptRequest::ListServers),
        ScriptedAction::ReturnAnswers,
    ])));
    let (_sink, _child, mut handles) = setup_with_host(provider.clone(), true, None, None, host);
    opted_in(&mut handles);
    handles.mcp_broker = Some(Arc::new(BrokeredEcho::default()));
    handles.session.settings_mut().permission_rules =
        PermissionRuleSet::new(vec![PermissionRule::new("*", "*", PermissionAction::Allow)]);

    assert_eq!(
        block_on(AcpPromptHandler.handle_prompt(handles.clone(), request(&handles))).unwrap(),
        TerminalOutcome::StopReason(StopReason::EndTurn)
    );

    let told = format!("{:?}", provider.requests()[1].messages);
    assert!(
        told.contains("wire") && told.contains("echoes"),
        "the broker's servers reached the program: {told}"
    );
    assert!(!told.contains("refused"), "{told}");
}
