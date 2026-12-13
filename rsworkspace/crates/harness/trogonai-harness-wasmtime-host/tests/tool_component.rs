//! Guest-driven proof that a loaded tool role is a real host tool: the model
//! calls it through a running guest, the permission flow gates it, and the
//! host refuses to start with a role it cannot serve safely.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use support::{host_provider_service, required_component};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::chat::Message as ProviderMessage;
use trogonai_harness_types::{
    FinishReason, ModelId, ProviderCompletion, ToolCall as ModelToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{RichContent, ToolCall, ToolError};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Disposition, Observation, PermissionChoice, SessionEvent, TurnOutcome,
};
use trogonai_harness_wasmtime_host::{
    Capability, HostProviderBackend, HostState, HostStores, HostToolCallContext, NativeBootstrapOptions,
    NativeCapabilityOptions, NativeToolRoles, NetworkGrant, StoreScope, StoreSelection, ToolComponentPath, embed,
    embed_linker, engine, native_host_state, store,
};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, Source, StreamConsumer, StreamResult};

const MARKER: &str = "TROGONAI_ROLE_TOOL_CONTROL";

struct Workspace(PathBuf);

static NEXT_WORKSPACE: AtomicUsize = AtomicUsize::new(0);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "trogonai-tool-component-{}-{}-{}",
            std::process::id(),
            NEXT_WORKSPACE.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("workspace");
        std::fs::write(root.join("control.txt"), format!("{MARKER}\n")).expect("control file");
        Self(root)
    }

    fn info(&self) -> WorkspaceInfo {
        let root = self.0.to_string_lossy().into_owned();
        WorkspaceInfo {
            root: root.clone(),
            cwd: root,
            home: "/home/trogonai".to_owned(),
            git_available: false,
            ephemeral: true,
            permission: CommandPermission::Prompt,
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tool_artifact() -> PathBuf {
    required_component("trogonai-workspace-read-tool.wasm").expect("component required")
}

async fn roles(workspace: &Workspace) -> anyhow::Result<NativeToolRoles> {
    NativeToolRoles::load(&[ToolComponentPath::new(tool_artifact())?], Some(&workspace.0)).await
}

/// The read role beside the HTTP role, which declares that it needs no approval.
async fn roles_with_http(workspace: &Workspace) -> anyhow::Result<NativeToolRoles> {
    let http = required_component("trogonai-http-tool.wasm").expect("component required");
    NativeToolRoles::load_admitted(
        &[ToolComponentPath::new(tool_artifact())?, ToolComponentPath::new(http)?],
        Some(&workspace.0),
        None,
        Some(&NetworkGrant::to_hosts(["docs.example"])),
        None,
        None,
    )
    .await
}

fn context(max_result_bytes: u64) -> HostToolCallContext {
    HostToolCallContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        deadline: Some(Duration::from_secs(10)),
        max_result_bytes,
    }
}

fn tool_call(id: &str, input_json: &str) -> ToolCall {
    ToolCall {
        session_id: "session".to_owned(),
        turn_id: 1,
        id: id.to_owned(),
        name: "read_file".to_owned(),
        input_json: input_json.to_owned(),
        workspace_ids: Vec::new(),
        input_byte_length: u64::try_from(input_json.len()).expect("input length"),
        max_result_bytes: 1024 * 1024,
        deadline_after_nanos: None,
        cancelled: false,
        replay_policy: trogonai_harness_wasmtime_host::core::trogonstack::trogonai_tool::types::HostReplayPolicy::Never,
        metadata: Vec::new(),
    }
}

struct ReadBackend {
    requests: Mutex<Vec<ProviderRequest>>,
    streams: AtomicUsize,
}

impl ReadBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            streams: AtomicUsize::new(0),
        })
    }
}

fn answered(messages: &[ProviderMessage]) -> bool {
    messages.iter().any(|message| {
        matches!(
            message,
            ProviderMessage::ToolResult { tool_name, content, .. }
                if tool_name.as_str() == "read_file"
                    && content.as_str() != trogonai_harness_types::ToolDeferral::ContextChanged.output()
        )
    })
}

#[async_trait]
impl HostProviderBackend for ReadBackend {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("openai/gpt-5").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let finished = answered(&request.messages);
        self.requests.lock().expect("requests").push(request);
        let turn = self.streams.fetch_add(1, Ordering::SeqCst) + 1;
        if finished {
            return Ok(Box::pin(stream::iter([
                Ok(StreamEvent::Content("read".to_owned())),
                Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    content: Some("read".to_owned()),
                    finish_reason: Some(FinishReason::Stop),
                    ..ProviderCompletion::default()
                }))),
            ])));
        }
        let call = ModelToolCall::local(
            ToolCallId::new(format!("role-read-{turn}")).expect("call id"),
            ToolName::new("read_file").expect("name"),
            r#"{"path":"control.txt"}"#.to_owned(),
        );
        let id = call.id.clone();
        let name = call.name.clone();
        Ok(Box::pin(stream::iter([
            Ok(StreamEvent::ToolCallStarted { id, name }),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                tool_calls: vec![call],
                finish_reason: Some(FinishReason::ToolCalls),
                ..ProviderCompletion::default()
            }))),
        ])))
    }
}

struct Forward(tokio::sync::mpsc::UnboundedSender<SessionEvent>);

impl StreamConsumer<HostState> for Forward {
    type Item = SessionEvent;

    fn poll_consume(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, Self::Item>,
        _finish: bool,
    ) -> std::task::Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(64);
        source.read(store, &mut buffer)?;
        for event in buffer {
            if self.0.send(event).is_err() {
                return std::task::Poll::Ready(Ok(StreamResult::Dropped));
            }
        }
        std::task::Poll::Ready(Ok(StreamResult::Completed))
    }
}

struct Turn {
    backend: Arc<ReadBackend>,
    permissions: Vec<(String, String)>,
    events: Vec<SessionEvent>,
}

async fn drive_turn(choice: PermissionChoice) -> anyhow::Result<Turn> {
    drive_turn_with(choice, false).await
}

async fn drive_turn_with(choice: PermissionChoice, with_http: bool) -> anyhow::Result<Turn> {
    let embed_path = required_component("trogonai-embed.wasm").expect("component required");
    let engine = engine()?;
    let component = Component::from_file(&engine, embed_path)?;
    let workspace = Workspace::new();
    let backend = ReadBackend::new();
    let roles = if with_http {
        roles_with_http(&workspace).await?
    } else {
        roles(&workspace).await?
    };
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles));
    capabilities.check_tool_roles()?;
    let state = HostState::native(HostStores::in_memory(), capabilities)
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::PromptHistory,
            Capability::SessionStore,
            Capability::ResultStore,
        ])
        .with_store_scope(StoreScope::isolated(
            WorkspaceRoot::new(&workspace.0.to_string_lossy()).expect("root"),
        ))
        .with_provider_service(host_provider_service(backend.clone()));

    let (permissions, events) = tokio::time::timeout(Duration::from_secs(60), async {
        let mut store = store(&engine, state);
        let linker = embed_linker(&engine)?;
        let instance = embed::Embed::instantiate_async(&mut store, &component, &linker).await?;
        let agent = instance.trogonstack_trogonai_agent();
        let session = store
            .run_concurrent(async |accessor| {
                agent
                    .call_open(accessor, Some(br#"{"defaultModel":"openai/gpt-5"}"#.to_vec()))
                    .await
            })
            .await??
            .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
        let receipt = store
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_prompt(
                        accessor,
                        session,
                        "role-turn".to_owned(),
                        "Read the control file.".to_owned(),
                        Vec::new(),
                    )
                    .await
            })
            .await??;
        assert_eq!(receipt.disposition, Disposition::Pending);
        let stream = store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        stream.pipe(&mut store, Forward(send))?;
        let collected = store
            .run_concurrent(async |accessor| {
                let mut events = Vec::new();
                let mut permissions = Vec::new();
                while let Some(event) = receive.recv().await {
                    if let Observation::PermissionRequested(permission) = &event.event {
                        permissions.push((permission.call_id.clone(), permission.tool_name.clone()));
                        let receipt = agent
                            .session()
                            .call_respond_permission(
                                accessor,
                                session,
                                format!("answer-{}", permissions.len()),
                                permission.request_id,
                                choice,
                            )
                            .await?;
                        assert_eq!(receipt.disposition, Disposition::Accepted);
                    }
                    events.push(event);
                }
                Ok::<_, anyhow::Error>((permissions, events))
            })
            .await??;
        session.resource_drop_async(&mut store).await?;
        Ok::<_, anyhow::Error>(collected)
    })
    .await
    .map_err(|_| anyhow::anyhow!("role turn did not settle"))??;
    Ok(Turn {
        backend,
        permissions,
        events,
    })
}

fn read_results(request: &ProviderRequest) -> Vec<(&str, ToolStatus)> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            ProviderMessage::ToolResult {
                tool_name,
                content,
                status,
                ..
            } if tool_name.as_str() == "read_file" => Some((content.as_str(), *status)),
            _ => None,
        })
        .collect()
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm, trogonai-workspace-read-tool.wasm and trogonai-http-tool.wasm"
)]
#[tokio::test]
async fn a_role_that_claims_to_need_no_approval_does_not_hide_the_other_roles() -> anyhow::Result<()> {
    let turn = drive_turn_with(PermissionChoice::AllowOnce, true).await?;

    let requests = turn.backend.requests.lock().expect("requests");
    let offered: Vec<&str> = requests[0].tools.iter().map(|tool| tool.name.as_str()).collect();
    for name in ["read_file", "web_fetch"] {
        assert!(
            offered.contains(&name),
            "{name} must reach the model beside the HTTP role: {offered:?}"
        );
    }
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm and trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn an_approved_model_call_is_served_by_the_role_and_feeds_the_follow_up_request() -> anyhow::Result<()> {
    let turn = drive_turn(PermissionChoice::AllowOnce).await?;

    assert_eq!(turn.permissions.len(), 1, "{:?}", turn.permissions);
    assert!(turn.permissions[0].0.starts_with("role-read-"));
    assert_eq!(turn.permissions[0].1, "read_file");
    assert!(matches!(
        turn.events.last().map(|event| &event.event),
        Some(Observation::TurnFinished(TurnOutcome::Completed))
    ));

    let requests = turn.backend.requests.lock().expect("requests");
    assert!(
        requests[0].tools.iter().any(|tool| tool.name.as_str() == "read_file"),
        "the role's descriptor must reach the model"
    );
    let results = read_results(requests.last().expect("follow-up request"));
    let served = results
        .iter()
        .find(|(content, _)| content.contains(MARKER))
        .expect("the role's file content feeds the follow-up request");
    assert_eq!(served.1, ToolStatus::Success);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm and trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn a_rejected_permission_keeps_the_role_from_running() -> anyhow::Result<()> {
    let turn = drive_turn(PermissionChoice::RejectOnce).await?;

    assert_eq!(
        turn.permissions.len(),
        1,
        "the role tool asks like a native tool: {:?}",
        turn.permissions
    );
    let requests = turn.backend.requests.lock().expect("requests");
    let results = read_results(requests.last().expect("follow-up request"));
    assert!(!results.is_empty(), "the model hears the refusal");
    assert!(
        results
            .iter()
            .all(|(content, status)| { !content.contains(MARKER) && *status == ToolStatus::Denied }),
        "{results:?}"
    );
    for (content, _) in results {
        let denial: serde_json::Value = serde_json::from_str(content)?;
        assert_eq!(denial["error"]["reason"], "user_denied");
        assert_eq!(denial["error"]["tool_name"], "read_file");
    }
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn role_outcomes_keep_success_denial_and_cancellation_distinct() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;

    let read = roles
        .call(tool_call("c1", r#"{"path":"control.txt"}"#), context(1024))
        .await
        .expect("read");
    assert_eq!(read.call_id, "c1");
    assert!(!read.is_error);
    assert!(matches!(&read.content[0], RichContent::Text(text) if text.contains(MARKER)));
    assert_eq!(read.read.expect("evidence").path, "control.txt");

    let escaped = roles.call(tool_call("c2", r#"{"path":"../x"}"#), context(1024)).await;
    assert_eq!(escaped.expect_err("escape"), ToolError::Denied);

    let invalid = roles
        .call(tool_call("c3", "{"), context(1024))
        .await
        .expect_err("malformed arguments");
    assert_eq!(invalid, ToolError::InvalidRequest);

    let cancelled = HostToolCallContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        ..context(1024)
    };
    cancelled.cancel.cancel();
    let result = roles
        .call(tool_call("c4", r#"{"path":"control.txt"}"#), cancelled)
        .await;
    assert_eq!(result.expect_err("cancelled"), ToolError::Cancelled);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn a_role_sees_only_the_admitted_workspace_not_ids_the_guest_names() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;
    let mut request = tool_call("c1", r#"{"path":"control.txt"}"#);
    request.workspace_ids = vec!["some-other-workspace".to_owned()];

    let read = roles.call(request, context(1024)).await.expect("read");

    assert!(matches!(&read.content[0], RichContent::Text(text) if text.contains(MARKER)));
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn cancelling_the_host_invocation_cancels_the_role_call() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles(&workspace).await?));
    let mut state = HostState::native(HostStores::in_memory(), capabilities);

    let call = state.call_host_tool(tool_call("c1", r#"{"path":"control.txt"}"#));
    state
        .revoke_capability(Capability::ToolCall)
        .expect("revocation cancels every active invocation");

    assert_eq!(call.await.expect_err("cancelled"), ToolError::Cancelled);
    Ok(())
}

fn offline(mut options: NativeBootstrapOptions) -> NativeBootstrapOptions {
    options.session_store = StoreSelection::Memory;
    options.oauth_store = StoreSelection::Memory;
    options.config_store = StoreSelection::Memory;
    options.prompt_history = StoreSelection::Memory;
    options.result_store = StoreSelection::Memory;
    options
}

fn components(paths: impl IntoIterator<Item = PathBuf>) -> Vec<ToolComponentPath> {
    paths
        .into_iter()
        .map(|path| ToolComponentPath::new(path).expect("path"))
        .collect()
}

async fn startup_error(options: NativeBootstrapOptions) -> String {
    match native_host_state(offline(options)).await {
        Ok(_) => panic!("startup must be refused"),
        Err(error) => format!("{error:#}"),
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn native_startup_serves_the_role_tool_from_the_admitted_workspace() -> anyhow::Result<()> {
    let state = native_host_state(offline(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([tool_artifact()]),
        ..NativeBootstrapOptions::default()
    }))
    .await?;

    let tools = state.list_host_tools().expect("tools");
    assert_eq!(tools.iter().filter(|tool| tool.name == "read_file").count(), 1);
    let read = state
        .call_host_tool(tool_call("c1", r#"{"path":"Cargo.toml"}"#))
        .await
        .expect("the crate manifest is inside the working directory");
    assert!(matches!(&read.content[0], RichContent::Text(text) if text.contains(env!("CARGO_PKG_NAME"))));
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn startup_refuses_a_role_tool_that_the_file_tools_already_provide() {
    let error = startup_error(NativeBootstrapOptions {
        workspace_files: true,
        file_tool_components: Some(support::file_tool_directory()),
        tool_components: components([tool_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(
        error.contains("read_file") && error.contains("already provided"),
        "{error}"
    );
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn startup_refuses_workspace_files_without_their_components() {
    // A directory that holds no file tool component.
    let empty = std::env::temp_dir().join(format!("trogonai-no-file-tools-{}", std::process::id()));
    std::fs::create_dir_all(&empty).expect("empty directory");
    let error = startup_error(NativeBootstrapOptions {
        workspace_files: true,
        file_tool_components: Some(empty.clone()),
        ..NativeBootstrapOptions::default()
    })
    .await;
    let _ = std::fs::remove_dir_all(&empty);
    assert!(
        error.contains("--allow-workspace-files") && error.contains("trogonai-workspace-read-tool.wasm"),
        "{error}"
    );
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn native_startup_serves_every_file_tool_from_its_component() -> anyhow::Result<()> {
    let state = native_host_state(offline(NativeBootstrapOptions {
        workspace_files: true,
        file_tool_components: Some(support::file_tool_directory()),
        ..NativeBootstrapOptions::default()
    }))
    .await?;
    let tools = state.list_host_tools().expect("tools");
    for name in ["read_file", "write_file", "edit_file"] {
        assert_eq!(tools.iter().filter(|tool| tool.name == name).count(), 1, "{name}");
    }
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn startup_refuses_a_workspace_reading_role_when_no_workspace_is_admitted() {
    let error = startup_error(NativeBootstrapOptions {
        tool_components: components([tool_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("no workspace was admitted"), "{error}");
    assert!(error.contains("--allow-workspace-files"), "{error}");
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn startup_refuses_two_components_that_provide_the_same_tool() {
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([tool_artifact(), tool_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("already provided"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn startup_refuses_a_component_that_is_not_a_tool_role() {
    let core = required_component("trogonai-core.wasm").expect("component required");
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([core]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("trogonai-core.wasm"), "{error}");
}

#[tokio::test]
async fn startup_refuses_bytes_that_are_not_a_component() {
    let workspace = Workspace::new();
    let garbage: &Path = &workspace.0.join("garbage.wasm");
    std::fs::write(garbage, b"not a component").expect("garbage");
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([garbage.to_path_buf()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("garbage.wasm"), "{error}");
}

#[tokio::test]
async fn startup_refuses_a_missing_component_file() {
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([PathBuf::from("/nonexistent/tool.wasm")]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("tool.wasm"), "{error}");
}
