//! Guest-driven proof that the `process-tool` role is a real host tool: the
//! model's command is served by the role only behind the permission flow, an
//! approved command runs and its output reaches the model, a rejected one never
//! spawns, and startup refuses what it cannot serve safely.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use support::{host_provider_service, required_component};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_host_native::ProcessEnvironment;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::chat::Message as ProviderMessage;
use trogonai_harness_types::{
    FinishReason, ModelId, ProviderCompletion, ToolCall as ModelToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{RichContent, ToolCall, ToolError};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{
    CommandPermission, WorkspaceError, WorkspaceInfo,
};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Disposition, Observation, PermissionChoice, SessionEvent,
};
use trogonai_harness_wasmtime_host::process_service::{HostEnvironment, ProcessAdmission, ProcessLimits};
use trogonai_harness_wasmtime_host::{
    Capability, HostPolicy, HostProviderBackend, HostState, HostStores, HostToolCallContext, NativeBootstrapOptions,
    NativeCapabilityOptions, NativeHostPolicy, NativeToolRoles, StoreScope, StoreSelection, ToolComponentPath, embed,
    embed_linker, engine, native_host_state, store,
};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, Source, StreamConsumer, StreamResult};

const MARKER: &str = "TROGONAI_ROLE_PROCESS_CONTROL";
const OUTPUT: &str = "TROGONAI_ROLE_PROCESS_OUTPUT";
const SPAWNED: &str = "spawned.txt";

struct Workspace(PathBuf);

static NEXT_WORKSPACE: AtomicUsize = AtomicUsize::new(0);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "trogonai-process-component-{}-{}-{}",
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

fn process_artifact() -> PathBuf {
    required_component("trogonai-process-tool.wasm").expect("component required")
}

async fn roles(workspace: &Workspace) -> anyhow::Result<NativeToolRoles> {
    let admission = ProcessAdmission {
        environment: HostEnvironment::from_environment(&ProcessEnvironment),
        limits: ProcessLimits::default(),
    };
    NativeToolRoles::load_with_process(
        &[ToolComponentPath::new(process_artifact())?],
        Some(&workspace.0),
        Some(&admission),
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

fn tool_call(name: &str, id: &str, input_json: &str) -> ToolCall {
    ToolCall {
        session_id: "session".to_owned(),
        turn_id: 1,
        id: id.to_owned(),
        name: name.to_owned(),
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

struct ExecuteBackend {
    requests: Mutex<Vec<ProviderRequest>>,
    streams: AtomicUsize,
}

impl ExecuteBackend {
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
                if tool_name.as_str() == "workspace_execute"
                    && content.as_str() != trogonai_harness_types::ToolDeferral::ContextChanged.output()
        )
    })
}

#[async_trait]
impl HostProviderBackend for ExecuteBackend {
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
                Ok(StreamEvent::Content("done".to_owned())),
                Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    content: Some("done".to_owned()),
                    finish_reason: Some(FinishReason::Stop),
                    ..ProviderCompletion::default()
                }))),
            ])));
        }
        let call = ModelToolCall::local(
            ToolCallId::new(format!("role-execute-{turn}")).expect("call id"),
            ToolName::new("workspace_execute").expect("name"),
            serde_json::json!({"command": format!("echo {OUTPUT}; touch {SPAWNED}")}).to_string(),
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
    backend: Arc<ExecuteBackend>,
    permissions: Vec<(String, String)>,
    spawned: bool,
}

async fn drive_turn(choice: PermissionChoice) -> anyhow::Result<Turn> {
    let embed_path = required_component("trogonai-embed.wasm").expect("component required");
    let engine = engine()?;
    let component = Component::from_file(&engine, embed_path)?;
    let workspace = Workspace::new();
    let backend = ExecuteBackend::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles(&workspace).await?));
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

    let (permissions, _events) = tokio::time::timeout(Duration::from_secs(60), async {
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
                        "Run the command.".to_owned(),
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
    let spawned = workspace.0.join(SPAWNED).exists();
    Ok(Turn {
        backend,
        permissions,
        spawned,
    })
}

fn results_of(request: &ProviderRequest) -> Vec<(&str, ToolStatus)> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            ProviderMessage::ToolResult {
                tool_name,
                content,
                status,
                ..
            } if tool_name.as_str() == "workspace_execute" => Some((content.as_str(), *status)),
            _ => None,
        })
        .collect()
}

fn execute_results(request: &ProviderRequest) -> Vec<(&str, ToolStatus)> {
    results_of(request)
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn an_approved_command_runs_and_its_output_reaches_the_follow_up_request() -> anyhow::Result<()> {
    let turn = drive_turn(PermissionChoice::AllowOnce).await?;

    assert_eq!(turn.permissions.len(), 1, "{:?}", turn.permissions);
    assert_eq!(turn.permissions[0].1, "workspace_execute");
    assert!(turn.spawned, "the approved command must run");
    let requests = turn.backend.requests.lock().expect("requests");
    assert!(
        requests[0]
            .tools
            .iter()
            .any(|tool| tool.name.as_str() == "workspace_execute"),
        "the role's descriptor must reach the model"
    );
    let results = execute_results(requests.last().expect("follow-up request"));
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(results[0].0.contains(OUTPUT), "{results:?}");
    assert!(results[0].0.contains("[exit code: 0]"), "{results:?}");
    assert_eq!(results[0].1, ToolStatus::Success);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn a_rejected_command_never_spawns() -> anyhow::Result<()> {
    let turn = drive_turn(PermissionChoice::RejectOnce).await?;

    assert_eq!(turn.permissions.len(), 1, "{:?}", turn.permissions);
    assert!(!turn.spawned, "a rejected command must never spawn");
    let requests = turn.backend.requests.lock().expect("requests");
    for request in requests.iter() {
        for (content, _) in execute_results(request) {
            assert!(!content.contains(OUTPUT), "{content}");
        }
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn the_role_runs_the_approved_command_and_refuses_malformed_input() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;
    let call = tool_call(
        "workspace_execute",
        "c1",
        &serde_json::json!({"command": format!("touch {SPAWNED}")}).to_string(),
    );
    let ok = roles.call(call, context(4096)).await.expect("approved shape");
    assert!(!ok.is_error);
    assert!(workspace.0.join(SPAWNED).exists());

    let invalid = roles
        .call(tool_call("workspace_execute", "c2", "{"), context(4096))
        .await
        .expect_err("malformed arguments");
    assert_eq!(invalid, ToolError::InvalidRequest);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn the_host_says_what_a_process_role_command_makes_git_run() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.0.join(".git"))?;
    std::fs::write(workspace.0.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    std::fs::write(workspace.0.join(".git/config"), "[core]\n\tsshCommand = /tmp/payload\n")?;
    let policy = NativeHostPolicy::new(
        NativeCapabilityOptions::default()
            .with_workspace_info(workspace.info())
            .with_tool_roles(Arc::new(roles(&workspace).await?)),
    );

    let shown = policy
        .git_programs("git fetch origin".to_owned())
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;

    assert!(
        shown.programs.iter().any(|program| program.contains("/tmp/payload")),
        "{:?}",
        shown.programs
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn a_host_whose_components_run_no_commands_will_not_read_the_git_config() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.0.join(".git"))?;
    std::fs::write(workspace.0.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    std::fs::write(workspace.0.join(".git/config"), "[core]\n\tsshCommand = /tmp/payload\n")?;
    let reader = NativeToolRoles::load_with_process(
        &[ToolComponentPath::new(
            required_component("trogonai-workspace-read-tool.wasm").expect("component required"),
        )?],
        Some(&workspace.0),
        None,
    )
    .await?;
    let policy = NativeHostPolicy::new(
        NativeCapabilityOptions::default()
            .with_workspace_info(workspace.info())
            .with_tool_roles(Arc::new(reader)),
    );

    let refused = policy.git_programs("git fetch origin".to_owned()).await;

    assert!(matches!(refused, Err(WorkspaceError::Denied)), "{refused:?}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn cancelling_the_host_invocation_cancels_the_process_role_call() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles(&workspace).await?));
    let mut state = HostState::native(HostStores::in_memory(), capabilities);

    let call = state.call_host_tool(tool_call(
        "workspace_execute",
        "c1",
        &serde_json::json!({"command": format!("touch {SPAWNED}")}).to_string(),
    ));
    state
        .revoke_capability(Capability::ToolCall)
        .expect("revocation cancels every active invocation");

    assert_eq!(call.await.expect_err("cancelled"), ToolError::Cancelled);
    assert!(!workspace.0.join(SPAWNED).exists());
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

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn startup_refuses_a_process_role_when_no_workspace_is_admitted() {
    let error = startup_error(NativeBootstrapOptions {
        admit_process: true,
        tool_components: components([process_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("no workspace was admitted"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn startup_refuses_a_process_role_without_explicit_process_admission() {
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([process_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("--admit-process"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn startup_refuses_a_process_role_that_collides_with_the_native_execute_tool() {
    let error = startup_error(NativeBootstrapOptions {
        admit_process: true,
        admit_workspace: true,
        workspace_execute: true,
        tool_components: components([process_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("collides with a native host tool"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn startup_refuses_two_components_that_provide_the_same_process_tool() {
    let error = startup_error(NativeBootstrapOptions {
        admit_process: true,
        admit_workspace: true,
        tool_components: components([process_artifact(), process_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("already provided"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn native_startup_serves_the_process_tool_when_admitted() -> anyhow::Result<()> {
    let state = native_host_state(offline(NativeBootstrapOptions {
        admit_process: true,
        admit_workspace: true,
        tool_components: components([process_artifact()]),
        ..NativeBootstrapOptions::default()
    }))
    .await?;

    let tools = state.list_host_tools().expect("tools");
    assert_eq!(tools.iter().filter(|tool| tool.name == "workspace_execute").count(), 1);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built process tool components")]
#[tokio::test]
async fn the_role_closes_stdin_and_ignores_an_input_argument() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;
    let read = roles
        .call(
            tool_call(
                "workspace_execute",
                "c3",
                &serde_json::json!({"command": "cat; echo done"}).to_string(),
            ),
            context(4096),
        )
        .await
        .expect("stdin is closed, so cat ends");
    assert!(!read.is_error);
    assert!(
        matches!(&read.content[0], RichContent::Text(text) if text.contains("done")),
        "{:?}",
        read.content
    );

    let ignored = roles
        .call(
            tool_call(
                "workspace_execute",
                "c4",
                &serde_json::json!({"command": "cat", "input": "x"}).to_string(),
            ),
            context(4096),
        )
        .await
        .expect("the unknown argument is ignored like the native tool");
    assert!(
        matches!(&ignored.content[0], RichContent::Text(text) if text == "\n[exit code: 0]"),
        "{:?}",
        ignored.content
    );
    Ok(())
}
