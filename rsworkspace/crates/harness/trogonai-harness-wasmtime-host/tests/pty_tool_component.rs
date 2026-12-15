//! Guest-driven proof that the `pty-tool` role is a real host tool behind
//! explicit admission: startup refuses what it cannot serve safely, an approved
//! call runs on a terminal in the workspace, malformed input is refused, and
//! revoking the tool-call capability cancels an in-flight call.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use support::required_component;
use trogonai_harness_host_native::ProcessEnvironment;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{ToolCall, ToolError};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::process_service::HostEnvironment;
use trogonai_harness_wasmtime_host::pty_service::{PtyAdmission, PtyLimits};
use trogonai_harness_wasmtime_host::{
    Capability, HostState, HostStores, HostToolCallContext, NativeBootstrapOptions, NativeCapabilityOptions,
    NativeToolRoles, StoreSelection, ToolComponentPath, native_host_state,
};

const SPAWNED: &str = "spawned.txt";

struct Workspace(PathBuf);

static NEXT_WORKSPACE: AtomicUsize = AtomicUsize::new(0);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "trogonai-pty-component-{}-{}-{}",
            std::process::id(),
            NEXT_WORKSPACE.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("workspace");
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

fn pty_artifact() -> PathBuf {
    required_component("trogonai-pty-tool.wasm").expect("component required")
}

async fn roles(workspace: &Workspace) -> anyhow::Result<NativeToolRoles> {
    let admission = PtyAdmission {
        environment: HostEnvironment::from_environment(&ProcessEnvironment),
        limits: PtyLimits::default(),
    };
    NativeToolRoles::load_admitted(
        &[ToolComponentPath::new(pty_artifact())?],
        Some(&workspace.0),
        None,
        None,
        Some(&admission),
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

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built pty tool components")]
#[tokio::test]
async fn the_role_runs_the_approved_command_and_refuses_malformed_input() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let roles = roles(&workspace).await?;
    let call = tool_call(
        "terminal_run",
        "c1",
        &serde_json::json!({"command": format!("echo hello; touch {SPAWNED}")}).to_string(),
    );
    let ok = roles.call(call, context(4096)).await.expect("approved shape");
    assert!(!ok.is_error);
    assert!(workspace.0.join(SPAWNED).exists());
    assert!(
        matches!(&ok.content[0], trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::RichContent::Text(text) if text.starts_with("hello\n") && text.ends_with("[exit code: 0]"))
    );

    let invalid = roles
        .call(tool_call("terminal_run", "c2", "{"), context(4096))
        .await
        .expect_err("malformed arguments");
    assert_eq!(invalid, ToolError::InvalidRequest);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built pty tool components")]
#[tokio::test]
async fn cancelling_the_host_invocation_cancels_the_pty_role_call() -> anyhow::Result<()> {
    let workspace = Workspace::new();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.info())
        .with_tool_roles(Arc::new(roles(&workspace).await?));
    let mut state = HostState::native(HostStores::in_memory(), capabilities);

    let call = state.call_host_tool(tool_call(
        "terminal_run",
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

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built pty tool components")]
#[tokio::test]
async fn startup_refuses_a_pty_role_when_no_workspace_is_admitted() {
    let error = startup_error(NativeBootstrapOptions {
        admit_pty: true,
        tool_components: components([pty_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("no workspace was admitted"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built pty tool components")]
#[tokio::test]
async fn startup_refuses_a_pty_role_without_explicit_pty_admission() {
    let error = startup_error(NativeBootstrapOptions {
        admit_workspace: true,
        tool_components: components([pty_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("--admit-pty"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built pty tool components")]
#[tokio::test]
async fn startup_refuses_two_components_that_provide_the_same_pty_tool() {
    let error = startup_error(NativeBootstrapOptions {
        admit_pty: true,
        admit_workspace: true,
        tool_components: components([pty_artifact(), pty_artifact()]),
        ..NativeBootstrapOptions::default()
    })
    .await;
    assert!(error.contains("already provided"), "{error}");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built pty tool components")]
#[tokio::test]
async fn native_startup_serves_the_pty_tool_when_admitted() -> anyhow::Result<()> {
    let state = native_host_state(offline(NativeBootstrapOptions {
        admit_pty: true,
        admit_workspace: true,
        tool_components: components([pty_artifact()]),
        ..NativeBootstrapOptions::default()
    }))
    .await?;

    let tools = state.list_host_tools().expect("tools");
    assert_eq!(tools.iter().filter(|tool| tool.name == "terminal_run").count(), 1);
    Ok(())
}
