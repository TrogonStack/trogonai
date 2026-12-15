//! Guest-driven coverage for the active `desktop-tool` role. The launcher is
//! always a recording fake: no test opens a browser or an application.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use support::required_component;
use trogonai_harness_host::{LaunchOutcome, UrlOpener};
use trogonai_harness_wasmtime_host::desktop_service::{DesktopAdmission, DesktopGrant, DesktopRequest};
use trogonai_harness_wasmtime_host::engine;
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, LabelArgKind, PermissionTarget, Risk,
};
use trogonai_harness_wasmtime_host::tool_role::{
    ToolRoleCall, ToolRoleRun, ToolRoleState, describe_and_call, load_tool_component,
};
use trogonai_harness_wasmtime_host::workspace_files::WorkspaceFileLimits;
use wasmtime::Engine;
use wasmtime::component::Component;

const NAME: &str = "open_file";

struct Recorder {
    seen: Mutex<Vec<String>>,
    outcome: LaunchOutcome,
}

impl Recorder {
    fn new(outcome: LaunchOutcome) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            outcome,
        })
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("recorder").clone()
    }
}

#[async_trait]
impl UrlOpener for Recorder {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        self.seen.lock().expect("recorder").push(target.to_owned());
        self.outcome
    }
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let path = std::env::temp_dir().join(format!("trogonai-desktop-tool-{label}-{stamp}"));
        fs::create_dir_all(path.join("workspace")).expect("temporary root");
        fs::write(path.join("workspace").join("note.txt"), "hello").expect("note");
        fs::write(path.join("outside.txt"), "outside").expect("outside");
        Self(path)
    }

    fn workspace(&self) -> PathBuf {
        self.0.join("workspace")
    }

    fn canonical(&self, relative: &str) -> String {
        self.0
            .canonicalize()
            .expect("root")
            .join(relative)
            .to_str()
            .expect("utf8")
            .to_owned()
    }

    fn state_with(
        &self,
        opener: &Arc<Recorder>,
        authorize: impl Fn(&DesktopRequest) -> bool + Send + Sync + 'static,
    ) -> ToolRoleState {
        let admission = DesktopAdmission {
            opener: opener.clone(),
            home: Some(self.0.clone()),
        };
        let grant = DesktopGrant::new(&self.workspace(), &admission).expect("grant");
        ToolRoleState::new(WorkspaceFileLimits::default()).with_desktop_policy(grant, authorize)
    }

    fn approving(&self, opener: &Arc<Recorder>) -> ToolRoleState {
        self.state_with(opener, |_| true)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn input(path: &str) -> String {
    serde_json::json!({ "path": path }).to_string()
}

fn call(input_json: &str) -> ToolRoleCall {
    ToolRoleCall {
        session: "r-session".to_owned(),
        turn: 1,
        call: "q-call".to_owned(),
        workspaces: vec!["workspace-0".to_owned()],
        max_input_bytes: 64 * 1024,
        max_result_bytes: 1024 * 1024,
        deadline_after: Some(Duration::from_secs(30)),
        name: NAME.to_owned(),
        input_json: input_json.to_owned(),
    }
}

fn built() -> anyhow::Result<Option<(Engine, Component)>> {
    let Some(path) = required_component("trogonai-desktop-tool.wasm") else {
        return Ok(None);
    };
    let engine = engine()?;
    let component =
        load_tool_component(&engine, &path).map_err(|error| anyhow::anyhow!("tool component load refused: {error}"))?;
    Ok(Some((engine, component)))
}

async fn run(state: ToolRoleState, path: &str) -> anyhow::Result<Option<ToolRoleRun>> {
    let Some((engine, component)) = built()? else {
        return Ok(None);
    };
    Ok(Some(
        describe_and_call(&engine, &component, state, call(&input(path))).await?,
    ))
}

fn failure(run: ToolRoleRun) -> CallError {
    run.outcome.expect_err("the guest must refuse this call")
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn the_desktop_role_describes_the_open_file_contract() -> anyhow::Result<()> {
    let root = TempRoot::new("describe");
    let opener = Recorder::new(LaunchOutcome::Opened);
    let Some(described) = run(root.approving(&opener), "note.txt").await? else {
        return Ok(());
    };
    let definition = described.definition;
    assert_eq!(definition.name, NAME);
    assert!(matches!(definition.risk, Risk::Reversible));
    assert!(matches!(definition.approval_policy, ApprovalPolicy::Standard));
    assert!(matches!(definition.permission_target, PermissionTarget::PathExisting));
    assert!(definition.requires_approval && definition.available);
    assert!(!definition.runs_in_parallel && !definition.provider_executed);
    assert!(definition.file_mutation.is_none() && definition.execution_policy.is_none());
    assert!(matches!(definition.presentation.activity, ActivityKind::Open));
    assert!(matches!(definition.presentation.label_arg_kind, LabelArgKind::Path));
    let schema: serde_json::Value = serde_json::from_str(&definition.input_schema_json)?;
    assert_eq!(schema["required"], serde_json::json!(["path"]));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn an_approved_workspace_path_is_opened_as_its_resolved_absolute_path() -> anyhow::Result<()> {
    let root = TempRoot::new("path");
    let opener = Recorder::new(LaunchOutcome::Opened);
    let Some(run) = run(root.approving(&opener), "note.txt").await? else {
        return Ok(());
    };
    let outcome = run.outcome.expect("opened");
    assert!(!outcome.is_error);
    assert_eq!(outcome.content, "opened note.txt");
    assert_eq!(opener.seen(), [root.canonical("workspace/note.txt")]);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn external_and_home_paths_resolve_the_way_the_native_tool_does() -> anyhow::Result<()> {
    let root = TempRoot::new("external");
    for (path, expected) in [("../outside.txt", "outside.txt"), ("~/outside.txt", "outside.txt")] {
        let opener = Recorder::new(LaunchOutcome::Opened);
        let Some(run) = run(root.approving(&opener), path).await? else {
            return Ok(());
        };
        run.outcome.expect("opened");
        assert_eq!(opener.seen(), [root.canonical(expected)], "{path}");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn an_approved_http_or_https_url_is_opened_unchanged() -> anyhow::Result<()> {
    let root = TempRoot::new("url");
    for url in ["https://example.com/a?b=1", "http://localhost:3000/"] {
        let opener = Recorder::new(LaunchOutcome::Opened);
        let Some(run) = run(root.approving(&opener), url).await? else {
            return Ok(());
        };
        run.outcome.expect("opened");
        assert_eq!(opener.seen(), [url], "{url}");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn other_schemes_and_malformed_urls_are_refused_before_any_launch() -> anyhow::Result<()> {
    let root = TempRoot::new("schemes");
    for target in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,x",
        "vscode://open",
        "ftp://example.com/",
        "https://",
    ] {
        let opener = Recorder::new(LaunchOutcome::Opened);
        let Some(run) = run(root.approving(&opener), target).await? else {
            return Ok(());
        };
        assert!(matches!(failure(run), CallError::InvalidArguments(_)), "{target}");
        assert!(opener.seen().is_empty(), "{target}");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn a_missing_path_is_a_failure_and_launches_nothing() -> anyhow::Result<()> {
    let root = TempRoot::new("missing");
    let opener = Recorder::new(LaunchOutcome::Opened);
    let Some(run) = run(root.approving(&opener), "missing.txt").await? else {
        return Ok(());
    };
    assert!(matches!(failure(run), CallError::Failed(_)));
    assert!(opener.seen().is_empty());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn a_target_the_host_does_not_authorize_is_denied_and_never_launched() -> anyhow::Result<()> {
    let root = TempRoot::new("unauthorized");
    let opener = Recorder::new(LaunchOutcome::Opened);
    let state = root.state_with(&opener, |_| false);
    let Some(run) = run(state, "note.txt").await? else {
        return Ok(());
    };
    assert!(matches!(failure(run), CallError::Denied(_)));
    assert!(opener.seen().is_empty());

    let other = Recorder::new(LaunchOutcome::Opened);
    let state = root.state_with(&other, |request| request.target == "other.txt");
    let run = run_again(state, "note.txt").await?;
    assert!(matches!(failure(run), CallError::Denied(_)));
    assert!(other.seen().is_empty());
    Ok(())
}

async fn run_again(state: ToolRoleState, path: &str) -> anyhow::Result<ToolRoleRun> {
    Ok(run(state, path).await?.expect("built above"))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn a_state_with_no_grant_denies_every_open() -> anyhow::Result<()> {
    let Some(run) = run(
        ToolRoleState::new(WorkspaceFileLimits::default()),
        "https://example.com",
    )
    .await?
    else {
        return Ok(());
    };
    assert!(matches!(failure(run), CallError::Denied(_)));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn a_launcher_that_cannot_open_is_reported_without_hiding_the_cause() -> anyhow::Result<()> {
    let root = TempRoot::new("launcher");
    let unsupported = Recorder::new(LaunchOutcome::Unsupported);
    let Some(run) = run(root.approving(&unsupported), "note.txt").await? else {
        return Ok(());
    };
    assert!(matches!(failure(run), CallError::Failed(message) if message == "open_file not supported on this OS"));

    let missing = Recorder::new(LaunchOutcome::NotLaunched);
    let run = run_again(root.approving(&missing), "note.txt").await?;
    assert!(matches!(failure(run), CallError::Failed(message) if message.starts_with("failed to open")));
    assert_eq!(missing.seen().len(), 1);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn a_cancellation_before_the_call_never_launches() -> anyhow::Result<()> {
    let root = TempRoot::new("precancel");
    let opener = Recorder::new(LaunchOutcome::Opened);
    let state = root.approving(&opener);
    state.cancellation().cancel();
    let Some(run) = run(state, "note.txt").await? else {
        return Ok(());
    };
    assert!(matches!(failure(run), CallError::Cancelled));
    assert!(opener.seen().is_empty());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn malformed_arguments_and_foreign_tool_names_are_refused() -> anyhow::Result<()> {
    let root = TempRoot::new("arguments");
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    let opener = Recorder::new(LaunchOutcome::Opened);
    for bad in [
        "{",
        "[]",
        "{}",
        r#"{"path":""}"#,
        r#"{"path":1}"#,
        r#"{"path":"note.txt","extra":true}"#,
    ] {
        let run = describe_and_call(&engine, &component, root.approving(&opener), call(bad)).await?;
        assert!(matches!(failure(run), CallError::InvalidArguments(_)), "{bad}");
    }
    let mut foreign = call(&input("note.txt"));
    foreign.name = "other_tool".to_owned();
    let run = describe_and_call(&engine, &component, root.approving(&opener), foreign).await;
    assert!(run.is_err() || matches!(failure(run?), CallError::Unsupported(_) | CallError::Denied(_)));
    assert!(opener.seen().is_empty());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-desktop-tool.wasm")]
#[tokio::test]
async fn the_guest_cannot_open_twice_in_one_call() -> anyhow::Result<()> {
    let root = TempRoot::new("twice");
    let opener = Recorder::new(LaunchOutcome::Opened);
    let Some(run) = run(root.approving(&opener), "note.txt").await? else {
        return Ok(());
    };
    run.outcome.expect("opened");
    assert_eq!(opener.seen().len(), 1);
    Ok(())
}
