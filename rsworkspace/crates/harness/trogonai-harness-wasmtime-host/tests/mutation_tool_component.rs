//! Guest-driven proof that the `workspace-mutation-tool` roles are real host
//! tools: the model's write call is served by the role behind the permission
//! flow, an approved write lands on disk and a rejected one does not, and
//! startup refuses what it cannot serve safely.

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
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::chat::Message as ProviderMessage;
use trogonai_harness_types::{
    FinishReason, ModelId, ProviderCompletion, ToolCall as ModelToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_mutations::HostStagedMutation;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{
    RichContent, ToolCall, ToolError, ToolResult,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Disposition, Observation, PermissionChoice, SessionEvent,
};
use trogonai_harness_wasmtime_host::{
    Capability, HostProviderBackend, HostState, HostStores, HostToolCallContext, NativeBootstrapOptions,
    NativeCapabilityOptions, NativeToolRoles, StoreScope, StoreSelection, ToolComponentPath, embed, embed_linker,
    engine, native_host_state, store,
};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, Source, StreamConsumer, StreamResult};

const MARKER: &str = "TROGONAI_ROLE_MUTATION_CONTROL";
const WRITTEN: &str = "written by the role";
const TARGET: &str = "out/model.txt";

struct Workspace(PathBuf);

static NEXT_WORKSPACE: AtomicUsize = AtomicUsize::new(0);

impl Workspace {
    fn new() -> Self {
        let root = support::temp_dir().join(format!(
            "trogonai-mutation-component-{}-{}-{}",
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

fn write_artifact() -> PathBuf {
    required_component("trogonai-write-tool.wasm").expect("component required")
}

fn edit_artifact() -> PathBuf {
    required_component("trogonai-edit-tool.wasm").expect("component required")
}

fn create_folder_artifact() -> PathBuf {
    required_component("trogonai-create-folder-tool.wasm").expect("component required")
}

async fn folder_roles(workspace: &Workspace) -> anyhow::Result<NativeToolRoles> {
    NativeToolRoles::load(
        &[
            ToolComponentPath::new(write_artifact())?,
            ToolComponentPath::new(create_folder_artifact())?,
        ],
        Some(&workspace.0),
    )
    .await
}

fn delete_artifact() -> PathBuf {
    required_component("trogonai-delete-tool.wasm").expect("component required")
}

async fn delete_roles(workspace: &Workspace) -> anyhow::Result<NativeToolRoles> {
    NativeToolRoles::load(&[ToolComponentPath::new(delete_artifact())?], Some(&workspace.0)).await
}

fn rename_artifact() -> PathBuf {
    required_component("trogonai-rename-tool.wasm").expect("component required")
}

fn copy_artifact() -> PathBuf {
    required_component("trogonai-copy-tool.wasm").expect("component required")
}

async fn move_roles(workspace: &Workspace) -> anyhow::Result<NativeToolRoles> {
    NativeToolRoles::load(
        &[
            ToolComponentPath::new(rename_artifact())?,
            ToolComponentPath::new(copy_artifact())?,
        ],
        Some(&workspace.0),
    )
    .await
}

fn rename_file(id: &str, old_path: &str, new_path: &str) -> ToolCall {
    tool_call(
        "rename_file",
        id,
        &serde_json::json!({ "old_path": old_path, "new_path": new_path }).to_string(),
    )
}

fn copy_file(id: &str, source: &str, destination: &str) -> ToolCall {
    tool_call(
        "copy_file",
        id,
        &serde_json::json!({ "source": source, "destination": destination }).to_string(),
    )
}

fn delete_file(id: &str, path: &str) -> ToolCall {
    tool_call("delete_file", id, &serde_json::json!({ "path": path }).to_string())
}

fn create_folder(id: &str, path: &str) -> ToolCall {
    tool_call("create_folder", id, &serde_json::json!({ "path": path }).to_string())
}

fn text(result: &ToolResult) -> &str {
    match result.content.first() {
        Some(RichContent::Text(text)) => text,
        _ => "",
    }
}

async fn roles(workspace: &Workspace) -> anyhow::Result<NativeToolRoles> {
    NativeToolRoles::load(
        &[
            ToolComponentPath::new(write_artifact())?,
            ToolComponentPath::new(edit_artifact())?,
        ],
        Some(&workspace.0),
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

struct WriteBackend {
    requests: Mutex<Vec<ProviderRequest>>,
    streams: AtomicUsize,
}

impl WriteBackend {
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
                if tool_name.as_str() == "write_file"
                    && content.as_str() != trogonai_harness_types::ToolDeferral::ContextChanged.output()
        )
    })
}

#[async_trait]
impl HostProviderBackend for WriteBackend {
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
                Ok(StreamEvent::Content("written".to_owned())),
                Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    content: Some("written".to_owned()),
                    finish_reason: Some(FinishReason::Stop),
                    ..ProviderCompletion::default()
                }))),
            ])));
        }
        let call = ModelToolCall::local(
            ToolCallId::new(format!("role-write-{turn}")).expect("call id"),
            ToolName::new("write_file").expect("name"),
            serde_json::json!({"path": TARGET, "content": WRITTEN}).to_string(),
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
    backend: Arc<WriteBackend>,
    permissions: Vec<(String, String)>,
    events: Vec<SessionEvent>,
    landed: Option<String>,
    parent_exists: bool,
}

async fn drive_turn(choice: PermissionChoice, permission_mode: Option<&str>) -> anyhow::Result<Turn> {
    drive_turn_with_parent(choice, permission_mode, true).await
}

async fn drive_turn_with_parent(
    choice: PermissionChoice,
    permission_mode: Option<&str>,
    parent_exists: bool,
) -> anyhow::Result<Turn> {
    let embed_path = required_component("trogonai-embed.wasm").expect("component required");
    let engine = engine()?;
    let component = Component::from_file(&engine, embed_path)?;
    let workspace = Workspace::new();
    if parent_exists {
        std::fs::create_dir(workspace.0.join("out"))?;
    }
    let backend = WriteBackend::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles(&workspace).await?));
    capabilities.check_tool_roles()?;
    let mut wasi = wasmtime_wasi::WasiCtx::builder();
    if let Some(mode) = permission_mode {
        wasi.env("TROGONAI_AGENT_PERMISSION_MODE", mode);
    }
    let state = HostState::native_with_wasi(HostStores::in_memory(), capabilities, wasi.build())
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
                        "Write the file.".to_owned(),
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
    let landed = std::fs::read_to_string(workspace.0.join(TARGET)).ok();
    let parent_exists = workspace.0.join("out").exists();
    Ok(Turn {
        backend,
        permissions,
        events,
        landed,
        parent_exists,
    })
}

fn write_results(request: &ProviderRequest) -> Vec<(&str, ToolStatus)> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            ProviderMessage::ToolResult {
                tool_name,
                content,
                status,
                ..
            } if tool_name.as_str() == "write_file" => Some((content.as_str(), *status)),
            _ => None,
        })
        .collect()
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_safe_auto_model_write_is_served_by_the_role_without_a_question() -> anyhow::Result<()> {
    let turn = drive_turn(PermissionChoice::AllowOnce, None).await?;

    assert!(turn.permissions.is_empty(), "{:?}", turn.permissions);
    assert_eq!(turn.landed.as_deref(), Some(WRITTEN));
    let requests = turn.backend.requests.lock().expect("requests");
    for tool in ["write_file", "edit_file"] {
        assert!(
            requests[0]
                .tools
                .iter()
                .any(|advertised| advertised.name.as_str() == tool),
            "the role's descriptor for {tool} must reach the model"
        );
    }
    let results = write_results(requests.last().expect("follow-up request"));
    assert!(!results.is_empty(), "the model hears the write result");
    assert!(
        results.iter().all(|(_, status)| *status == ToolStatus::Success),
        "{results:?}"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_model_write_is_served_by_the_role_and_lands_on_disk() -> anyhow::Result<()> {
    let turn = drive_turn(PermissionChoice::AllowOnce, Some("ask")).await?;
    assert_eq!(
        turn.permissions.len(),
        1,
        "{:?}; events: {:?}",
        turn.permissions,
        turn.events
    );
    assert!(turn.permissions[0].0.starts_with("role-write-"));
    assert_eq!(turn.landed.as_deref(), Some(WRITTEN));
    let requests = turn.backend.requests.lock().expect("requests");
    let results = write_results(requests.last().expect("follow-up request"));
    assert!(!results.is_empty(), "the model hears the write result");
    assert!(
        results.iter().all(|(_, status)| *status == ToolStatus::Success),
        "{results:?}"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_rejected_model_write_never_reaches_the_role_or_the_disk() -> anyhow::Result<()> {
    let turn = drive_turn(PermissionChoice::RejectOnce, Some("ask")).await?;
    assert_eq!(
        turn.permissions.len(),
        1,
        "{:?}; events: {:?}",
        turn.permissions,
        turn.events
    );
    assert!(turn.permissions[0].0.starts_with("role-write-"));
    assert_eq!(turn.landed, None, "a refused write must not reach the disk");
    let requests = turn.backend.requests.lock().expect("requests");
    let results = write_results(requests.last().expect("follow-up request"));
    assert!(!results.is_empty(), "the model hears the refusal");
    for (content, status) in results {
        assert_eq!(status, ToolStatus::Denied);
        let denial: serde_json::Value = serde_json::from_str(content)?;
        assert_eq!(denial["error"]["reason"], "user_denied");
        assert_eq!(denial["error"]["tool_name"], "write_file");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_staged_component_write_may_create_its_missing_parent() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles(&workspace).await?));
    let mut state = HostState::native(HostStores::in_memory(), capabilities);
    let mut request = tool_call(
        "write_file",
        "missing-parent",
        &serde_json::json!({"path": TARGET, "content": WRITTEN}).to_string(),
    );
    request.workspace_ids = vec!["workspace-0".to_owned()];

    // The missing directory is part of what is approved; staging creates nothing.
    let staged = state
        .stage_host_mutation(request.clone())
        .await
        .map_err(|error| anyhow::anyhow!("missing-parent stage: {error:?}"))?;
    HostStagedMutation::drop(&mut state, staged)?;
    assert!(!workspace.0.join("out").exists());
    std::fs::create_dir(workspace.0.join("out"))?;
    request.id = "existing-parent".to_owned();
    let staged = state
        .stage_host_mutation(request)
        .await
        .map_err(|error| anyhow::anyhow!("existing-parent stage: {error:?}"))?;
    HostStagedMutation::drop(&mut state, staged)?;
    assert!(!workspace.0.join(TARGET).exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_auto_model_write_creates_its_missing_parent() -> anyhow::Result<()> {
    let turn = drive_turn_with_parent(PermissionChoice::AllowOnce, None, false).await?;
    assert!(turn.permissions.is_empty(), "{:?}", turn.permissions);
    assert_eq!(turn.landed.as_deref(), Some(WRITTEN));
    assert!(
        turn.parent_exists,
        "the write tool component created the approved parent"
    );
    let requests = turn.backend.requests.lock().expect("requests");
    let results = write_results(requests.last().expect("follow-up request"));
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0].1, ToolStatus::Success, "{results:?}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn role_outcomes_keep_success_denial_invalid_and_cancelled_distinct() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;

    let wrote = roles
        .call(
            tool_call("write_file", "c1", r#"{"path":"made/a.txt","content":"one"}"#),
            context(4096),
        )
        .await
        .expect("write");
    assert!(!wrote.is_error);
    assert_eq!(wrote.touched_paths, ["made/a.txt"]);
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("made/a.txt")).expect("file"),
        "one"
    );

    let edited = roles
        .call(
            tool_call(
                "edit_file",
                "c2",
                r#"{"path":"made/a.txt","old_string":"one","new_string":"two"}"#,
            ),
            context(4096),
        )
        .await
        .expect("edit");
    assert!(!edited.is_error);
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("made/a.txt")).expect("file"),
        "two"
    );

    let escaped = roles
        .call(
            tool_call("write_file", "c3", r#"{"path":"../escape.txt","content":"x"}"#),
            context(4096),
        )
        .await;
    assert_eq!(escaped.expect_err("escape"), ToolError::Denied);
    assert!(!workspace.0.parent().expect("parent").join("escape.txt").exists());

    let invalid = roles
        .call(tool_call("write_file", "c4", "{"), context(4096))
        .await
        .expect_err("malformed arguments");
    assert_eq!(invalid, ToolError::InvalidRequest);

    let cancelled = HostToolCallContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        ..context(4096)
    };
    cancelled.cancel.cancel();
    let result = roles
        .call(
            tool_call("write_file", "c5", r#"{"path":"never.txt","content":"x"}"#),
            cancelled,
        )
        .await;
    assert_eq!(result.expect_err("cancelled"), ToolError::Cancelled);
    assert!(!workspace.0.join("never.txt").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_role_mutates_only_the_admitted_workspace_not_ids_the_guest_names() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;
    let mut request = tool_call("write_file", "c1", r#"{"path":"a.txt","content":"x"}"#);
    request.workspace_ids = vec!["some-other-workspace".to_owned()];

    roles.call(request, context(4096)).await.expect("write");

    assert_eq!(std::fs::read_to_string(workspace.0.join("a.txt")).expect("file"), "x");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_direct_call_of_a_mutation_role_is_denied_without_effects() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles(&workspace).await?));
    let state = HostState::native(HostStores::in_memory(), capabilities);

    // A file change is staged, approved and committed through host-mutations;
    // calling the tool directly would make it with no approval at all.
    let call = state.call_host_tool(tool_call("write_file", "c1", r#"{"path":"a.txt","content":"x"}"#));
    assert_eq!(call.await.expect_err("denied"), ToolError::Denied);
    assert!(!workspace.0.join("a.txt").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_create_folder_creates_missing_parents() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = folder_roles(&workspace).await?;

    let created = roles
        .call(create_folder("c1", "out/new/deeper"), context(4096))
        .await
        .expect("create");

    assert!(!created.is_error);
    assert_eq!(text(&created), "created out/new/deeper");
    assert_eq!(created.touched_paths, ["out/new/deeper"]);
    assert!(workspace.0.join("out/new/deeper").is_dir());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_existing_directory_is_reported_and_left_alone() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.0.join("kept"))?;
    std::fs::write(workspace.0.join("kept/inside.txt"), "x")?;
    let roles = folder_roles(&workspace).await?;

    let answered = roles
        .call(create_folder("c1", "kept"), context(4096))
        .await
        .expect("existing directory");

    assert!(!answered.is_error);
    assert_eq!(text(&answered), "directory already exists: kept");
    assert!(answered.touched_paths.is_empty());
    assert_eq!(std::fs::read_to_string(workspace.0.join("kept/inside.txt"))?, "x");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_file_at_the_target_is_refused_without_change() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = folder_roles(&workspace).await?;

    let refused = roles.call(create_folder("c1", "control.txt"), context(4096)).await;

    assert_eq!(refused.expect_err("a file is in the way"), ToolError::Failed);
    assert_eq!(
        std::fs::read_to_string(workspace.0.join("control.txt"))?,
        format!("{MARKER}\n")
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_create_folder_outside_the_workspace_is_denied() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = folder_roles(&workspace).await?;
    let outside = format!("{}-escaped", workspace.0.file_name().expect("name").to_string_lossy());

    let escaped = roles
        .call(create_folder("c1", &format!("../{outside}")), context(4096))
        .await;

    assert_eq!(escaped.expect_err("escape"), ToolError::Denied);
    assert!(!workspace.0.parent().expect("parent").join(outside).exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_cancelled_create_folder_leaves_the_disk_unchanged() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = folder_roles(&workspace).await?;
    let cancelled = context(4096);
    cancelled.cancel.cancel();

    let result = roles.call(create_folder("c1", "never"), cancelled).await;

    assert_eq!(result.expect_err("cancelled"), ToolError::Cancelled);
    assert!(!workspace.0.join("never").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_direct_call_of_create_folder_runs_once_the_core_approved_it() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(folder_roles(&workspace).await?));
    let state = HostState::native(HostStores::in_memory(), capabilities);

    // A new folder has no content to stage, so unlike a write the core asks
    // permission for its path and then calls it directly.
    let created = state
        .call_host_tool(create_folder("c1", "made"))
        .await
        .expect("created");

    assert!(!created.is_error);
    assert!(workspace.0.join("made").is_dir());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_delete_removes_the_file_and_says_so() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.0.join("old"))?;
    std::fs::write(workspace.0.join("old/gone.txt"), "x")?;
    let roles = delete_roles(&workspace).await?;

    let deleted = roles
        .call(delete_file("c1", "old/gone.txt"), context(4096))
        .await
        .expect("delete");

    assert!(!deleted.is_error);
    assert_eq!(text(&deleted), "deleted old/gone.txt");
    assert_eq!(deleted.touched_paths, ["old/gone.txt"]);
    assert!(!workspace.0.join("old/gone.txt").exists());
    assert!(workspace.0.join("old").is_dir(), "only the named entry goes");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_delete_removes_an_empty_directory() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.0.join("empty"))?;
    let roles = delete_roles(&workspace).await?;

    let deleted = roles
        .call(delete_file("c1", "empty"), context(4096))
        .await
        .expect("delete");

    assert_eq!(text(&deleted), "deleted empty");
    assert!(!workspace.0.join("empty").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_directory_that_is_not_empty_is_refused_and_kept() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.0.join("full"))?;
    std::fs::write(workspace.0.join("full/kept.txt"), "x")?;
    let roles = delete_roles(&workspace).await?;

    let refused = roles.call(delete_file("c1", "full"), context(4096)).await;

    assert_eq!(refused.expect_err("not empty"), ToolError::Failed);
    assert_eq!(std::fs::read_to_string(workspace.0.join("full/kept.txt"))?, "x");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_delete_of_a_missing_path_is_refused() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = delete_roles(&workspace).await?;

    let refused = roles.call(delete_file("c1", "never.txt"), context(4096)).await;

    assert_eq!(refused.expect_err("missing"), ToolError::Failed);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_delete_outside_the_workspace_is_denied_and_removes_nothing() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let outside = workspace.0.with_file_name(format!(
        "{}-outside.txt",
        workspace.0.file_name().expect("name").to_string_lossy()
    ));
    std::fs::write(&outside, "keep")?;
    let roles = delete_roles(&workspace).await?;

    let escaped = roles
        .call(
            delete_file(
                "c1",
                &format!("../{}", outside.file_name().expect("name").to_string_lossy()),
            ),
            context(4096),
        )
        .await;

    assert_eq!(escaped.expect_err("escape"), ToolError::Denied);
    assert_eq!(std::fs::read_to_string(&outside)?, "keep");
    std::fs::remove_file(&outside)?;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_delete_cannot_remove_the_workspace_root() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = delete_roles(&workspace).await?;

    for root in [".", "./"] {
        let refused = roles.call(delete_file("c1", root), context(4096)).await;
        assert!(refused.is_err(), "{root}: {refused:?}");
    }
    assert!(workspace.0.join("control.txt").is_file());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_cancelled_delete_leaves_the_file() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = delete_roles(&workspace).await?;
    let cancelled = context(4096);
    cancelled.cancel.cancel();

    let result = roles.call(delete_file("c1", "control.txt"), cancelled).await;

    assert_eq!(result.expect_err("cancelled"), ToolError::Cancelled);
    assert!(workspace.0.join("control.txt").is_file());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_direct_call_of_delete_file_runs_once_the_core_approved_it() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(delete_roles(&workspace).await?));
    let state = HostState::native(HostStores::in_memory(), capabilities);

    // A removal has no content to stage, so the core asks permission for its
    // path and then calls it directly.
    let deleted = state
        .call_host_tool(delete_file("c1", "control.txt"))
        .await
        .expect("deleted");

    assert!(!deleted.is_error);
    assert!(!workspace.0.join("control.txt").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_rename_moves_the_file_into_missing_parents() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::write(workspace.0.join("old.txt"), "moved")?;
    let roles = move_roles(&workspace).await?;

    let renamed = roles
        .call(rename_file("c1", "old.txt", "deep/er/new.txt"), context(4096))
        .await
        .expect("rename");

    assert!(!renamed.is_error);
    assert_eq!(text(&renamed), "renamed old.txt -> deep/er/new.txt");
    assert_eq!(renamed.touched_paths, ["old.txt", "deep/er/new.txt"]);
    assert!(!workspace.0.join("old.txt").exists());
    assert_eq!(std::fs::read_to_string(workspace.0.join("deep/er/new.txt"))?, "moved");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_rename_replaces_what_the_new_name_held() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::write(workspace.0.join("old.txt"), "new contents")?;
    std::fs::write(workspace.0.join("taken.txt"), "old contents")?;
    let roles = move_roles(&workspace).await?;

    roles
        .call(rename_file("c1", "old.txt", "taken.txt"), context(4096))
        .await
        .expect("rename");

    assert!(!workspace.0.join("old.txt").exists());
    assert_eq!(std::fs::read_to_string(workspace.0.join("taken.txt"))?, "new contents");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_rename_of_a_missing_source_is_refused() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = move_roles(&workspace).await?;

    let refused = roles
        .call(rename_file("c1", "never.txt", "new.txt"), context(4096))
        .await;

    assert_eq!(refused.expect_err("missing source"), ToolError::Failed);
    assert!(!workspace.0.join("new.txt").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_rename_out_of_the_workspace_is_denied_and_moves_nothing() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let outside = format!(
        "{}-renamed.txt",
        workspace.0.file_name().expect("name").to_string_lossy()
    );
    let roles = move_roles(&workspace).await?;

    let escaped = roles
        .call(
            rename_file("c1", "control.txt", &format!("../{outside}")),
            context(4096),
        )
        .await;

    assert_eq!(escaped.expect_err("escape"), ToolError::Denied);
    assert!(workspace.0.join("control.txt").is_file());
    assert!(!workspace.0.parent().expect("parent").join(outside).exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_rename_into_the_workspace_from_outside_is_denied() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let outside = workspace.0.with_file_name(format!(
        "{}-source.txt",
        workspace.0.file_name().expect("name").to_string_lossy()
    ));
    std::fs::write(&outside, "keep")?;
    let roles = move_roles(&workspace).await?;

    let escaped = roles
        .call(
            rename_file(
                "c1",
                &format!("../{}", outside.file_name().expect("name").to_string_lossy()),
                "inside.txt",
            ),
            context(4096),
        )
        .await;

    assert_eq!(escaped.expect_err("escape"), ToolError::Denied);
    assert_eq!(std::fs::read_to_string(&outside)?, "keep");
    assert!(!workspace.0.join("inside.txt").exists());
    std::fs::remove_file(&outside)?;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_copy_duplicates_the_file_and_leaves_the_source() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::write(workspace.0.join("template.txt"), "hello")?;
    let roles = move_roles(&workspace).await?;

    let copied = roles
        .call(copy_file("c1", "template.txt", "out/copy.txt"), context(4096))
        .await
        .expect("copy");

    assert!(!copied.is_error);
    assert_eq!(text(&copied), "copied template.txt -> out/copy.txt");
    assert_eq!(copied.touched_paths, ["out/copy.txt"]);
    assert_eq!(std::fs::read_to_string(workspace.0.join("template.txt"))?, "hello");
    assert_eq!(std::fs::read_to_string(workspace.0.join("out/copy.txt"))?, "hello");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_approved_copy_replaces_what_the_destination_held() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::write(workspace.0.join("template.txt"), "fresh")?;
    std::fs::write(workspace.0.join("stale.txt"), "stale")?;
    let roles = move_roles(&workspace).await?;

    roles
        .call(copy_file("c1", "template.txt", "stale.txt"), context(4096))
        .await
        .expect("copy");

    assert_eq!(std::fs::read_to_string(workspace.0.join("stale.txt"))?, "fresh");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_copy_of_a_directory_is_refused() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::create_dir_all(workspace.0.join("folder"))?;
    let roles = move_roles(&workspace).await?;

    let refused = roles
        .call(copy_file("c1", "folder", "folder-copy"), context(4096))
        .await;

    assert_eq!(refused.expect_err("not a file"), ToolError::Failed);
    assert!(!workspace.0.join("folder-copy").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_cancelled_rename_or_copy_changes_nothing() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = move_roles(&workspace).await?;

    for call in [
        rename_file("c1", "control.txt", "moved.txt"),
        copy_file("c2", "control.txt", "copied.txt"),
    ] {
        let cancelled = context(4096);
        cancelled.cancel.cancel();
        let result = roles.call(call, cancelled).await;
        assert_eq!(result.expect_err("cancelled"), ToolError::Cancelled);
    }
    assert!(workspace.0.join("control.txt").is_file());
    assert!(!workspace.0.join("moved.txt").exists());
    assert!(!workspace.0.join("copied.txt").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_direct_call_of_rename_or_copy_runs_once_the_core_approved_it() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(move_roles(&workspace).await?));
    let state = HostState::native(HostStores::in_memory(), capabilities);

    // Two paths are approved as one call, which then runs directly.
    let copied = state
        .call_host_tool(copy_file("c1", "control.txt", "copy.txt"))
        .await
        .expect("copied");
    let renamed = state
        .call_host_tool(rename_file("c2", "copy.txt", "moved.txt"))
        .await
        .expect("renamed");

    assert!(!copied.is_error && !renamed.is_error);
    assert!(workspace.0.join("control.txt").is_file());
    assert!(!workspace.0.join("copy.txt").exists());
    assert!(workspace.0.join("moved.txt").is_file());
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

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn startup_refuses_a_mutation_role_when_no_workspace_is_admitted() {
    let error = startup_error(NativeBootstrapOptions {
        tool_components: components([write_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("no workspace was admitted"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn startup_refuses_two_components_that_provide_the_same_mutation_tool() {
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([write_artifact(), write_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("already provided"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn startup_refuses_a_mutation_role_that_the_file_tools_already_provide() {
    let error = startup_error(NativeBootstrapOptions {
        workspace_files: true,
        file_tool_components: Some(support::file_tool_directory()),
        tool_components: components([write_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("already provided"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn native_startup_serves_edit_beside_the_native_read_tool() -> anyhow::Result<()> {
    let state = native_host_state(offline(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([edit_artifact()]),
        ..NativeBootstrapOptions::default()
    }))
    .await?;

    let tools = state.list_host_tools().expect("tools");
    assert_eq!(tools.iter().filter(|tool| tool.name == "edit_file").count(), 1);
    Ok(())
}

#[tokio::test]
async fn startup_refuses_a_component_that_stages_mutations_without_read() {
    let workspace = Workspace::new();
    let lone = workspace.0.join("lone.wasm");
    std::fs::write(
        &lone,
        wat::parse_str(
            r#"(component
                (import "trogonstack:trogonai-tool/workspace-mutate@0.2.0" (instance))
            )"#,
        )
        .expect("wat"),
    )
    .expect("component file");
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([lone]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("lone.wasm"), "{error}");
    assert!(error.contains("without workspace-read"), "{error}");
}

#[tokio::test]
async fn startup_refuses_a_component_that_mixes_mutation_and_search_worlds() {
    let workspace = Workspace::new();
    let mixed = workspace.0.join("mixed.wasm");
    std::fs::write(
        &mixed,
        wat::parse_str(
            r#"(component
                (import "trogonstack:trogonai-tool/workspace-read@0.2.0" (instance))
                (import "trogonstack:trogonai-tool/workspace-mutate@0.2.0" (instance))
                (import "trogonstack:trogonai-tool/workspace-search@0.2.0" (instance))
            )"#,
        )
        .expect("wat"),
    )
    .expect("component file");
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([mixed]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("mixed.wasm"), "{error}");
    assert!(error.contains("no tool-role world combines"), "{error}");
}
