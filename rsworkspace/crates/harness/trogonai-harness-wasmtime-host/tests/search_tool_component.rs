//! Guest-driven proof that the `search-tool` roles are real host tools: the
//! model's grep call is served by the role behind the permission flow, its
//! result reaches the follow-up request, and startup refuses what it cannot
//! serve safely.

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
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{RichContent, ToolCall, ToolError};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Disposition, Observation, PermissionChoice, SessionEvent, TurnOutcome,
};
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::{
    ApprovalPolicy, LabelArgKind, PermissionTarget, Risk,
};
use trogonai_harness_wasmtime_host::{
    Capability, HostProviderBackend, HostState, HostStores, HostToolCallContext, NativeBootstrapOptions,
    NativeCapabilityOptions, NativeToolRoles, StoreScope, StoreSelection, ToolComponentPath, embed, embed_linker,
    engine, native_host_state, store,
};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, Source, StreamConsumer, StreamResult};

const MARKER: &str = "TROGONAI_ROLE_SEARCH_CONTROL";

struct Workspace(PathBuf);

static NEXT_WORKSPACE: AtomicUsize = AtomicUsize::new(0);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "trogonai-search-component-{}-{}-{}",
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

fn grep_artifact() -> PathBuf {
    required_component("trogonai-grep-tool.wasm")
}

fn glob_artifact() -> PathBuf {
    required_component("trogonai-glob-tool.wasm")
}

async fn roles(workspace: &Workspace) -> anyhow::Result<NativeToolRoles> {
    NativeToolRoles::load(
        &[
            ToolComponentPath::new(grep_artifact())?,
            ToolComponentPath::new(glob_artifact())?,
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

struct SearchBackend {
    requests: Mutex<Vec<ProviderRequest>>,
    streams: AtomicUsize,
}

impl SearchBackend {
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
                if tool_name.as_str() == "grep_files"
                    && content.as_str() != trogonai_harness_types::ToolDeferral::ContextChanged.output()
        )
    })
}

#[async_trait]
impl HostProviderBackend for SearchBackend {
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
                Ok(StreamEvent::Content("searched".to_owned())),
                Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    content: Some("searched".to_owned()),
                    finish_reason: Some(FinishReason::Stop),
                    ..ProviderCompletion::default()
                }))),
            ])));
        }
        let call = ModelToolCall::local(
            ToolCallId::new(format!("role-grep-{turn}")).expect("call id"),
            ToolName::new("grep_files").expect("name"),
            r#"{"pattern":"TROGONAI_ROLE_SEARCH_CONTROL"}"#.to_owned(),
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
    backend: Arc<SearchBackend>,
    permissions: Vec<(String, String)>,
    events: Vec<SessionEvent>,
}

async fn drive_turn(choice: PermissionChoice) -> anyhow::Result<Turn> {
    let embed_path = required_component("trogonai-embed.wasm");
    let engine = engine()?;
    let component = Component::from_file(&engine, embed_path)?;
    let workspace = Workspace::new();
    let backend = SearchBackend::new();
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

    let (permissions, events) = tokio::time::timeout(support::HANG_GUARD, async {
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
                        "Find the control marker.".to_owned(),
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

fn search_results(request: &ProviderRequest) -> Vec<(&str, ToolStatus)> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            ProviderMessage::ToolResult {
                tool_name,
                content,
                status,
                ..
            } if tool_name.as_str() == "grep_files" => Some((content.as_str(), *status)),
            _ => None,
        })
        .collect()
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn an_approved_model_grep_is_served_by_the_role_and_feeds_the_follow_up_request() -> anyhow::Result<()> {
    let turn = drive_turn(PermissionChoice::AllowOnce).await?;

    assert_eq!(turn.permissions.len(), 1, "{:?}", turn.permissions);
    assert!(turn.permissions[0].0.starts_with("role-grep-"));
    assert_eq!(turn.permissions[0].1, "grep_files");
    assert!(matches!(
        turn.events.last().map(|event| &event.event),
        Some(Observation::TurnFinished(TurnOutcome::Completed))
    ));

    let requests = turn.backend.requests.lock().expect("requests");
    for tool in ["grep_files", "glob_files"] {
        assert!(
            requests[0]
                .tools
                .iter()
                .any(|advertised| advertised.name.as_str() == tool),
            "the role's descriptor for {tool} must reach the model"
        );
    }
    let results = search_results(requests.last().expect("follow-up request"));
    let served = results
        .iter()
        .find(|(content, _)| content.contains("control.txt:1: TROGONAI_ROLE_SEARCH_CONTROL"))
        .expect("the role's match feeds the follow-up request");
    assert_eq!(served.1, ToolStatus::Success);
    assert!(
        served.0.contains("[grep] 1 matches for TROGONAI_ROLE_SEARCH_CONTROL\n"),
        "{}",
        served.0
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_rejected_permission_keeps_the_search_role_from_running() -> anyhow::Result<()> {
    let turn = drive_turn(PermissionChoice::RejectOnce).await?;

    assert_eq!(turn.permissions.len(), 1, "{:?}", turn.permissions);
    let requests = turn.backend.requests.lock().expect("requests");
    let results = search_results(requests.last().expect("follow-up request"));
    assert!(!results.is_empty(), "the model hears the refusal");
    assert!(
        results
            .iter()
            .all(|(content, status)| !content.contains(MARKER) && *status == ToolStatus::Denied),
        "{results:?}"
    );
    for (content, _) in results {
        let denial: serde_json::Value = serde_json::from_str(content)?;
        assert_eq!(denial["error"]["reason"], "user_denied");
        assert_eq!(denial["error"]["tool_name"], "grep_files");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn role_outcomes_keep_success_denial_invalid_and_cancelled_distinct() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;

    let grep = roles
        .call(
            tool_call("grep_files", "c1", r#"{"pattern":"TROGONAI_ROLE_SEARCH"}"#),
            context(4096),
        )
        .await
        .expect("grep");
    assert!(!grep.is_error);
    assert!(matches!(&grep.content[0], RichContent::Text(text) if text.contains(MARKER)));

    let glob = roles
        .call(tool_call("glob_files", "c2", r#"{"pattern":"*.txt"}"#), context(4096))
        .await
        .expect("glob");
    assert!(matches!(&glob.content[0], RichContent::Text(text) if text.contains("control.txt\n")));

    let escaped = roles
        .call(
            tool_call("grep_files", "c3", r#"{"pattern":"x","path":"../"}"#),
            context(4096),
        )
        .await;
    assert_eq!(escaped.expect_err("escape"), ToolError::Denied);

    let invalid = roles
        .call(tool_call("glob_files", "c4", "{"), context(4096))
        .await
        .expect_err("malformed arguments");
    assert_eq!(invalid, ToolError::InvalidRequest);

    let cancelled = HostToolCallContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        ..context(4096)
    };
    cancelled.cancel.cancel();
    let result = roles
        .call(tool_call("grep_files", "c5", r#"{"pattern":"x"}"#), cancelled)
        .await;
    assert_eq!(result.expect_err("cancelled"), ToolError::Cancelled);
    Ok(())
}

async fn text_of(roles: &NativeToolRoles, id: &str, input_json: &str) -> Result<String, ToolError> {
    let result = roles
        .call(tool_call("grep_files", id, input_json), context(64 * 1024))
        .await?;
    match &result.content[0] {
        RichContent::Text(text) => Ok(text.clone()),
        other => panic!("a search answers with text: {other:?}"),
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn the_role_shapes_grep_output_with_mode_offset_context_and_a_rebound_cursor() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    std::fs::write(workspace.0.join("a.txt"), "one\nneedle\nthree\nneedle\n")?;
    std::fs::write(workspace.0.join("b.txt"), "needle\n")?;
    let roles = roles(&workspace).await?;

    let counted = text_of(&roles, "c1", r#"{"pattern":"needle","mode":"count"}"#).await?;
    assert_eq!(counted, "[grep] count 3 matching lines in 2 files for needle\n");

    let files = text_of(&roles, "c2", r#"{"pattern":"needle","mode":"files_with_matches"}"#).await?;
    assert!(files.contains("[grep] 2 files with matches for needle\n"), "{files}");

    let context = text_of(
        &roles,
        "c3",
        r#"{"pattern":"needle","path":"a.txt","context_lines":1,"head_limit":1}"#,
    )
    .await?;
    assert!(
        context.contains("   a.txt:1- one\n - a.txt:2: needle\n   a.txt:3- three\n"),
        "{context}"
    );

    let offset = text_of(&roles, "c4", r#"{"pattern":"needle","offset":2}"#).await?;
    assert!(offset.contains("(showing 3-3 of 3)"), "{offset}");

    let start = context.find("cursor \"").expect("a cursor") + "cursor \"".len();
    let cursor = &context[start..start + context[start..].find('"').expect("quote")];
    let rebound = text_of(
        &roles,
        "c5",
        &format!(r#"{{"pattern":"needle","path":"a.txt","head_limit":1,"cursor":"{cursor}"}}"#),
    )
    .await;
    assert_eq!(rebound.expect_err("rebound"), ToolError::InvalidRequest);
    let same = text_of(
        &roles,
        "c6",
        &format!(r#"{{"pattern":"needle","path":"a.txt","context_lines":1,"head_limit":1,"cursor":"{cursor}"}}"#),
    )
    .await?;
    assert!(same.contains(" - a.txt:4: needle"), "{same}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_role_searches_only_the_admitted_workspace_not_ids_the_guest_names() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;
    let mut request = tool_call("grep_files", "c1", r#"{"pattern":"TROGONAI_ROLE_SEARCH"}"#);
    request.workspace_ids = vec!["some-other-workspace".to_owned()];

    let found = roles.call(request, context(4096)).await.expect("grep");

    assert!(matches!(&found.content[0], RichContent::Text(text) if text.contains(MARKER)));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn each_search_role_is_labelled_after_the_pattern_it_looks_for() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;

    let mut labels: Vec<_> = roles
        .definitions()
        .into_iter()
        .map(|definition| {
            let presentation = definition.presentation;
            (
                definition.name,
                presentation.action_label,
                presentation.completed_action_label,
                matches!(presentation.label_arg_kind, LabelArgKind::Pattern),
            )
        })
        .collect();
    labels.sort();
    assert_eq!(
        labels,
        [
            ("glob_files".to_owned(), "Finding".to_owned(), "Found".to_owned(), true),
            (
                "grep_files".to_owned(),
                "Searching for".to_owned(),
                "Searched for".to_owned(),
                true
            ),
        ]
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn cancelling_the_host_invocation_cancels_the_search_role_call() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles(&workspace).await?));
    let mut state = HostState::native(HostStores::in_memory(), capabilities);

    let call = state.call_host_tool(tool_call("grep_files", "c1", r#"{"pattern":"x"}"#));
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

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn native_startup_serves_search_roles_beside_the_file_tools() -> anyhow::Result<()> {
    use trogonai_harness_host::Environment as _;
    use trogonai_harness_host_native::ProcessEnvironment;

    // Native startup admits the process working directory. Isolate it from other tests.
    let child = "TROGONAI_SEARCH_BOOTSTRAP_CHILD";
    if !ProcessEnvironment.contains(child) {
        let workspace = Workspace::new();
        let home = tempfile::tempdir()?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "native_startup_serves_search_roles_beside_the_file_tools"])
            .current_dir(&workspace.0)
            .env(child, "1")
            .env("TROGONAI_AGENT_HOME", home.path().canonicalize()?.join("profile"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return Ok(());
    }

    let state = native_host_state(offline(NativeBootstrapOptions {
        workspace_files: true,
        file_tool_components: Some(support::file_tool_directory()),
        tool_components: components([grep_artifact(), glob_artifact(), candidate_component()]),
        ..NativeBootstrapOptions::default()
    }))
    .await?;

    let tools = state.list_host_tools().expect("tools");
    for name in ["read_file", "grep_files", "glob_files", "candidate_files"] {
        assert_eq!(tools.iter().filter(|tool| tool.name == name).count(), 1, "{name}");
    }
    let found = state
        .call_host_tool(tool_call(
            "grep_files",
            "c1",
            &serde_json::json!({"pattern": MARKER, "path": "."}).to_string(),
        ))
        .await
        .expect("search the admitted workspace");
    assert!(
        matches!(&found.content[0], RichContent::Text(text) if text.contains("control.txt:") && text.contains(MARKER))
    );
    let listing = state
        .call_host_tool(tool_call("candidate_files", "c2", "{}"))
        .await
        .expect("list the admitted workspace");
    let [RichContent::Text(text)] = listing.content.as_slice() else {
        panic!("expected a candidate page");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(text)?["paths"],
        serde_json::json!(["control.txt"])
    );
    assert!(!text.contains(MARKER));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn startup_refuses_a_search_role_when_no_workspace_is_admitted() {
    let error = startup_error(NativeBootstrapOptions {
        tool_components: components([grep_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("no workspace was admitted"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn startup_refuses_two_components_that_provide_the_same_search_tool() {
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([grep_artifact(), grep_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("already provided"), "{error}");
}

#[tokio::test]
async fn startup_refuses_a_component_that_matches_no_supported_world() {
    let workspace = Workspace::new();
    let odd = workspace.0.join("odd.wasm");
    std::fs::write(
        &odd,
        wat::parse_str(
            r#"(component
                (import "trogonstack:trogonai-tool/pty@0.2.0" (instance (export "run" (func))))
                (import "trogonstack:trogonai-tool/process@0.2.0" (instance (export "run" (func))))
            )"#,
        )
        .expect("wat"),
    )
    .expect("component file");
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([odd]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("odd.wasm"), "{error}");
    assert!(error.contains("no tool-role world combines"), "{error}");
}

#[tokio::test]
async fn startup_refuses_a_component_that_mixes_read_and_search_worlds() {
    let workspace = Workspace::new();
    let mixed = workspace.0.join("mixed.wasm");
    std::fs::write(
        &mixed,
        wat::parse_str(
            r#"(component
                (import "trogonstack:trogonai-tool/workspace-read@0.2.0" (instance))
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

fn candidate_component() -> PathBuf {
    required_component("trogonai-candidates-tool.wasm")
}

async fn candidate_page(
    roles: &NativeToolRoles,
    input: serde_json::Value,
    limit: u64,
) -> Result<serde_json::Value, ToolError> {
    let request = tool_call("candidate_files", "candidate", &input.to_string());
    let result = roles.call(request, context(limit)).await?;
    assert!(!result.is_error);
    let [RichContent::Text(text)] = result.content.as_slice() else {
        panic!("a candidate listing returns one text page");
    };
    assert!(text.len() as u64 <= limit);
    assert!(!text.contains(MARKER), "file contents must stay private");
    Ok(serde_json::from_str(text).expect("structured candidate page"))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn candidate_files_pages_only_paths_under_the_admitted_root() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let directory = workspace.0.join("src");
    std::fs::create_dir(&directory)?;
    for name in ["a.rs", "b.rs", "other.txt"] {
        std::fs::write(directory.join(name), MARKER)?;
    }
    std::fs::write(workspace.0.join("outside.rs"), MARKER)?;
    let roles = NativeToolRoles::load(&components([candidate_component()]), Some(&workspace.0)).await?;
    let definitions = roles.definitions();
    let [definition] = definitions.as_slice() else {
        panic!("one search component declares one tool");
    };
    assert_eq!(definition.name, "candidate_files");
    assert!(definition.requires_approval);
    assert!(matches!(definition.risk, Risk::ReadOnly));
    assert!(matches!(definition.approval_policy, ApprovalPolicy::Standard));
    assert!(matches!(
        definition.permission_target,
        PermissionTarget::PathOptionalExisting
    ));
    assert!(matches!(definition.presentation.label_arg_kind, LabelArgKind::Path));
    let schema: serde_json::Value = serde_json::from_str(&definition.input_schema_json)?;
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["head_limit"]["maximum"], 100);
    assert!(schema["properties"].get("pattern").is_none());

    let byte_limited = candidate_page(&roles, serde_json::json!({"path":"src","include":"*.rs"}), 550).await?;
    assert_eq!(byte_limited["paths"], serde_json::json!(["src/a.rs"]));
    assert!(byte_limited["cursor"].is_string());
    assert_eq!(byte_limited["truncated"], true);

    let mut query = serde_json::json!({"path":"src","include":"*.rs","head_limit":1});
    let first = candidate_page(&roles, query.clone(), 4096).await?;
    assert_eq!(first["paths"], serde_json::json!(["src/a.rs"]));
    assert_eq!(first["truncated"], true);
    assert_eq!(first["incomplete"], false);
    assert!(first["cursor"].is_string());
    query["cursor"] = first["cursor"].clone();
    let last = candidate_page(&roles, query.clone(), 4096).await?;
    assert_eq!(last["paths"], serde_json::json!(["src/b.rs"]));
    assert_eq!(last["truncated"], false);
    assert!(last["cursor"].is_null());

    query["include"] = serde_json::json!("*.txt");
    assert_eq!(
        candidate_page(&roles, query, 4096).await,
        Err(ToolError::InvalidRequest)
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn candidate_files_rejects_undeclared_inputs_and_ungranted_roots() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let paths = components([candidate_component()]);
    let error = NativeToolRoles::load(&paths, None).await.expect_err("missing grant");
    assert!(format!("{error:#}").contains("no workspace was admitted"));
    let roles = NativeToolRoles::load(&paths, Some(&workspace.0)).await?;
    for input in [
        serde_json::json!({"include":"a".repeat(64 * 1024)}),
        serde_json::json!({"head_limit":0}),
        serde_json::json!({"head_limit":101}),
        serde_json::json!({"cursor":"forged"}),
        serde_json::json!({"path":""}),
        serde_json::json!({"semantic":"unavailable"}),
        serde_json::json!({"pattern":"unavailable"}),
    ] {
        assert_eq!(
            candidate_page(&roles, input, 4096).await,
            Err(ToolError::InvalidRequest)
        );
    }
    let outside = Workspace::new();
    for path in [PathBuf::from("../"), outside.0.clone()] {
        let input = serde_json::json!({"path": path});
        assert_eq!(candidate_page(&roles, input, 4096).await, Err(ToolError::Denied));
    }
    assert_eq!(
        candidate_page(&roles, serde_json::json!({}), 512).await,
        Err(ToolError::Failed)
    );
    Ok(())
}
