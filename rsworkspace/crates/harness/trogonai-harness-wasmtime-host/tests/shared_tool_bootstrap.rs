//! Native bootstrap shares compiled code while each host admits its own workspace.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

mod support;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use support::required_component;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{
    RichContent, ToolCall, ToolError, ToolResult,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai_tool::types::HostReplayPolicy;
use trogonai_harness_wasmtime_host::{
    CompiledToolRoles, HostState, NativeBootstrapOptions, StoreSelection, ToolComponentPath,
    native_host_state_with_compiled_tools,
};

const CHILD_ROOT: &str = "TROGONAI_AGENT_SHARED_TOOL_BOOTSTRAP_ROOT";
const VERIFIED: &str = "SHARED_TOOL_BOOTSTRAP_VERIFIED";

fn options() -> NativeBootstrapOptions {
    NativeBootstrapOptions {
        session_store: StoreSelection::Memory,
        oauth_store: StoreSelection::Memory,
        config_store: StoreSelection::Memory,
        prompt_history: StoreSelection::Memory,
        result_store: StoreSelection::Memory,
        admit_workspace: true,
        ..NativeBootstrapOptions::default()
    }
}

fn read(session: &str, id: &str, path: &str) -> ToolCall {
    let input_json = serde_json::json!({ "path": path }).to_string();
    ToolCall {
        session_id: session.to_owned(),
        turn_id: 1,
        id: id.to_owned(),
        name: "read_file".to_owned(),
        input_byte_length: u64::try_from(input_json.len()).expect("input length"),
        input_json,
        workspace_ids: vec!["untrusted-workspace".to_owned()],
        max_result_bytes: 1024,
        deadline_after_nanos: Some(10_000_000_000),
        cancelled: false,
        replay_policy: HostReplayPolicy::Never,
        metadata: Vec::new(),
    }
}

fn assert_marker(result: &ToolResult, expected: &str, forbidden: &str) {
    assert!(!result.is_error);
    let text: String = result
        .content
        .iter()
        .filter_map(|content| match content {
            RichContent::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains(expected), "read must contain its workspace marker");
    assert!(
        !text.contains(forbidden),
        "read must not contain another host's workspace marker"
    );
    assert_eq!(result.read.as_ref().expect("read evidence").path, "control.txt");
}

async fn boot_at(root: &Path, compiled: &Arc<CompiledToolRoles>) -> anyhow::Result<HostState> {
    std::env::set_current_dir(root)?;
    native_host_state_with_compiled_tools(options(), compiled.clone()).await
}

async fn startup_error(options: NativeBootstrapOptions, compiled: &Arc<CompiledToolRoles>) -> String {
    match native_host_state_with_compiled_tools(options, compiled.clone()).await {
        Ok(_) => panic!("startup must be refused"),
        Err(error) => format!("{error:#}"),
    }
}

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn shared_compiled_bootstrap_keeps_each_hosts_admission_after_artifact_removal() -> anyhow::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = std::fs::canonicalize(temporary.path())?;
    let log_path = root.join("bootstrap.log");
    let log = std::fs::File::create(&log_path)?;
    let mut child = OwnedChild(
        Command::new(std::env::current_exe()?)
            .args(["--exact", "shared_tool_bootstrap_child", "--ignored", "--nocapture"])
            .env(CHILD_ROOT, &root)
            .env("TROGONAI_AGENT_HOME", root.join("profile"))
            .current_dir(&root)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?,
    );
    let exit = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(exit) = child.0.try_wait()? {
                return Ok::<_, std::io::Error>(exit);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if exit.is_err() {
        child.0.kill()?;
        child.0.wait()?;
    }
    let output = std::fs::read_to_string(log_path)?;
    let exit = exit.unwrap_or_else(|_| panic!("bootstrap child exceeded 60 seconds: {output}"))?;
    assert!(exit.success(), "bootstrap child failed: {output}");
    assert!(output.contains(VERIFIED), "bootstrap child did not finish: {output}");
    Ok(())
}

#[tokio::test]
#[ignore = "isolated subprocess invoked by the owning bootstrap test"]
async fn shared_tool_bootstrap_child() -> anyhow::Result<()> {
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT).expect("test-owned child root"));
    assert!(root.is_absolute());
    assert_eq!(
        std::env::var_os("TROGONAI_AGENT_HOME"),
        Some(root.join("profile").into_os_string()),
        "child must use its test-owned profile"
    );
    let first_root = root.join("first");
    let second_root = root.join("second");
    std::fs::create_dir(&first_root)?;
    std::fs::create_dir(&second_root)?;
    let first_marker = "bootstrap-first-workspace";
    let second_marker = "bootstrap-second-workspace";
    std::fs::write(first_root.join("control.txt"), first_marker)?;
    std::fs::write(second_root.join("control.txt"), second_marker)?;
    let artifact = required_component("trogonai-workspace-read-tool.wasm").expect("component required");
    let copied_artifact = root.join("read-role.wasm");
    std::fs::copy(&artifact, &copied_artifact)?;
    let compiled = Arc::new(CompiledToolRoles::load(&[ToolComponentPath::new(&copied_artifact)?]).await?);
    std::fs::remove_file(&copied_artifact)?;
    assert!(!copied_artifact.exists());

    let first = boot_at(&first_root, &compiled).await?;
    let second = boot_at(&second_root, &compiled).await?;
    let first_read = first
        .call_host_tool(read("first-session", "first-read", "control.txt"))
        .await
        .expect("shared read_file must be served after both native bootstraps succeed");
    assert_marker(&first_read, first_marker, second_marker);
    let second_read = second
        .call_host_tool(read("second-session", "second-read", "control.txt"))
        .await
        .expect("second host must serve the shared read tool");
    assert_marker(&second_read, second_marker, first_marker);
    assert_eq!(
        first
            .call_host_tool(read("first-session", "escape", "../second/control.txt"))
            .await
            .expect_err("shared code cannot grant another host's workspace"),
        ToolError::Denied
    );

    let missing_admission = startup_error(
        NativeBootstrapOptions {
            admit_workspace: false,
            ..options()
        },
        &compiled,
    )
    .await;
    assert!(
        missing_admission.contains("no workspace was admitted"),
        "{missing_admission}"
    );
    // The file tools come from component paths, which compiled tool code
    // cannot be mixed with.
    let file_tools = startup_error(
        NativeBootstrapOptions {
            workspace_files: true,
            ..options()
        },
        &compiled,
    )
    .await;
    assert!(
        file_tools.contains("--allow-workspace-files") && file_tools.contains("compiled"),
        "{file_tools}"
    );
    let mixed_sources = startup_error(
        NativeBootstrapOptions {
            tool_components: vec![ToolComponentPath::new(artifact)?],
            ..options()
        },
        &compiled,
    )
    .await;
    assert!(
        mixed_sources.contains("compiled") && mixed_sources.contains("path"),
        "simultaneous compiled and path sources must be refused explicitly: {mixed_sources}"
    );

    drop(first);
    drop(compiled);
    let retained_read = second
        .call_host_tool(read("second-session", "retained", "control.txt"))
        .await
        .expect("second host must retain its shared code after sibling drop");
    assert_marker(&retained_read, second_marker, first_marker);
    println!("{VERIFIED}");
    Ok(())
}

const BUDGET_VERIFIED: &str = "NATIVE_TOOL_ROLE_BUDGET_VERIFIED";

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn native_bootstrap_applies_independent_tool_role_budgets() -> anyhow::Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = std::fs::canonicalize(temporary.path())?;
    let log_path = root.join("budget-bootstrap.log");
    let log = std::fs::File::create(&log_path)?;
    let mut child = OwnedChild(
        Command::new(std::env::current_exe()?)
            .args(["--exact", "native_tool_role_budget_child", "--ignored", "--nocapture"])
            .env(CHILD_ROOT, &root)
            .env("TROGONAI_AGENT_HOME", root.join("profile"))
            .current_dir(&root)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?,
    );
    let exit = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(exit) = child.0.try_wait()? {
                return Ok::<_, std::io::Error>(exit);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if exit.is_err() {
        child.0.kill()?;
        child.0.wait()?;
    }
    let output = std::fs::read_to_string(log_path)?;
    let exit = exit.unwrap_or_else(|_| panic!("budget bootstrap child exceeded 60 seconds: {output}"))?;
    assert!(exit.success(), "budget bootstrap child failed: {output}");
    assert!(
        output.contains(BUDGET_VERIFIED),
        "budget child did not finish: {output}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "isolated subprocess invoked by the owning budget bootstrap test"]
async fn native_tool_role_budget_child() -> anyhow::Result<()> {
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT).expect("test-owned child root"));
    assert!(root.is_absolute());
    assert_eq!(
        std::env::var_os("TROGONAI_AGENT_HOME"),
        Some(root.join("profile").into_os_string())
    );
    let bounded_root = root.join("bounded");
    let default_root = root.join("default");
    std::fs::create_dir(&bounded_root)?;
    std::fs::create_dir(&default_root)?;
    let bounded_marker = "budget-bounded-workspace";
    let default_marker = "budget-default-workspace";
    std::fs::write(bounded_root.join("control.txt"), bounded_marker)?;
    std::fs::write(default_root.join("control.txt"), default_marker)?;
    let artifact = required_component("trogonai-workspace-read-tool.wasm").expect("component required");
    let copied_artifact = root.join("budget-read-role.wasm");
    std::fs::copy(&artifact, &copied_artifact)?;
    let compiled = Arc::new(CompiledToolRoles::load(&[ToolComponentPath::new(&copied_artifact)?]).await?);
    std::fs::remove_file(&copied_artifact)?;
    assert!(!copied_artifact.exists());

    let default = boot_at(&default_root, &compiled).await?;
    let default_read = default
        .call_host_tool(read("default-session", "control", "control.txt"))
        .await
        .expect("the existing default budget still permits the real read component");
    assert_marker(&default_read, default_marker, bounded_marker);
    assert_eq!(
        default
            .call_host_tool(read("default-session", "escape", "../bounded/control.txt"))
            .await
            .expect_err("shared compiled code does not grant another workspace"),
        ToolError::Denied
    );

    std::env::set_current_dir(&bounded_root)?;
    let tight = trogonai_harness_wasmtime_host::ResourceBudget {
        memory_bytes: 0,
        ..trogonai_harness_wasmtime_host::ResourceBudget::default()
    };
    let missing_admission = startup_error(
        NativeBootstrapOptions {
            admit_workspace: false,
            tool_role_budget: tight,
            ..options()
        },
        &compiled,
    )
    .await;
    assert!(
        missing_admission.contains("no workspace was admitted"),
        "{missing_admission}"
    );
    let bounded = native_host_state_with_compiled_tools(
        NativeBootstrapOptions {
            tool_role_budget: tight,
            ..options()
        },
        compiled.clone(),
    )
    .await?;
    assert_eq!(
        bounded
            .call_host_tool(read("bounded-session", "bounded", "control.txt"))
            .await
            .expect_err("native bootstrap must apply the explicitly admitted tool-role memory budget"),
        ToolError::Failed
    );

    let from_paths = trogonai_harness_wasmtime_host::native_host_state(NativeBootstrapOptions {
        tool_components: vec![ToolComponentPath::new(&artifact)?],
        tool_role_budget: tight,
        ..options()
    })
    .await?;
    assert_eq!(
        from_paths
            .call_host_tool(read("path-session", "path-bounded", "control.txt"))
            .await
            .expect_err("path-loaded tool roles must receive the same explicit budget"),
        ToolError::Failed
    );

    let default_after_refusal = default
        .call_host_tool(read("default-session", "after-refusal", "control.txt"))
        .await
        .expect("a sibling's refused store must not lower this host's budget");
    assert_marker(&default_after_refusal, default_marker, bounded_marker);
    drop(bounded);
    drop(from_paths);
    drop(compiled);
    assert!(!copied_artifact.exists());
    let retained = default
        .call_host_tool(read("default-session", "after-drop", "control.txt"))
        .await
        .expect("the default host retains independent code and budget after sibling drop");
    assert_marker(&retained, default_marker, bounded_marker);
    println!("{BUDGET_VERIFIED}");
    Ok(())
}
