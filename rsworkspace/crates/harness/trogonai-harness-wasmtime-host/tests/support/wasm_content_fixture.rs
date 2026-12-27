use std::collections::{BTreeSet, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use core::trogonstack::trogonai::host_tools::{ImageContent, ResourceContent, RichContent, ToolError, ToolResult};
use core::trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, Definition, LabelArgKind, PermissionTarget, Presentation, Risk,
};
use futures_util::task::AtomicWaker;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, ReadBuf};
use trogonai_harness_contracts::provider::{EventStream, ProviderAdmission, ProviderError, ProviderRequest};
use trogonai_harness_gateway::GatewayProvider;
use trogonai_harness_gateway::model_catalog::CatalogEntry;
use trogonai_harness_host::memory::{ScriptedReply, ScriptedTransport};
use trogonai_harness_session::DecodeLimits;
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::durable_state_codec::decode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::{Credential, Message, ModelId};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeSessionBackend, StoreScope, core,
};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

pub const PROMPT: &str = "Inspect the PNG. Preserve café, 東京, quotes \" and JSON {\"n\":7}.";
pub const FOLLOWUP: &str = "Return the previous JSON unchanged.";
pub const ANSWER: &str = "{\"label\":\"café 東京\",\"lines\":[\"a\\nb\",\"\\\"quoted\\\"\"],\"ok\":true,\"n\":7}";
pub const REASONING: &str = "Inspecting the single pixel, then checking JSON escapes.\n";
pub const PARTIAL: &str = "Partial café 東京 output before failure.\n";
pub const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
// A public, synthetic sentinel; it must appear only in the host authorization header.
const CANARY: &str = "public-fixture-credential-canary-content-acceptance";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    Success,
    RichTool,
    StartRefusal,
    StreamFailure,
}

pub struct Provider {
    gateway: GatewayProvider<Arc<ScriptedTransport>>,
    pub transport: Arc<ScriptedTransport>,
    pub requests: Mutex<Vec<ProviderRequest>>,
    scenario: Scenario,
    tool_calls: Arc<Mutex<Vec<String>>>,
}

impl Provider {
    pub fn new(scenario: Scenario) -> Arc<Self> {
        let first = match scenario {
            Scenario::Success => success(),
            Scenario::RichTool => sse(&[
                json!({"type":"tool-call","toolCallId":"rich-ok","toolName":"fixture_rich_content","input":{"query":"café\n\"東京\""}}),
                json!({"type":"tool-call","toolCallId":"rich-error","toolName":"fixture_rich_error","input":{"query":"café\n\"東京\""}}),
                json!({"type":"finish","finishReason":{"unified":"tool-calls"},"usage":{"inputTokens":{"total":0},"outputTokens":{"total":0}}}),
            ]),
            Scenario::StartRefusal => ScriptedReply::new(400).header("content-type", "application/json").body(
                json!({"error":{"message":format!("fixture request refused {CANARY}")}})
                    .to_string()
                    .as_bytes(),
            ),
            Scenario::StreamFailure => sse(&[
                json!({"type":"text-delta","id":"partial","delta":PARTIAL}),
                json!({"type":"finish","finishReason":{"unified":CANARY}}),
            ]),
        };
        let transport = ScriptedTransport::new().answering(first).answering(success());
        let transport = Arc::new(if scenario == Scenario::RichTool {
            transport.answering(success())
        } else {
            transport
        });
        Arc::new(Self {
            gateway: GatewayProvider::new(transport.clone(), Credential::new(CANARY).unwrap()),
            transport,
            requests: Mutex::new(Vec::new()),
            scenario,
            tool_calls: Arc::default(),
        })
    }

    pub fn assert_requests(&self, scenario: Scenario) {
        let requests = self.requests.lock().unwrap();
        let expected = if scenario == Scenario::RichTool { 3 } else { 2 };
        assert_eq!(
            requests.len(),
            expected,
            "provider request count must match the scripted turn semantics"
        );
        for request in requests.iter() {
            assert_eq!(request.model.as_str(), "rust/test1");
            no_canary(format!("{request:?}").as_bytes());
        }
        let first = &requests[0];
        let users: Vec<_> = first
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| {
                if let Message::User { content, images } = message {
                    Some((index, content, images))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(users.len(), 1);
        assert!(users[0].1.contains(PROMPT));
        assert_eq!(users[0].2.len(), 1);
        let snapshots = first.images.for_message(users[0].0);
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].media_type(), "image/png");
        assert_eq!(snapshots[0].bytes(), png());
        let next = requests.last().unwrap();
        assert!(matches!(next.messages.last(), Some(Message::User { content, images })
                if crate::support::runtime_note::without_note(content) == FOLLOWUP && images.is_empty()));
        if matches!(scenario, Scenario::Success | Scenario::RichTool) {
            let answers: Vec<_> = next
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::Assistant {
                        content: Some(content), ..
                    } => Some(content.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(answers, [ANSWER]);
        }
        let sent = self.transport.sent();
        assert_eq!(sent.len(), expected);
        for request in &sent {
            assert_eq!(request.method.as_str(), "POST");
            assert!(request.url.ends_with("/language-model"));
            assert!(
                request
                    .headers
                    .get("authorization")
                    .is_some_and(|header| header == &format!("Bearer {CANARY}")),
                "the real serializer must inject host authorization"
            );
            no_canary(request.body.as_deref().expect("POST body"));
        }
        let body: Value = serde_json::from_slice(sent[0].body.as_deref().expect("POST body")).unwrap();
        let user = body["prompt"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "user")
            .unwrap();
        let content = user["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert!(content[0]["text"].as_str().unwrap().contains(PROMPT));
        assert_eq!(content[1]["type"], "file");
        assert_eq!(content[1]["mediaType"], "image/png");
        assert_eq!(content[1]["data"]["type"], "data");
        assert_eq!(content[1]["data"]["data"], PNG);
        if scenario == Scenario::RichTool {
            for name in ["fixture_rich_content", "fixture_rich_error"] {
                assert!(first.tools.iter().any(|tool| tool.name.as_str() == name));
            }
            let calls = self.tool_calls.lock().unwrap();
            assert_eq!(calls.as_slice(), ["fixture_rich_content", "fixture_rich_error"]);
            let results: Vec<_> = requests[1]
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::ToolResult {
                        tool_call_id,
                        content,
                        status,
                        memory,
                        ..
                    } => Some((tool_call_id.as_str(), content, status, memory)),
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 2);
            let ok = results.iter().find(|result| result.0 == "rich-ok").unwrap();
            assert_eq!(*ok.2, trogonai_harness_types::ToolStatus::Success);
            assert!(ok.1.contains(ANSWER));
            let memory = ok.3.as_ref().expect("rich result memory");
            assert_eq!(memory.images().len(), 1);
            assert_eq!(memory.images()[0].mime_type, "image/png");
            assert_eq!(memory.images()[0].data, PNG);
            assert_eq!(memory.output_fragments().len(), 2);
            assert!(
                matches!(&memory.output_fragments()[0], trogonai_harness_types::ToolOutputFragment::Json(value) if value.value() == &serde_json::from_str::<Value>(ANSWER).unwrap())
            );
            assert!(
                matches!(&memory.output_fragments()[1], trogonai_harness_types::ToolOutputFragment::LinkedResource(value) if value.uri() == "https://example.com/fixture.json" && value.media_type() == Some("application/json") && value.text() == Some(ANSWER))
            );
            let error = results.iter().find(|result| result.0 == "rich-error").unwrap();
            assert_eq!(*error.2, trogonai_harness_types::ToolStatus::Error);
            assert_eq!(
                serde_json::from_str::<Value>(error.1).unwrap(),
                json!({"code":"fixture_failure","retryable":false})
            );
            let wire: Value = serde_json::from_slice(sent[1].body.as_deref().unwrap()).unwrap();
            let tool_parts: Vec<_> = wire["prompt"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "tool")
                .flat_map(|message| message["content"].as_array().unwrap())
                .collect();
            assert!(tool_parts.iter().any(|part| part["toolCallId"] == "rich-ok"));
            let error = tool_parts
                .iter()
                .find(|part| part["toolCallId"] == "rich-error")
                .unwrap();
            assert_eq!(error["output"]["type"], "error-text");
            assert_eq!(
                serde_json::from_str::<Value>(error["output"]["value"].as_str().unwrap()).unwrap(),
                json!({"code":"fixture_failure","retryable":false})
            );
        }
        self.transport.assert_consumed();
    }
}

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }

    async fn model_catalog(&self) -> Result<Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>, ProviderError> {
        Ok(vec![CatalogEntry {
            id: ModelId::new("rust/test1").unwrap(),
            name: None,
            model_type: "language".into(),
            released: 0,
            has_tool_use: self.scenario == Scenario::RichTool,
            has_reasoning: true,
            reasoning_efforts: vec![],
            supports_fast_mode: false,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            has_vision: true,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 100_000,
            max_tokens: 4096,
            web_search_price: None,
        }])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        no_canary(format!("{request:?}").as_bytes());
        // Auto mode puts the call to the reviewer through this same provider.
        // A cautious verdict leaves it for the person, as these tests expect,
        // and the review is not one of the turns they count.
        if crate::support::automatic_review::is_review(&request) {
            admission
                .admit()
                .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
            return Ok(crate::support::automatic_review::cautious_verdict());
        }
        {
            let mut requests = self.requests.lock().unwrap();
            let expected = if self.scenario == Scenario::RichTool { 3 } else { 2 };
            assert!(
                requests.len() < expected,
                "unexpected provider retry exceeded the fixture request budget"
            );
            requests.push(request.clone());
        }
        self.gateway.stream_admitted(request, admission).await
    }
}

fn success() -> ScriptedReply {
    let split = ANSWER.find(",\"ok\"").unwrap();
    sse(&[
        json!({"type":"reasoning-delta","id":"reason","delta":REASONING}),
        json!({"type":"text-delta","id":"answer","delta":&ANSWER[..split]}),
        json!({"type":"text-delta","id":"answer","delta":&ANSWER[split..]}),
        json!({"type":"finish","finishReason":{"unified":"stop"},"usage":{"inputTokens":{"total":17},"outputTokens":{"total":9,"reasoning":2}}}),
    ])
}

fn sse(events: &[Value]) -> ScriptedReply {
    let wire: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
    ScriptedReply::new(200)
        .header("content-type", "text/event-stream")
        .chunks(wire.as_bytes().chunks(7).map(Bytes::copy_from_slice))
}

pub fn png() -> Vec<u8> {
    trogonai_harness_text::base64::decode(PNG).unwrap()
}

pub fn no_canary(bytes: &[u8]) {
    assert!(
        !bytes.windows(CANARY.len()).any(|window| window == CANARY.as_bytes()),
        "host credential canary escaped its authorization boundary"
    );
}

pub fn stores() -> HostStores {
    HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(
        super::support::native_session_store(),
    )))
}

pub fn scope() -> StoreScope {
    StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap())
}

pub fn host(stores: HostStores, scope: StoreScope, provider: Arc<Provider>, wasi: WasiCtx) -> HostState {
    let capabilities =
        NativeCapabilityOptions::default().with_workspace_info(core::trogonstack::trogonai::workspace::WorkspaceInfo {
            root: "/workspace".into(),
            cwd: "/workspace".into(),
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: true,
            permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
        });
    let mut state = if provider.scenario == Scenario::RichTool {
        HostState::with_stores(
            RichPolicy {
                native: trogonai_harness_wasmtime_host::NativeHostPolicy::new(capabilities),
                calls: provider.tool_calls.clone(),
            },
            stores,
        )
        .with_available_capabilities([
            trogonai_harness_wasmtime_host::Capability::ConfigStore,
            trogonai_harness_wasmtime_host::Capability::PromptHistory,
            trogonai_harness_wasmtime_host::Capability::SessionStore,
            trogonai_harness_wasmtime_host::Capability::ResultStore,
            trogonai_harness_wasmtime_host::Capability::WorkspaceInfo,
            trogonai_harness_wasmtime_host::Capability::ToolCatalog,
            trogonai_harness_wasmtime_host::Capability::ToolCall,
        ])
    } else {
        HostState::native(stores, capabilities)
    };
    *wasmtime_wasi::WasiView::ctx(&mut state).ctx = wasi;
    state
        .with_store_scope(scope)
        .with_provider_service(super::support::host_provider_service(provider))
}

struct RichPolicy {
    native: trogonai_harness_wasmtime_host::NativeHostPolicy,
    calls: Arc<Mutex<Vec<String>>>,
}

impl trogonai_harness_wasmtime_host::HostPolicy for RichPolicy {
    fn config_access(&self) -> Result<(), core::trogonstack::trogonai::config_store::ConfigError> {
        self.native.config_access()
    }
    fn session_access(&self) -> Result<(), core::trogonstack::trogonai::session_store::SessionError> {
        self.native.session_access()
    }
    fn history_access(&self) -> Result<(), core::trogonstack::trogonai::prompt_history::HistoryError> {
        self.native.history_access()
    }
    fn result_store_access(&self) -> Result<(), core::trogonstack::trogonai::result_store::ResultStoreError> {
        self.native.result_store_access()
    }
    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        self.native.workspace_info()
    }
    fn list_tools(
        &self,
    ) -> Result<
        Vec<core::trogonstack::trogonai::host_tools::Definition>,
        core::trogonstack::trogonai::host_tools::ToolError,
    > {
        Ok(["fixture_rich_content", "fixture_rich_error"].into_iter().map(|name| Definition {
            name: name.into(), description: "Return bounded fixture content.".into(),
            input_schema_json: json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"],"additionalProperties":false}).to_string(),
            risk: Risk::ReadOnly, approval_policy: ApprovalPolicy::Standard, permission_target: PermissionTarget::ToolName,
            requires_approval: true, available: true, provider_executed: false, runs_in_parallel: false,
            execution_policy: None, advertised: true, guidance: None, file_mutation: None,
            presentation: Presentation { activity: ActivityKind::Read, action_label: "Reading".into(), completed_action_label: "Read".into(), label_arg_kind: LabelArgKind::None, label_arg_default: "fixture".into() },
        }).collect())
    }
    fn call_tool(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
    ) -> Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>
    {
        no_canary(format!("{request:?}").as_bytes());
        assert!(!request.cancelled);
        assert!(request.turn_id > 0);
        assert_eq!(request.input_byte_length as usize, request.input_json.len());
        assert!(request.max_result_bytes >= 1024);
        assert_eq!(
            serde_json::from_str::<Value>(&request.input_json).unwrap(),
            json!({"query":"café\n\"東京\""})
        );
        let failed = match (request.name.as_str(), request.id.as_str()) {
            ("fixture_rich_content", "rich-ok") => false,
            ("fixture_rich_error", "rich-error") => true,
            _ => return Err(ToolError::InvalidRequest),
        };
        self.calls.lock().unwrap().push(request.name);
        Ok(ToolResult {
            call_id: request.id,
            is_error: failed,
            content: if failed {
                vec![RichContent::Json(
                    json!({"code":"fixture_failure","retryable":false}).to_string(),
                )]
            } else {
                vec![
                    RichContent::Text("Rich fixture text café 東京".into()),
                    RichContent::Json(ANSWER.into()),
                    RichContent::Image(ImageContent {
                        media_type: "image/png".into(),
                        data: png(),
                        alt: Some("single pixel".into()),
                    }),
                    RichContent::LinkedResource(ResourceContent {
                        uri: "https://example.com/fixture.json".into(),
                        media_type: Some("application/json".into()),
                        text: Some(ANSWER.into()),
                    }),
                ]
            },
            spill: None,
            touched_paths: vec![],
            coverage: None,
            read: None,
            usage: None,
            metadata: vec![],
        })
    }
}

pub async fn saved(
    stores: &HostStores,
    scope: &StoreScope,
    session: &str,
    prompts: &[&str],
) -> anyhow::Result<DurableSessionState> {
    let saved = stores
        .sessions
        .session_load(scope, session.to_owned())
        .await
        .map_err(|error| anyhow::anyhow!("session load: {error:?}"))?
        .expect("session must be persisted");
    no_canary(&saved.value);
    let state = decode_state(
        &trogonai_harness_wasmtime_host::durable_state_text(std::str::from_utf8(&saved.value)?),
        DecodeLimits::default(),
    )?;
    no_canary(format!("{state:?}").as_bytes());
    let history = stores
        .history
        .history_recent(scope, "/workspace".into(), 16)
        .await
        .map_err(|error| anyhow::anyhow!("prompt history: {error:?}"))?;
    no_canary(format!("{history:?}").as_bytes());
    assert_eq!(history, prompts, "guest must append prompt text without image payloads");
    Ok(state)
}

pub fn frames(output: &MemoryOutputPipe) -> anyhow::Result<Vec<Value>> {
    let bytes = output.contents();
    no_canary(&bytes);
    Ok(std::str::from_utf8(&bytes)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?)
}

pub fn response<'a>(frames: &'a [Value], id: &str) -> &'a Value {
    frames
        .iter()
        .find(|frame| frame["id"] == id)
        .expect("ACP response required")
}

pub async fn wait(control: &Input, output: &MemoryOutputPipe, id: &str) -> anyhow::Result<Vec<Value>> {
    tokio::time::timeout(crate::support::HANG_GUARD, async {
        loop {
            let frames = frames(output)?;
            control.answer_permissions(&frames);
            if frames.iter().any(|frame| frame["id"] == id) {
                return Ok(frames);
            }
            control.send(json!({"jsonrpc":"2.0","method":"test/tick"}));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("ACP response deadline exceeded"))?
}

#[derive(Clone, Default)]
pub struct Input(Arc<InputState>);

impl Input {
    fn answer_permissions(&self, frames: &[Value]) {
        for frame in frames
            .iter()
            .filter(|frame| frame["method"] == "session/request_permission")
        {
            let id = &frame["id"];
            if !self.0.permissions.lock().unwrap().insert(id.to_string()) {
                continue;
            }
            let option = frame["params"]["options"]
                .as_array()
                .expect("permission options")
                .iter()
                .find(|option| option["kind"] == "allow_once")
                .expect("one-time approval");
            self.send(json!({"jsonrpc":"2.0", "id":id, "result":{"outcome":{"outcome":"selected", "optionId":option["optionId"]}}}));
        }
    }

    pub fn permission_count(&self) -> usize {
        self.0.permissions.lock().unwrap().len()
    }

    pub fn send(&self, frame: Value) {
        let mut bytes = self.0.bytes.lock().unwrap();
        bytes.extend(frame.to_string().bytes());
        bytes.push_back(b'\n');
        drop(bytes);
        self.0.waker.wake();
    }

    pub fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
        self.0.waker.wake();
    }
}

#[derive(Default)]
struct InputState {
    bytes: Mutex<VecDeque<u8>>,
    closed: AtomicBool,
    waker: AtomicWaker,
    permissions: Mutex<BTreeSet<String>>,
}

impl IsTerminal for Input {
    fn is_terminal(&self) -> bool {
        false
    }
}
impl StdinStream for Input {
    fn async_stream(&self) -> Box<dyn AsyncRead + Send + Sync> {
        Box::new(self.clone())
    }
}
impl AsyncRead for Input {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let read = |buffer: &mut ReadBuf<'_>| {
            let mut bytes = self.0.bytes.lock().unwrap();
            let count = bytes.len().min(buffer.remaining());
            buffer.put_slice(&bytes.drain(..count).collect::<Vec<_>>());
            count
        };
        if read(buffer) > 0 || self.0.closed.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(()));
        }
        self.0.waker.register(cx.waker());
        if read(buffer) > 0 || self.0.closed.load(Ordering::SeqCst) {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
}
