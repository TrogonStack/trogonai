#![allow(clippy::panic, clippy::unwrap_used)]

use std::future::Future;
use std::io::{Cursor, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::pin::Pin;
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink, Reader};
use trogonai_harness_acp::mcp_session_seams::McpSessionSeams;
use trogonai_harness_acp::native_sessions::{McpSeams, NativeSessionBackend};
use trogonai_harness_acp::prompt::host_tools::ActiveToolSet;
use trogonai_harness_acp::prompt_seam::NoPromptHandler;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_acp::server::{ProfileHome, ServerHost, ServerState};
use trogonai_harness_agent::context_contract::{EmptyContextProvider, Registry as ContextRegistry};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_config::{MaxAgentSteps, PromptPolicy};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamProvider};
use trogonai_harness_contracts::{AllowAll, PermissionMode, ToolContext};
use trogonai_harness_gateway::{ChatUrl, GatewayEndpoint, GatewayProvider};
use trogonai_harness_host::{CancelToken, Host, MapEnvironment, NoSecretStore, NoUrlOpener, PrivateStore, Tracer};
use trogonai_harness_host_native::{
    BlockingTimer, NativeFileSystem, NativeHttpTransport, NativeProcessAttach, SystemClock, SystemEntropy,
    open_private_dir,
};
use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::feature_cache::Freshness;
use trogonai_harness_mcp::features::tools::Limits;
use trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic;
use trogonai_harness_mcp::server_runtime::published_tools::NoReservedToolNames;
use trogonai_harness_mcp::server_runtime::server::ServerTransport;
use trogonai_harness_session::durable_state::DurableSessionPreferences;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::resume::LegacyImageRepair;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::{
    Dispatcher as ToolDispatcher, Progress, ProviderRequest as SearchRequest, ProviderResponse, ReadOnlyTools,
    SearchProvider, SearchProviderError, WebSearchPolicy, builtin_mode_set,
};
use trogonai_harness_types::{ImageAttachment, ModelId, ToolCall, ToolCallId, ToolName, ToolStatus};

use super::{Peer, Scratch, Transport, WAIT, fixture, request, transcript, wait_until};
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_contracts::provider::StreamEvent;
use trogonai_harness_types::{FinishReason, Message, ProviderCompletion};

#[derive(Clone, Default)]
struct Frames(Arc<Mutex<Vec<Value>>>);

impl FrameSink for Frames {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(serde_json::from_str(frame).unwrap());
        Ok(())
    }
}

struct HeldInput(Cursor<Vec<u8>>);

#[async_trait(?Send)]
impl AsyncByteSource for HeldInput {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        let count = self.0.read(destination).unwrap();
        if count == 0 {
            std::future::pending().await
        } else {
            count
        }
    }
}

struct UnusedProvider;

#[async_trait]
impl StreamProvider for UnusedProvider {
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        panic!("catalogue dispatch must not invoke a model")
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/fixture1").unwrap()])
    }
}

#[derive(Debug)]
struct Migration;

#[async_trait]
impl MigrationSettings for Migration {
    async fn for_workspace(&self, _: &trogonai_harness_session::layout::WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap())
    }
}

struct UnusedImages;

#[async_trait(?Send)]
impl LegacyImageRepair for UnusedImages {
    async fn capture(&self, _: &Path, _: &ImageAttachment) -> Result<ImageAttachment, SnapshotUnavailableError> {
        panic!("a new catalogue-only session has no images to migrate")
    }

    async fn discard(&self, _: &str) {}
}

#[derive(Default)]
struct UnusedSearch(WebSearchPolicy);

#[async_trait]
impl SearchProvider for UnusedSearch {
    fn policy(&self) -> &WebSearchPolicy {
        &self.0
    }

    async fn execute(
        &self,
        _: SearchRequest,
        _: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        panic!("catalogue dispatch must not invoke web search")
    }
}

fn drive<F: Future>(mut future: Pin<&mut F>, phase: &str) -> F::Output {
    let deadline = Instant::now() + WAIT;
    let mut task = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(answer) = future.as_mut().poll(&mut task) {
            return answer;
        }
        assert!(Instant::now() < deadline, "native catalogue phase timed out: {phase}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn initialized_native_session(scratch: &Scratch, transport: Transport, url: &str) -> ServerState<NativeHttpTransport> {
    std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    let clock = Arc::new(SystemClock::new());
    let timer = Arc::new(BlockingTimer);
    let entropy = Arc::new(SystemEntropy::open().unwrap());
    let files = Arc::new(NativeFileSystem::new());
    let http = Arc::new(NativeHttpTransport::new());
    let profile = PrivateStore::new(open_private_dir(&scratch.0).unwrap());
    let secrets = Arc::new(NoSecretStore);
    let platform = Host::builder(
        trogonai_harness_host::Capabilities::current(),
        clock.clone(),
        files.clone(),
        http.clone(),
        secrets.clone(),
        Arc::new(NoUrlOpener),
    )
    .with_working_directory(&scratch.0)
    .build();
    let host = ServerHost {
        clock: clock.clone(),
        timer: timer.clone(),
        entropy: entropy.clone(),
        files,
        environment: Arc::new(MapEnvironment::new()),
        cancel: CancelToken::new(),
        tracer: Arc::new(Tracer::disabled()),
        home: Some(ProfileHome {
            store: profile.clone(),
            path: scratch.0.clone(),
            actual_home: Some(scratch.0.clone()),
        }),
        search: Arc::new(UnusedSearch::default()),
        log_options: Default::default(),
        platform,
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            clock.clone(),
            timer.clone(),
            trogonai_harness_acp::server::current_target_os(),
        )),
        login_shell: None,
        usage_ledger: None,
        language: None,
        contract_checker: None,
        telemetry: None,
    };
    let cfg = LaunchConfig::new(
        ModelId::new("rust/fixture1").unwrap(),
        MaxAgentSteps::Unbounded,
        0,
        ChatUrl::of(&GatewayEndpoint::production()),
        "/models",
        GatewayProvider::new(NativeHttpTransport::new(), ResolvedCredential::unresolved()),
        Box::new(NoSecretStore),
        PromptPolicy::new("catalogue refresh regression"),
        ContextRegistry::new(Arc::new(EmptyContextProvider)),
        builtin_mode_set(ReadOnlyTools::none()),
        64,
        65_536,
        2_000,
        4_096,
        OutputLimit::DEFAULT,
        OutputLimit::DEFAULT,
        8,
    )
    .with_stream_provider(Arc::new(UnusedProvider))
    .with_home_override(scratch.0.clone())
    .with_workspace_root_override(scratch.0.clone())
    .with_model_override(ModelId::new("rust/fixture1").unwrap());
    let backend = Rc::new(NativeSessionBackend::new(
        Arc::new(Migration),
        Box::new(UnusedImages),
        McpSeams {
            attach: Box::new(NativeProcessAttach::new()),
            http: http.clone(),
            session: Rc::new(McpSessionSeams {
                authorizer: Authorizer::new(http, clock.clone(), timer.clone(), entropy),
                credentials: CredentialStore::new(profile, secrets, clock, timer),
                credential_budget: WAIT,
                limits: Limits::default(),
                app_version: "fixture".to_owned(),
            }),
            reserved: Box::new(NoReservedToolNames),
            diagnostic: Box::new(BareProtocolDiagnostic),
        },
    ));
    let frames = Frames::default();
    let mut state = ServerState::new(cfg, Box::new(frames.clone()), host);
    let input = [
        request(1, "initialize", json!({"protocolVersion":1})),
        request(
            2,
            "session/new",
            json!({"cwd":scratch.0,"mcpServers":[{"name":"wire","type":transport.name(),"url":url,"headers":[]}]}),
        ),
    ]
    .iter()
    .map(|frame| format!("{frame}\n"))
    .collect::<String>();
    let mut serving = Box::pin(state.serve_async(
        Reader::new(HeldInput(Cursor::new(input.into_bytes()))),
        backend,
        Rc::new(NoPromptHandler),
    ));
    let mut task = Context::from_waker(Waker::noop());
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(serving.as_mut().poll(&mut task).is_pending(), "the input remains open");
        if let Some(opened) = frames.0.lock().unwrap().iter().find(|frame| frame["id"] == 2) {
            assert!(opened.get("error").is_none(), "native session setup: {opened}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native session/new must finish: {:?}",
            frames.0.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(serving);
    assert!(state.initialized());
    assert!(state.active_session.is_some());
    state
}

fn assert_transport(state: &ServerState<NativeHttpTransport>, transport: Transport) -> u64 {
    let session = state.active_session.as_ref().unwrap();
    let mut guard = block_on(session.mcp.lock());
    let live = guard.live().unwrap();
    assert_eq!(live.runtime.servers.len(), 1);
    let server = &live.runtime.servers[0];
    assert_eq!(
        server.state,
        trogonai_harness_mcp::server_runtime::catalog::ServerState::Ready
    );
    assert_eq!(
        server.connection.negotiated_protocol_version,
        match transport {
            Transport::Http => "2025-11-25",
            Transport::Sse => "2024-11-05",
            Transport::Stdio => unreachable!(),
        }
    );
    assert!(
        match transport {
            Transport::Http => matches!(server.connection.transport, ServerTransport::LegacyHttp(_)),
            Transport::Sse => matches!(server.connection.transport, ServerTransport::LegacySse(_)),
            Transport::Stdio => unreachable!(),
        },
        "the original live legacy transport must be retained"
    );
    let metadata = server.connection.tool_catalog.metadata.as_ref().unwrap();
    assert_ne!(metadata.freshness, Freshness::Refreshing);
    server.connection_generation
}

fn retained_refresh(transport: Transport) {
    let scratch = Scratch::new();
    let log = scratch.0.join("retained-refresh.jsonl");
    let release = scratch.0.join("release-original-fetch");
    let mut fixture_peer = Peer::spawn(
        Command::new("python3")
            .arg(fixture())
            .arg(transport.name())
            .arg(&log)
            .env("TROGONAI_AGENT_MCP_FIXTURE_REFRESH_RELEASE", &release),
    );
    let announced = fixture_peer.frames.recv_timeout(WAIT).unwrap();
    let mut state = initialized_native_session(&scratch, transport, announced["url"].as_str().unwrap());
    let generation = assert_transport(&state, transport);
    let handles = state.prompt_handles().unwrap();
    let session_id = handles.session.session_id.clone();
    let retained_mcp = handles.session.mcp.clone();
    let active = ActiveToolSet::for_turn(&handles, None).unwrap();
    let name = ToolName::new("mcp_select_tool").unwrap();
    assert!(active.registry.get(&name).is_some());
    let dispatcher = ToolDispatcher::new(active.registry, Arc::new(AllowAll));
    let context = ToolContext {
        host: handles.host.tool_host(),
        session_id: session_id.clone(),
        call_id: ToolCallId::new("cancel-refresh").unwrap(),
        mode: PermissionMode::Ask,
        workspace_roots: vec![scratch.0.clone()],
        home: Some(scratch.0.clone()),
        tool_result_store: None,
        cancel: CancelToken::new(),
        trace_parent: None,
    };
    let call = ToolCall::local(
        context.call_id.clone(),
        name.clone(),
        json!({"name":"mcp_wire_echo_0"}).to_string(),
    );
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &context));
    let mut task = Context::from_waker(Waker::noop());
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(
            dispatch.as_mut().poll(&mut task).is_pending(),
            "the original fetch must be pending before cancellation"
        );
        if transcript(&log)
            .iter()
            .any(|frame| frame["fixture"] == "retained-refresh-pending")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the actual registered metatool must enter tools/list refresh"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "tools/list")
            .count(),
        2
    );
    context.cancel.cancel();
    let after_cancel = dispatch.as_mut().poll(&mut task);
    let settled_before_release = after_cancel.is_ready();
    assert!(!handles.session.cancel_token.is_cancelled());
    assert!(handles.session.mcp.is_same(&retained_mcp));
    assert!(fixture_peer.child.try_wait().unwrap().is_none());
    assert!(!release.exists());
    std::fs::write(&release, b"release").unwrap();
    let cancelled = match after_cancel {
        Poll::Ready(answer) => answer,
        Poll::Pending => drive(dispatch.as_mut(), "settle original fetch after cancellation"),
    };
    assert_eq!(cancelled.status, ToolStatus::Cancelled);
    assert!(cancelled.observations.is_none());
    wait_until(
        "the fixture to release the retained refresh",
        &[fixture_peer.watch()],
        || {
            transcript(&log)
                .iter()
                .any(|frame| frame["fixture"] == "retained-refresh-released")
        },
    );
    let retry = ToolContext {
        host: handles.host.tool_host(),
        session_id: session_id.clone(),
        call_id: ToolCallId::new("retry-refresh").unwrap(),
        mode: PermissionMode::Ask,
        workspace_roots: vec![scratch.0.clone()],
        home: Some(scratch.0.clone()),
        tool_result_store: None,
        cancel: CancelToken::new(),
        trace_parent: None,
    };
    assert_eq!(retry.session_id, session_id);
    let retry_call = ToolCall::local(retry.call_id.clone(), name, call.arguments_json.clone());
    let mut retry_dispatch = Box::pin(dispatcher.dispatch(&retry_call, &retry));
    let result = drive(retry_dispatch.as_mut(), "same-session fresh-token retry");
    assert_eq!(
        result.status,
        ToolStatus::Success,
        "NATIVE_CATALOGUE_CANCEL_POISONED_RETAINED_SESSION: {result:?}"
    );
    let selected = result
        .observations
        .as_ref()
        .unwrap()
        .selected_dynamic_tool
        .as_ref()
        .unwrap();
    let schema: Value = serde_json::from_str(&selected.schema_json).unwrap();
    assert_eq!(
        schema["inputSchema"]["properties"]["revision"]["const"], 3,
        "retry must publish the changed schema from another actual tools/list fetch"
    );
    assert!(selected.binding.is_some());
    assert!(
        !settled_before_release,
        "default catalogue cancellation must settle the original started fetch before returning"
    );
    assert_eq!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "tools/list")
            .count(),
        3
    );
    assert_eq!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "initialize")
            .count(),
        1
    );
    assert_eq!(assert_transport(&state, transport), generation);
    assert!(state.active_session.as_ref().unwrap().mcp.is_same(&retained_mcp));
    assert!(fixture_peer.child.try_wait().unwrap().is_none());
    drop(retry_dispatch);
    drop(dispatch);
    drop(dispatcher);
    drop(handles);
    drop(retained_mcp);
    drive(Box::pin(state.close_active_session()).as_mut(), "native session close").unwrap();
}

#[test]
fn actual_native_http_catalogue_cancellation_settles_and_retries_on_the_retained_session() {
    retained_refresh(Transport::Http);
}

#[test]
fn actual_native_sse_catalogue_cancellation_settles_and_retries_on_the_retained_session() {
    retained_refresh(Transport::Sse);
}

#[derive(Clone, Copy)]
enum NativeRefreshFailure {
    SessionCancel,
    FetchError,
}

fn refresh_metadata(state: &ServerState<NativeHttpTransport>) -> trogonai_harness_mcp::feature_cache::SnapshotMetadata {
    let session = state.active_session.as_ref().unwrap();
    let mut guard = block_on(session.mcp.lock());
    guard.live().unwrap().runtime.servers[0]
        .connection
        .tool_catalog
        .metadata
        .unwrap()
}

fn assert_selected_revision(result: &trogonai_harness_tooling::dispatch::DispatchOutcome, revision: u64) {
    assert_eq!(result.status, ToolStatus::Success, "{result:?}");
    let selected = result
        .observations
        .as_ref()
        .unwrap()
        .selected_dynamic_tool
        .as_ref()
        .unwrap();
    let schema: Value = serde_json::from_str(&selected.schema_json).unwrap();
    assert_eq!(schema["inputSchema"]["properties"]["revision"]["const"], revision);
    assert!(selected.binding.is_some());
}

#[expect(
    clippy::too_many_lines,
    reason = "keeps the gated native owner, failure and retained-state controls in one journey"
)]
fn native_refresh_failure(transport: Transport, failure: NativeRefreshFailure) {
    let scratch = Scratch::new();
    let log = scratch.0.join("refresh-failure.jsonl");
    let release = scratch.0.join("release-failed-fetch");
    let mut command = Command::new("python3");
    command
        .arg(fixture())
        .arg(transport.name())
        .arg(&log)
        .env("TROGONAI_AGENT_MCP_FIXTURE_REFRESH_RELEASE", &release)
        .env_remove("TROGONAI_AGENT_MCP_FIXTURE_REFRESH_ERROR");
    if matches!(failure, NativeRefreshFailure::FetchError) {
        command.env("TROGONAI_AGENT_MCP_FIXTURE_REFRESH_ERROR", "1");
    }
    let mut fixture_peer = Peer::spawn(&mut command);
    let announced = fixture_peer.frames.recv_timeout(WAIT).unwrap();
    let mut state = initialized_native_session(&scratch, transport, announced["url"].as_str().unwrap());
    let generation = assert_transport(&state, transport);
    let original = refresh_metadata(&state);
    let handles = state.prompt_handles().unwrap();
    let session_id = handles.session.session_id.clone();
    let retained_mcp = handles.session.mcp.clone();
    let independent_cancel = CancelToken::new();
    let active = ActiveToolSet::for_turn(&handles, None).unwrap();
    let name = ToolName::new("mcp_select_tool").unwrap();
    assert!(active.registry.get(&name).is_some());
    let dispatcher = ToolDispatcher::new(active.registry, Arc::new(AllowAll));
    let context = ToolContext {
        host: handles.host.tool_host(),
        session_id: session_id.clone(),
        call_id: ToolCallId::new("native-failed-refresh").unwrap(),
        mode: PermissionMode::Ask,
        workspace_roots: vec![scratch.0.clone()],
        home: Some(scratch.0.clone()),
        tool_result_store: None,
        cancel: match failure {
            NativeRefreshFailure::SessionCancel => handles.session.cancel_token.clone(),
            NativeRefreshFailure::FetchError => independent_cancel.clone(),
        },
        trace_parent: None,
    };
    assert!(Arc::ptr_eq(
        handles.session.cancel_token.as_flag(),
        &handles.session.cancel_flag,
    ));
    assert!(!Arc::ptr_eq(
        handles.session.cancel_token.as_flag(),
        independent_cancel.as_flag(),
    ));
    assert!(!handles.session.cancel_token.is_cancelled());
    let call = ToolCall::local(
        context.call_id.clone(),
        name.clone(),
        json!({"name":"mcp_wire_echo_0"}).to_string(),
    );
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &context));
    let mut task = Context::from_waker(Waker::noop());
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(dispatch.as_mut().poll(&mut task).is_pending());
        if transcript(&log)
            .iter()
            .any(|frame| frame["fixture"] == "retained-refresh-pending")
        {
            break;
        }
        assert!(Instant::now() < deadline, "actual tools/list must reach the gate");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!release.exists());
    assert!(!context.cancel.is_cancelled());
    if matches!(failure, NativeRefreshFailure::SessionCancel) {
        state.handle_cancel();
        assert!(handles.session.cancel_token.is_cancelled());
        assert!(context.cancel.is_cancelled());
        assert!(handles.session.cancel_flag.load(std::sync::atomic::Ordering::Acquire));
    }
    assert!(!independent_cancel.is_cancelled());
    assert!(fixture_peer.child.try_wait().unwrap().is_none());
    std::fs::write(&release, b"release").unwrap();
    let result = drive(dispatch.as_mut(), "settle native failed refresh");
    wait_until(
        "the fixture to release the retained refresh",
        &[fixture_peer.watch()],
        || {
            transcript(&log)
                .iter()
                .any(|frame| frame["fixture"] == "retained-refresh-released")
        },
    );
    match failure {
        NativeRefreshFailure::SessionCancel => {
            assert_eq!(result.status, ToolStatus::Cancelled);
            assert!(result.observations.is_none());
        }
        NativeRefreshFailure::FetchError => {
            assert_selected_revision(&result, 1);
            assert!(!handles.session.cancel_token.is_cancelled());
            assert!(
                transcript(&log)
                    .iter()
                    .any(|frame| frame["fixture"] == "retained-refresh-error")
            );
        }
    }
    assert!(handles.session.mcp.is_same(&retained_mcp));
    assert_eq!(state.active_session.as_ref().unwrap().session_id, session_id);
    let failed = refresh_metadata(&state);
    assert_ne!(
        failed.freshness,
        Freshness::Refreshing,
        "NATIVE_REFRESH_FAILURE_LEFT_IN_FLIGHT: {failed:?}"
    );
    assert_eq!(assert_transport(&state, transport), generation);
    assert_eq!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "tools/list")
            .count(),
        2
    );
    if matches!(failure, NativeRefreshFailure::FetchError) {
        assert_eq!(failed.freshness, Freshness::FailedRefresh);
        assert_eq!(failed.key, original.key);
        assert_eq!(failed.content_digest, original.content_digest);
        assert_eq!(failed.connection_generation, original.connection_generation);
        assert_eq!(failed.catalog_generation, original.catalog_generation);
        assert!(failed.refresh_attempt > original.refresh_attempt);
        assert!(failed.retry_at_ms > original.retry_at_ms);
        wait_until("the failed refresh retry time", &[], || {
            let now = trogonai_harness_mcp::streamable_http::now_ms(handles.host.clock.as_ref());
            u64::try_from(now).is_ok_and(|now| now >= failed.retry_at_ms)
        });
        let retry = ToolContext {
            call_id: ToolCallId::new("native-recovered-refresh").unwrap(),
            cancel: CancelToken::new(),
            trace_parent: None,
            host: handles.host.tool_host(),
            session_id: session_id.clone(),
            mode: PermissionMode::Ask,
            workspace_roots: vec![scratch.0.clone()],
            home: Some(scratch.0.clone()),
            tool_result_store: None,
        };
        let retry_call = ToolCall::local(retry.call_id.clone(), name, call.arguments_json.clone());
        let mut retry_dispatch = Box::pin(dispatcher.dispatch(&retry_call, &retry));
        let recovered = drive(
            retry_dispatch.as_mut(),
            "native fetch-error retry after recorded backoff",
        );
        assert_selected_revision(&recovered, 3);
        assert_eq!(assert_transport(&state, transport), generation);
        assert!(handles.session.mcp.is_same(&retained_mcp));
        assert_eq!(state.active_session.as_ref().unwrap().session_id, session_id);
        assert_eq!(
            transcript(&log)
                .iter()
                .filter(|frame| frame["method"] == "tools/list")
                .count(),
            3
        );
        let refreshed = refresh_metadata(&state);
        assert_eq!(refreshed.freshness, Freshness::Fresh);
        assert_eq!(refreshed.retry_at_ms, 0);
        assert_eq!(refreshed.refresh_attempt, 0);
        assert_eq!(refreshed.key, original.key);
        assert_eq!(refreshed.connection_generation, original.connection_generation);
        assert!(refreshed.catalog_generation > original.catalog_generation);
    }
    assert!(!independent_cancel.is_cancelled());
    assert_eq!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "initialize")
            .count(),
        1
    );
    assert!(fixture_peer.child.try_wait().unwrap().is_none());
    drop(dispatch);
    drop(dispatcher);
    drop(handles);
    drop(retained_mcp);
    drive(
        Box::pin(state.close_active_session()).as_mut(),
        "native failure session close",
    )
    .unwrap();
}

#[test]
fn actual_native_http_session_cancel_settles_started_catalogue_refresh_bookkeeping() {
    native_refresh_failure(Transport::Http, NativeRefreshFailure::SessionCancel);
}

#[test]
fn actual_native_sse_session_cancel_settles_started_catalogue_refresh_bookkeeping() {
    native_refresh_failure(Transport::Sse, NativeRefreshFailure::SessionCancel);
}

#[test]
fn actual_native_http_fetch_error_preserves_snapshot_and_recovers_after_recorded_backoff() {
    native_refresh_failure(Transport::Http, NativeRefreshFailure::FetchError);
}

#[test]
fn actual_native_sse_fetch_error_preserves_snapshot_and_recovers_after_recorded_backoff() {
    native_refresh_failure(Transport::Sse, NativeRefreshFailure::FetchError);
}

#[derive(Clone, Default)]
struct WireInput(Arc<Mutex<std::collections::VecDeque<u8>>>);

impl WireInput {
    fn send(&self, frame: &Value) {
        self.0.lock().unwrap().extend(format!("{frame}\n").bytes());
    }
}

#[async_trait(?Send)]
impl AsyncByteSource for WireInput {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        std::future::poll_fn(|_| {
            let mut bytes = self.0.lock().unwrap();
            if bytes.is_empty() {
                return Poll::Pending;
            }
            let count = destination.len().min(bytes.len());
            for byte in &mut destination[..count] {
                *byte = bytes.pop_front().unwrap();
            }
            Poll::Ready(count)
        })
        .await
    }
}

#[derive(Default)]
struct WireRecoveryProvider {
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for WireRecoveryProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let mut requests = self.requests.lock().unwrap();
        let step = requests.len();
        assert!(step < 3, "wire recovery requested an unscripted provider step");
        assert!(request.tools.iter().any(|tool| tool.name.as_str() == "mcp_select_tool"));
        if step == 1 {
            assert!(
                !request.messages.iter().any(|message| matches!(message,
                    Message::ToolResult { tool_call_id, status: ToolStatus::Success, .. }
                    if tool_call_id.as_str() == "wire-cancel-select"
                )),
                "the cancelled prompt must not publish a successful selection"
            );
        }
        let completion = if step < 2 {
            assert!(request.selected_dynamic.is_empty());
            ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new(if step == 0 {
                        "wire-cancel-select"
                    } else {
                        "wire-retry-select"
                    })
                    .unwrap(),
                    ToolName::new("mcp_select_tool").unwrap(),
                    json!({"name":"mcp_wire_echo_0"}).to_string(),
                )],
                finish_reason: Some(FinishReason::ToolCalls),
                ..ProviderCompletion::default()
            }
        } else {
            assert!(
                request.messages.iter().any(|message| matches!(message,
                    Message::ToolResult { tool_call_id, tool_name, status: ToolStatus::Success, .. }
                    if tool_call_id.as_str() == "wire-retry-select" && tool_name.as_str() == "mcp_select_tool"
                )),
                "the second prompt must receive its actual successful selection result"
            );
            assert_eq!(request.selected_dynamic.len(), 1);
            let selected = &request.selected_dynamic[0];
            assert_eq!(selected.name.as_str(), "mcp_wire_echo_0");
            assert_eq!(selected.input_schema["properties"]["revision"]["const"], 3);
            assert!(selected.mcp_binding.is_some());
            ProviderCompletion {
                content: Some("wire-native-recovered".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            }
        };
        requests.push(request);
        Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
            Box::new(completion),
        ))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/fixture1").unwrap()])
    }
}

fn poll_wire_until<F: Future>(mut serving: Pin<&mut F>, phase: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    let mut task = Context::from_waker(Waker::noop());
    loop {
        assert!(
            serving.as_mut().poll(&mut task).is_pending(),
            "wire connection ended during {phase}"
        );
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "wire phase timed out: {phase}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wire_response(frames: &Frames, id: u64) -> Option<Value> {
    frames
        .0
        .lock()
        .unwrap()
        .iter()
        .find(|frame| frame["id"] == id && frame.get("method").is_none())
        .cloned()
}

fn native_transport_identity(mcp: &trogonai_harness_acp::session_mcp::SessionMcp) -> *const () {
    let mut guard = block_on(mcp.lock());
    let live = guard.live().unwrap();
    match &live.runtime.servers[0].connection.transport {
        ServerTransport::LegacyHttp(client) => std::ptr::from_ref(client.as_ref()).cast(),
        ServerTransport::LegacySse(connection) => std::ptr::from_ref(connection.as_ref()).cast(),
        other => panic!("expected retained legacy transport, got {other:?}"),
    }
}

fn native_wire_cancel_recovery(transport: Transport) {
    let scratch = Scratch::new();
    std::fs::create_dir(scratch.0.join(".trogonai-agent")).unwrap();
    std::fs::set_permissions(
        scratch.0.join(".trogonai-agent"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    super::private_json(
        &scratch.0.join(".trogonai-agent/settings.json"),
        // The catalog refresh this gates must come from the model's own search, after its
        // first request, so nothing is offered up front.
        &json!({"session_titles":false,"context_limits":{"mcp_upfront_schema_bytes":0}}),
    );
    let log = scratch.0.join("wire-cancel-recovery.jsonl");
    let release = scratch.0.join("release-wire-refresh");
    let mut fixture_peer = Peer::spawn(
        Command::new("python3")
            .arg(fixture())
            .arg(transport.name())
            .arg(&log)
            .env("TROGONAI_AGENT_MCP_FIXTURE_REFRESH_RELEASE", &release)
            .env_remove("TROGONAI_AGENT_MCP_FIXTURE_REFRESH_ERROR"),
    );
    let announced = fixture_peer.frames.recv_timeout(WAIT).unwrap();
    let provider = Arc::new(WireRecoveryProvider::default());
    let (mut state, backend, frames) = initialized_wire_native_session(
        &scratch,
        transport,
        announced["url"].as_str().unwrap(),
        provider.clone(),
    );
    let generation = assert_transport(&state, transport);
    let original = refresh_metadata(&state);
    let handles = state.prompt_handles().unwrap();
    assert_eq!(
        handles.session.settings().agent_step_limit,
        MaxAgentSteps::from_count(4)
    );
    assert!(!handles.connection.borrow().session_titles);
    let session_id = handles.session.session_id.clone();
    let retained_mcp = handles.session.mcp.clone();
    let transport_identity = native_transport_identity(&retained_mcp);
    let retained_runtime = handles.session.runtime.clone();
    let retained_flag = handles.session.cancel_token.as_flag().clone();
    assert!(Arc::ptr_eq(&retained_flag, &handles.session.cancel_flag));
    assert!(!handles.session.cancel_token.is_cancelled());
    let input = WireInput::default();
    input.send(&request(3, "session/prompt", json!({"sessionId":session_id.as_str(),"prompt":[{"type":"text","text":"Select the exact known read-only mcp_wire_echo_0 metadata."}]})));
    let mut serving = Box::pin(state.serve_async(Reader::new(input.clone()), backend, Rc::new(AcpPromptHandler)));
    poll_wire_until(serving.as_mut(), "native tools/list gate", || {
        transcript(&log)
            .iter()
            .any(|frame| frame["fixture"] == "retained-refresh-pending")
    });
    assert!(wire_response(&frames, 3).is_none());
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(!release.exists());
    assert!(!handles.session.cancel_token.is_cancelled());
    input.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session_id.as_str()}}));
    poll_wire_until(serving.as_mut(), "real session/cancel reaches native owner", || {
        handles.session.cancel_token.is_cancelled()
    });
    assert!(handles.session.cancel_token.is_cancelled());
    assert!(retained_flag.load(std::sync::atomic::Ordering::Acquire));
    assert!(fixture_peer.child.try_wait().unwrap().is_none());
    std::fs::write(&release, b"release").unwrap();
    poll_wire_until(
        serving.as_mut(),
        "old prompt settlement and released native fetch",
        || {
            wire_response(&frames, 3).is_some()
                && transcript(&log)
                    .iter()
                    .any(|frame| frame["fixture"] == "retained-refresh-released")
        },
    );
    let old_prompt = wire_response(&frames, 3).unwrap();
    assert!(old_prompt.get("error").is_none(), "{old_prompt}");
    assert_eq!(old_prompt["result"]["stopReason"], "cancelled");
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(handles.session.cancel_token.is_cancelled());
    let settled = {
        let mut guard = block_on(retained_mcp.lock());
        guard.live().unwrap().runtime.servers[0]
            .connection
            .tool_catalog
            .metadata
            .unwrap()
    };
    assert_ne!(settled.freshness, Freshness::Refreshing);
    assert_eq!(native_transport_identity(&retained_mcp), transport_identity);
    assert_eq!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "tools/list")
            .count(),
        2
    );
    wait_until("the settled refresh retry time", &[], || {
        let now = trogonai_harness_mcp::streamable_http::now_ms(handles.host.clock.as_ref());
        u64::try_from(now).is_ok_and(|now| now >= settled.retry_at_ms)
    });
    input.send(&request(5, "session/prompt", json!({"sessionId":session_id.as_str(),"prompt":[{"type":"text","text":"Select the same known read-only metadata again and finish."}]})));
    poll_wire_until(serving.as_mut(), "next prompt on retained native owner", || {
        wire_response(&frames, 5).is_some()
    });
    let recovered = wire_response(&frames, 5).unwrap();
    assert!(recovered.get("error").is_none(), "{recovered}");
    assert_eq!(recovered["result"]["stopReason"], "end_turn");
    assert_eq!(provider.requests.lock().unwrap().len(), 3);
    assert!(!handles.session.cancel_token.is_cancelled());
    assert!(!retained_flag.load(std::sync::atomic::Ordering::Acquire));
    drop(serving);
    assert!(state.active_prompt.is_none());
    let active = state.active_session.as_ref().unwrap();
    assert_eq!(active.session_id, session_id);
    assert!(active.mcp.is_same(&retained_mcp));
    assert!(std::ptr::eq(&*active.runtime.borrow(), &*retained_runtime.borrow()));
    assert!(Arc::ptr_eq(active.cancel_token.as_flag(), &retained_flag));
    assert!(Arc::ptr_eq(&active.cancel_flag, &retained_flag));
    assert_eq!(assert_transport(&state, transport), generation);
    assert_eq!(native_transport_identity(&retained_mcp), transport_identity);
    let refreshed = refresh_metadata(&state);
    assert_eq!(refreshed.freshness, Freshness::Fresh);
    assert_eq!(refreshed.refresh_attempt, 0);
    assert_eq!(refreshed.retry_at_ms, 0);
    assert_eq!(refreshed.key, original.key);
    assert_eq!(refreshed.connection_generation, original.connection_generation);
    assert!(refreshed.catalog_generation > original.catalog_generation);
    let requests = provider.requests.lock().unwrap();
    let binding = requests[2].selected_dynamic[0].mcp_binding.as_ref().unwrap();
    assert_eq!(binding.connection_generation, generation);
    assert_eq!(binding.catalog_generation, refreshed.catalog_generation);
    drop(requests);
    let messages = transcript(&log);
    assert_eq!(
        messages.iter().filter(|frame| frame["method"] == "tools/list").count(),
        3
    );
    assert_eq!(
        messages.iter().filter(|frame| frame["method"] == "initialize").count(),
        1
    );
    assert!(!messages.iter().any(|frame| frame["fixture"] == "session-delete"));
    assert!(!messages.iter().any(|frame| frame["method"] == "tools/call"));
    assert!(fixture_peer.child.try_wait().unwrap().is_none());
    drop(handles);
    drop(retained_mcp);
    drop(retained_runtime);
    drive(
        Box::pin(state.close_active_session()).as_mut(),
        "wire native session close",
    )
    .unwrap();
}

#[test]
fn actual_native_http_acp_wire_cancel_settles_then_recovers_same_session() {
    native_wire_cancel_recovery(Transport::Http);
}

#[test]
fn actual_native_sse_acp_wire_cancel_settles_then_recovers_same_session() {
    native_wire_cancel_recovery(Transport::Sse);
}

fn initialized_wire_native_session(
    scratch: &Scratch,
    transport: Transport,
    url: &str,
    provider: Arc<dyn StreamProvider>,
) -> (ServerState<NativeHttpTransport>, Rc<NativeSessionBackend>, Frames) {
    std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    let clock = Arc::new(SystemClock::new());
    let timer = Arc::new(BlockingTimer);
    let entropy = Arc::new(SystemEntropy::open().unwrap());
    let files = Arc::new(NativeFileSystem::new());
    let http = Arc::new(NativeHttpTransport::new());
    let profile = PrivateStore::new(open_private_dir(&scratch.0).unwrap());
    let secrets = Arc::new(NoSecretStore);
    let platform = Host::builder(
        trogonai_harness_host::Capabilities::current(),
        clock.clone(),
        files.clone(),
        http.clone(),
        secrets.clone(),
        Arc::new(NoUrlOpener),
    )
    .with_working_directory(&scratch.0)
    .build();
    let host = ServerHost {
        clock: clock.clone(),
        timer: timer.clone(),
        entropy: entropy.clone(),
        files,
        environment: Arc::new(MapEnvironment::new()),
        cancel: CancelToken::new(),
        tracer: Arc::new(Tracer::disabled()),
        home: Some(ProfileHome {
            store: profile.clone(),
            path: scratch.0.clone(),
            actual_home: Some(scratch.0.clone()),
        }),
        search: Arc::new(UnusedSearch::default()),
        log_options: Default::default(),
        platform,
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            clock.clone(),
            timer.clone(),
            trogonai_harness_acp::server::current_target_os(),
        )),
        login_shell: None,
        usage_ledger: None,
        language: None,
        contract_checker: None,
        telemetry: None,
    };
    let cfg = LaunchConfig::new(
        ModelId::new("rust/fixture1").unwrap(),
        MaxAgentSteps::from_count(4),
        0,
        ChatUrl::of(&GatewayEndpoint::production()),
        "/models",
        GatewayProvider::new(NativeHttpTransport::new(), ResolvedCredential::unresolved()),
        Box::new(NoSecretStore),
        PromptPolicy::new("catalogue refresh regression"),
        ContextRegistry::new(Arc::new(EmptyContextProvider)),
        builtin_mode_set(ReadOnlyTools::none()),
        64,
        65_536,
        2_000,
        4_096,
        OutputLimit::DEFAULT,
        OutputLimit::DEFAULT,
        8,
    )
    .with_stream_provider(provider)
    .with_allow_native_tools(true)
    .with_workspace_root_override(scratch.0.clone())
    .with_model_override(ModelId::new("rust/fixture1").unwrap());
    let backend = Rc::new(NativeSessionBackend::new(
        Arc::new(Migration),
        Box::new(UnusedImages),
        McpSeams {
            attach: Box::new(NativeProcessAttach::new()),
            http: http.clone(),
            session: Rc::new(McpSessionSeams {
                authorizer: Authorizer::new(http, clock.clone(), timer.clone(), entropy),
                credentials: CredentialStore::new(profile, secrets, clock, timer),
                credential_budget: WAIT,
                limits: Limits::default(),
                app_version: "fixture".to_owned(),
            }),
            reserved: Box::new(NoReservedToolNames),
            diagnostic: Box::new(BareProtocolDiagnostic),
        },
    ));
    let frames = Frames::default();
    let mut state = ServerState::new(cfg, Box::new(frames.clone()), host);
    let input = [
        request(1, "initialize", json!({"protocolVersion":1})),
        request(
            2,
            "session/new",
            json!({"cwd":scratch.0,"mcpServers":[{"name":"wire","type":transport.name(),"url":url,"headers":[]}]}),
        ),
    ]
    .iter()
    .map(|frame| format!("{frame}\n"))
    .collect::<String>();
    let mut serving = Box::pin(state.serve_async(
        Reader::new(HeldInput(Cursor::new(input.into_bytes()))),
        backend.clone(),
        Rc::new(NoPromptHandler),
    ));
    let mut task = Context::from_waker(Waker::noop());
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(serving.as_mut().poll(&mut task).is_pending(), "the input remains open");
        if let Some(opened) = frames.0.lock().unwrap().iter().find(|frame| frame["id"] == 2) {
            assert!(opened.get("error").is_none(), "native session setup: {opened}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native session/new must finish: {:?}",
            frames.0.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(serving);
    assert!(state.initialized());
    assert!(state.active_session.is_some());
    assert!(state.active_prompt.is_none());
    (state, backend, frames)
}
