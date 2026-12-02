use trogonai_harness_mcp::server_runtime::catalog::DiscoveryState;
use trogonai_harness_mcp::server_runtime::runtime::McpRuntime;

use crate::session_mcp::LiveMcp;

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_mcp::contract::ServerConfig;
use trogonai_harness_mcp::runtime::FeatureAction;
use trogonai_harness_mcp::server_runtime::catalog::{McpTool, ServerState};
use trogonai_harness_mcp::server_runtime::server::McpServer;
use trogonai_harness_mcp::server_runtime::tool_rendering::ContextBound;
use trogonai_harness_types::{ModeId, ToolCallId, TurnId};

use crate::fixture::{Collected, active_session, server_state_writing};
use crate::jsonrpc::RequestId;
use crate::prompt::context::{AcpContext, CapturedTurnPolicy};
use crate::prompt_seam::PromptRequest;

use super::*;
use futures_util::StreamExt;
use trogonai_harness_agent::runtime_deps::NoticeSink;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_mcp::feature_cache::{
    CacheKeyInput, CacheScope, Capability, Freshness, SnapshotMetadata, build_cache_key,
};

fn server_with_tools(name: &str, tools: &[&str]) -> McpServer {
    let mut server = McpServer::configured(ServerConfig {
        name: name.to_owned(),
        ..ServerConfig::default()
    });
    server.state = ServerState::Ready;
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.tools = tools
        .iter()
        .map(|tool| McpTool {
            server_name: name.to_owned(),
            original_name: (*tool).to_owned(),
            prefixed_name: format!("mcp__{name}__{tool}"),
            title: None,
            description: String::new(),
            input_schema_json: "{}".to_owned(),
            output_schema_json: None,
            icons_json: None,
            annotations_json: None,
            metadata_json: None,
            tags: Vec::new(),
            search_text: String::new(),
            server_instructions: None,
        })
        .collect();
    server
}

fn with_runtime(context: &AcpContext<OfflineTransport>, runtime: McpRuntime) {
    futures_executor::block_on(context.handles().session.mcp.install(Some(LiveMcp::unwatched(runtime))));
}

fn dispatched() -> PromptRequest {
    PromptRequest {
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

fn turn() -> (Collected, AcpContext<OfflineTransport>) {
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let context = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()));
    (sink, context)
}

#[test]
fn general_discovery_guidance_reaches_acp_notices_only_when_supported() {
    for enabled in [true, false] {
        let (sink, context) = turn();
        context.handles().connection.borrow_mut().client_notices = enabled;
        let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
        let mut unavailable = server_with_tools("private", &[]);
        unavailable.state = ServerState::Failed;
        unavailable.config.auth = Some(trogonai_harness_mcp::contract::AuthConfig::default());
        runtime.servers.push(unavailable);
        with_runtime(&context, runtime);
        let bound = ContextBound {
            effective_bytes: 65536,
            source: "test",
        };
        let result = futures_executor::block_on(mcp_search_tools(
            &context,
            SearchRequest { text: "", limit: 0 },
            SearchBounds {
                description: bound,
                result: bound,
            },
            Access::Unrestricted,
        ))
        .unwrap();
        assert!(
            result.model_output.contains("Authorization header"),
            "{}",
            result.model_output
        );
        assert!(!result.model_output.contains("/mcp"));
        if let Some(notice) = result.notice {
            futures_executor::block_on(context.push_context(&notice));
        }
        let frames = sink.frames();
        if enabled {
            assert_eq!(frames.len(), 1, "{frames:?}");
            let frame: serde_json::Value = serde_json::from_str(&frames[0]).unwrap();
            assert_eq!(frame["params"]["update"]["sessionUpdate"], "notice");
            assert!(
                frame["params"]["update"]["title"]
                    .as_str()
                    .unwrap()
                    .contains("Authorization header")
            );
        } else {
            assert!(frames.is_empty(), "{frames:?}");
        }
    }
}

#[test]
fn a_turn_s_active_mcp_is_the_same_mcp_its_session_holds() {
    let (_sink, context) = turn();

    let handle = active_mcp(&context);

    assert!(handle.is_same(&context.handles().session.mcp));
}

#[test]
fn a_live_acp_call_publishes_progress_before_its_result() {
    check_live_acp_progress(false);
}

#[test]
fn a_live_acp_call_cancels_after_progress_without_another_dispatch() {
    check_live_acp_progress(true);
}

fn check_live_acp_progress(cancel_after_progress: bool) {
    struct ProgressHttp {
        setup: ScriptedTransport,
        result: std::sync::Mutex<Option<futures_channel::oneshot::Receiver<()>>>,
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl HttpTransport for ProgressHttp {
        async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
            let body: serde_json::Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
            if body["method"] != "tools/call" {
                return self.setup.send(request).await;
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            let id = body["id"].clone();
            let token = body["params"]["_meta"]["progressToken"].clone();
            let update = serde_json::json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":token,"progress":1,"total":2,"message":"ACP indexing in flight"}});
            let progress = format!("event: message\ndata: {update}\n\n").into_bytes();
            let result = format!(
                "event: message\ndata: {}\n\n",
                serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"finished"}]}})
            )
            .into_bytes();
            let release = self.result.lock().unwrap().take().unwrap();
            let stream = futures_util::stream::once(async move { Ok(progress.into()) }).chain(
                futures_util::stream::once(async move {
                    release.await.unwrap();
                    Ok(result.into())
                }),
            );
            Ok(HttpResponse {
                status: 200,
                headers: [("content-type".to_owned(), "text/event-stream".to_owned())].into(),
                body: Box::pin(stream),
            })
        }
    }
    let (release, result) = futures_channel::oneshot::channel();
    let http = Arc::new(ProgressHttp {
            setup: ScriptedTransport::new().answering(ScriptedReply::json(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"progress","version":"1"}}}"#)),
            result: std::sync::Mutex::new(Some(result)),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let client = futures_executor::block_on(trogonai_harness_mcp::legacy_streamable_http::initialize(
        trogonai_harness_mcp::streamable_http::PostSeams {
            http: http.as_ref(),
            clock: &clock,
            timer: &timer,
        },
        trogonai_harness_mcp::legacy_streamable_http::InitializeOptions {
            url: "https://example.test/mcp",
            static_headers: &[],
            request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            request_id: 1,
            limits: trogonai_harness_mcp::streamable_http::ResponseLimits {
                max_response_bytes: 65536,
                max_event_bytes: 8192,
            },
            control: trogonai_harness_mcp::legacy_streamable_http::Control::until(10000),
        },
    ))
    .unwrap()
    .client;
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    let host = Rc::get_mut(&mut state.host).unwrap();
    host.platform = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        host.clock.clone(),
        host.files.clone(),
        http.clone(),
        Arc::new(trogonai_harness_host::NoSecretStore),
        Arc::new(trogonai_harness_host::NoUrlOpener),
    )
    .build();
    state.active_session = Some(active_session());
    let context = AcpContext::new(
        state.prompt_handles().unwrap(),
        CapturedTurnPolicy::captured_from(&dispatched()),
    );
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    let mut server = server_with_tools("docs", &["search"]);
    server.stdio_protocol = trogonai_harness_mcp::protocol_negotiation::Protocol::Legacy;
    server.connection.tool_catalog.metadata = Some(SnapshotMetadata {
        key: build_cache_key(CacheKeyInput {
            server_identity: "docs",
            protocol_version: "2025-06-18",
            capability: Capability::ToolsList,
            normalized_arguments: "{}",
            scope: CacheScope::Public,
            auth_identity: [0; 32],
        }),
        connection_generation: 0,
        catalog_generation: 0,
        fetched_at_ms: 0,
        expires_at_ms: u64::MAX,
        scope: CacheScope::Public,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0; 32],
        subscription: None,
    });
    server.config.transport = trogonai_harness_mcp::contract::McpTransport::Http;
    server.config.url = Some("https://example.test/mcp".to_owned());
    server.connection.transport =
        trogonai_harness_mcp::server_runtime::server::ServerTransport::LegacyHttp(Box::new(client));
    runtime.servers.push(server);
    with_runtime(&context, runtime);
    let cancel = Arc::clone(&context.handles().session.cancel_flag);
    let caller = AcpLiveMcpCaller::new(
        Rc::new(RefCell::new(context)),
        ToolCallId::new("progress-call").unwrap(),
        ToolName::new("mcp__docs__search").unwrap(),
        4096,
        cancel,
    );
    let mut call = Box::pin(caller.call("mcp__docs__search", "{}"));
    futures_executor::block_on(async {
        let first_poll = std::future::Future::poll(
            call.as_mut(),
            &mut std::task::Context::from_waker(futures_util::task::noop_waker_ref()),
        );
        assert!(
            first_poll.is_pending(),
            "{first_poll:?}, frames={:?}, calls={}",
            sink.frames(),
            http.calls.load(Ordering::SeqCst)
        );
        let frames = sink.frames();
        let progress: Vec<serde_json::Value> = frames
            .iter()
            .filter_map(|frame| serde_json::from_str::<serde_json::Value>(frame).ok())
            .filter(|frame| frame.to_string().contains("ACP indexing in flight"))
            .collect();
        assert_eq!(
            progress.len(),
            1,
            "progress must reach the client before release: {frames:?}"
        );
        assert_eq!(progress[0]["params"]["update"]["toolCallId"], "progress-call");
        assert_eq!(http.calls.load(Ordering::SeqCst), 1);
        if cancel_after_progress {
            caller.cancel_flag.store(true, Ordering::Release);
        }
        release.send(()).unwrap();
        let outcome = call.await;
        if cancel_after_progress {
            assert!(outcome.is_err(), "{outcome:?}");
        } else {
            assert!(outcome.unwrap().is_some());
        }
        assert_eq!(
            sink.frames()
                .iter()
                .filter(|frame| frame.contains("ACP indexing in flight"))
                .count(),
            1
        );

        assert_eq!(http.calls.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn mcp_progress_reaches_the_client_as_the_call_s_own_progress_text() {
    let (sink, context) = turn();
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("r-call").expect("valid id"));

    on_mcp_progress(&context, &lifecycle_id, "searching...");

    let frames = sink.frames();
    assert_eq!(1, frames.len(), "one progress line is one frame");
    let sent: serde_json::Value = serde_json::from_str(&frames[0]).expect("a frame is one json object");
    assert_eq!(
        "r-call",
        sent["params"]["update"]["toolCallId"].as_str().expect("a tool call id")
    );
}

#[test]
fn a_name_a_ready_server_publishes_is_a_tool_the_session_has() {
    let (_sink, context) = turn();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers = vec![server_with_tools("docs", &["search"])];
    with_runtime(&context, runtime);

    assert!(futures_executor::block_on(mcp_has_tool(
        &active_mcp(&context),
        "mcp__docs__search",
        Access::Unrestricted,
    )));
    assert!(!futures_executor::block_on(mcp_has_tool(
        &active_mcp(&context),
        "mcp__docs__missing",
        Access::Unrestricted,
    )));
}

#[test]
fn without_a_session_runtime_no_name_is_a_tool_the_session_has() {
    let (_sink, context) = turn();

    assert!(!futures_executor::block_on(mcp_has_tool(
        &active_mcp(&context),
        "mcp__docs__search",
        Access::Unrestricted,
    )));
}

#[test]
fn nothing_is_a_tool_the_session_has_while_discovery_is_still_running() {
    let (_sink, context) = turn();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers = vec![server_with_tools("docs", &["search"])];
    runtime.discovery = DiscoveryState::Loading;
    with_runtime(&context, runtime);

    assert!(!futures_executor::block_on(mcp_has_tool(
        &active_mcp(&context),
        "mcp__docs__search",
        Access::Unrestricted,
    )));
}

#[test]
fn a_disabled_access_grant_has_no_tools() {
    let (_sink, context) = turn();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers = vec![server_with_tools("docs", &["search"])];
    with_runtime(&context, runtime);

    assert!(!futures_executor::block_on(mcp_has_tool(
        &active_mcp(&context),
        "mcp__docs__search",
        Access::Disabled,
    )));
}

#[test]
fn without_a_session_runtime_no_arguments_are_available_to_validate() {
    let (_sink, context) = turn();

    let result = futures_executor::block_on(mcp_validate_tool(
        &context,
        "mcp__docs__search",
        "{}",
        Access::Unrestricted,
    ));

    assert!(matches!(result, Ok(ValidationResult::NotAvailable)));
}

#[test]
fn without_a_session_runtime_there_is_nothing_to_call() {
    let (_sink, context) = turn();
    let options = CallOptions {
        requests: None,
        cancel_flag: None,
        progress: None,
        input_responder: None,
        continuation: None,
        access: Access::Unrestricted,
        meta: trogonai_harness_mcp::runtime::CallMeta::default(),
    };

    let result = futures_executor::block_on(mcp_call_tool(
        &context,
        "mcp__docs__search",
        "{}",
        OutputLimit::DEFAULT,
        options,
    ));

    assert!(matches!(result, Ok(None)));
}

#[test]
fn a_live_acp_caller_without_a_runtime_has_nothing_to_call() {
    let (_sink, context) = turn();
    let cancel = Arc::clone(&context.handles().session.cancel_flag);
    let caller = AcpLiveMcpCaller::new(
        Rc::new(RefCell::new(context)),
        ToolCallId::new("q-call").expect("a call id"),
        ToolName::new("mcp__docs__search").expect("a tool name"),
        1024,
        cancel,
    );
    let result = futures_executor::block_on(caller.call("mcp__docs__search", "{}"))
        .expect("a missing runtime is not a failed call");
    assert!(result.is_none());
}

#[test]
fn without_a_session_runtime_a_search_has_no_runtime_to_search() {
    let (_sink, context) = turn();
    let search = SearchRequest {
        text: "search",
        limit: 10,
    };
    let bounds = SearchBounds {
        description: ContextBound {
            effective_bytes: 4096,
            source: "test",
        },
        result: ContextBound {
            effective_bytes: 65536,
            source: "test",
        },
    };

    let result = futures_executor::block_on(mcp_search_tools(&context, search, bounds, Access::Unrestricted));

    assert!(matches!(result, Err(WithoutMcp::NoRuntime)));
}

#[test]
fn without_a_session_runtime_no_schema_is_available() {
    let (_sink, context) = turn();
    let bounds = SchemaBounds {
        instructions: ContextBound {
            effective_bytes: 4096,
            source: "test",
        },
        schema: ContextBound {
            effective_bytes: 65536,
            source: "test",
        },
    };

    let result = futures_executor::block_on(mcp_tool_schema_json(
        &context,
        "mcp__docs__search",
        bounds,
        Access::Unrestricted,
    ));

    assert!(matches!(result, Ok(None)));
}

#[test]
fn without_a_session_runtime_a_feature_has_no_runtime_to_ask() {
    let (_sink, context) = turn();
    let request = FeatureRequest::new(FeatureAction::ResourceList, "docs");
    let options = FeatureCallOptions::new(65_536);

    let result = futures_executor::block_on(mcp_call_feature(&context, request, options));

    assert!(matches!(result, Err(WithoutMcp::NoRuntime)));
}

#[test]
fn a_feature_request_naming_no_server_this_session_opened_is_unknown() {
    let (_sink, context) = turn();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers = vec![server_with_tools("docs", &["search"])];
    with_runtime(&context, runtime);
    let request = FeatureRequest::new(FeatureAction::ResourceList, "missing");
    let options = FeatureCallOptions::new(65_536);

    let result = futures_executor::block_on(mcp_call_feature(&context, request, options));

    assert!(matches!(result, Err(WithoutMcp::UnknownServer)));
}
