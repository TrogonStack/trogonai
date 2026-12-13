//! Native startup and call path for the `desktop-tool` role: explicit
//! admission, an approved call reaching the injected launcher, and
//! cancellation. No test opens a browser.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use support::required_component;
use trogonai_harness_host::{LaunchOutcome, UrlOpener};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{RichContent, ToolCall, ToolError};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::desktop_service::DesktopAdmission;
use trogonai_harness_wasmtime_host::{
    Capability, HostState, HostStores, HostToolCallContext, NativeBootstrapOptions, NativeCapabilityOptions,
    NativeToolRoles, StoreSelection, ToolComponentPath, native_host_state,
};

struct Recorder(Mutex<Vec<String>>);

#[async_trait]
impl UrlOpener for Recorder {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        self.0.lock().expect("recorder").push(target.to_owned());
        LaunchOutcome::Opened
    }
}

struct Workspace(PathBuf);

static NEXT_WORKSPACE: AtomicUsize = AtomicUsize::new(0);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "trogonai-desktop-component-{}-{}-{}",
            std::process::id(),
            NEXT_WORKSPACE.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("workspace");
        std::fs::write(root.join("note.txt"), "x").expect("note");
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

fn desktop_artifact() -> PathBuf {
    required_component("trogonai-desktop-tool.wasm").expect("component required")
}

async fn roles(workspace: &Workspace, opener: &Arc<Recorder>) -> anyhow::Result<NativeToolRoles> {
    let admission = DesktopAdmission {
        opener: opener.clone(),
        home: None,
    };
    NativeToolRoles::load_admitted(
        &[ToolComponentPath::new(desktop_artifact())?],
        Some(&workspace.0),
        None,
        None,
        None,
        Some(&admission),
    )
    .await
}

fn context() -> HostToolCallContext {
    HostToolCallContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        deadline: Some(Duration::from_secs(10)),
        max_result_bytes: 4096,
    }
}

fn tool_call(id: &str, input_json: &str) -> ToolCall {
    ToolCall {
        session_id: "session".to_owned(),
        turn_id: 1,
        id: id.to_owned(),
        name: "open_file".to_owned(),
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

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built desktop tool components")]
#[tokio::test]
async fn the_role_opens_only_the_approved_target() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let opener = Arc::new(Recorder(Mutex::new(Vec::new())));
    let roles = roles(&workspace, &opener).await?;
    let ok = roles
        .call(tool_call("c1", r#"{"path":"https://example.com/docs"}"#), context())
        .await
        .expect("approved shape");
    assert!(!ok.is_error);
    assert!(matches!(&ok.content[0], RichContent::Text(text) if text == "opened https://example.com/docs"));
    assert_eq!(*opener.0.lock().expect("recorder"), ["https://example.com/docs"]);

    let denied = roles
        .call(tool_call("c2", r#"{"path":"file:///etc/passwd"}"#), context())
        .await
        .expect_err("a scheme the host refuses");
    assert_eq!(denied, ToolError::InvalidRequest);

    let invalid = roles
        .call(tool_call("c3", "{"), context())
        .await
        .expect_err("malformed arguments");
    assert_eq!(invalid, ToolError::InvalidRequest);
    assert_eq!(opener.0.lock().expect("recorder").len(), 1);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built desktop tool components")]
#[tokio::test]
async fn cancelling_the_host_invocation_cancels_the_desktop_role_call() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let opener = Arc::new(Recorder(Mutex::new(Vec::new())));
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles(&workspace, &opener).await?));
    let mut state = HostState::native(HostStores::in_memory(), capabilities);

    let call = state.call_host_tool(tool_call("c1", r#"{"path":"note.txt"}"#));
    state
        .revoke_capability(Capability::ToolCall)
        .expect("revocation cancels every active invocation");

    assert_eq!(call.await.expect_err("cancelled"), ToolError::Cancelled);
    assert!(opener.0.lock().expect("recorder").is_empty());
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

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built desktop tool components")]
#[tokio::test]
async fn startup_refuses_a_desktop_role_when_no_workspace_is_admitted() {
    let error = startup_error(NativeBootstrapOptions {
        admit_desktop: true,
        tool_components: components([desktop_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("no workspace was admitted"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built desktop tool components")]
#[tokio::test]
async fn startup_refuses_a_desktop_role_without_explicit_desktop_admission() {
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        admit_pty: true,
        admit_process: true,
        open_url: true,
        tool_components: components([desktop_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("--admit-desktop"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built desktop tool components")]
#[tokio::test]
async fn startup_refuses_two_components_that_provide_the_same_desktop_tool() {
    let error = startup_error(NativeBootstrapOptions {
        admit_desktop: true,
        admit_workspace: true,
        tool_components: components([desktop_artifact(), desktop_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("already provided"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built desktop tool components")]
#[tokio::test]
async fn native_startup_serves_the_desktop_tool_when_admitted() -> anyhow::Result<()> {
    let state = native_host_state(offline(NativeBootstrapOptions {
        admit_desktop: true,
        admit_workspace: true,
        tool_components: components([desktop_artifact()]),
        ..NativeBootstrapOptions::default()
    }))
    .await?;

    let tools = state.list_host_tools().expect("tools");
    assert_eq!(tools.iter().filter(|tool| tool.name == "open_file").count(), 1);
    Ok(())
}
