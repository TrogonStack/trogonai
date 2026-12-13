//! Guest-driven coverage for the active `process-tool` role.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use support::required_component;
use trogonai_harness_host::Environment;
use trogonai_harness_wasmtime_host::process_service::{
    HostEnvironment, ProcessAdmission, ProcessGrant, ProcessLimits, ProcessRequest, ProcessSettle,
};
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, LabelArgKind, PermissionTarget, Risk,
};
use trogonai_harness_wasmtime_host::tool_role::{
    ToolRoleCall, ToolRoleRun, ToolRoleState, describe_and_call, load_tool_component,
};
use trogonai_harness_wasmtime_host::workspace_files::WorkspaceFileLimits;
use trogonai_harness_wasmtime_host::{INTERRUPTED, ResourceBudget, engine};
use wasmtime::Engine;
use wasmtime::component::Component;

const NAME: &str = "workspace_execute";

struct HostVariables(BTreeMap<String, String>);

impl Environment for HostVariables {
    fn var(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }

    fn snapshot(&self) -> Option<BTreeMap<String, String>> {
        Some(self.0.clone())
    }
}

fn host_variables() -> HostVariables {
    HostVariables(
        [
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/tmp/trogonai-process-home"),
            ("SECRET_TOKEN", "do-not-leak"),
            ("OPENAI_API_KEY", "do-not-leak"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect(),
    )
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let path = std::env::temp_dir().join(format!("trogonai-process-tool-{label}-{stamp}"));
        fs::create_dir_all(path.join("workspace")).expect("temporary root");
        Self(path)
    }

    fn workspace(&self) -> PathBuf {
        self.0.join("workspace")
    }

    fn marker(&self, name: &str) -> PathBuf {
        self.workspace().join(name)
    }

    fn state_with(
        &self,
        limits: ProcessLimits,
        authorize: impl Fn(&ProcessRequest) -> bool + Send + Sync + 'static,
    ) -> ToolRoleState {
        let admission = ProcessAdmission {
            environment: HostEnvironment::from_environment(&host_variables()),
            limits,
        };
        let grant = ProcessGrant::new(&self.workspace(), &admission).expect("grant");
        ToolRoleState::new(WorkspaceFileLimits::default()).with_process_policy(grant, authorize)
    }

    fn approving(&self) -> ToolRoleState {
        self.state_with(ProcessLimits::default(), shell_command)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn shell_command(request: &ProcessRequest) -> bool {
    request.program == "sh"
        && request.args.len() == 2
        && request.args[0] == "-c"
        && request.cwd.is_none()
        && request.env.is_empty()
}

fn input(command: &str) -> String {
    serde_json::json!({ "command": command }).to_string()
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
    let Some(path) = required_component("trogonai-process-tool.wasm") else {
        return Ok(None);
    };
    let engine = engine()?;
    let component =
        load_tool_component(&engine, &path).map_err(|error| anyhow::anyhow!("tool component load refused: {error}"))?;
    Ok(Some((engine, component)))
}

async fn run(state: ToolRoleState, command: &str) -> anyhow::Result<Option<ToolRoleRun>> {
    let Some((engine, component)) = built()? else {
        return Ok(None);
    };
    Ok(Some(
        describe_and_call(&engine, &component, state, call(&input(command))).await?,
    ))
}

fn success(run: &ToolRoleRun) -> &str {
    let outcome = run.outcome.as_ref().expect("the call succeeds");
    assert!(!outcome.is_error);
    &outcome.content
}

fn failure(run: ToolRoleRun) -> CallError {
    run.outcome.expect_err("the guest must refuse this call")
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn pid_of(path: &Path) -> String {
    eventually("a pid file", || {
        fs::read_to_string(path).is_ok_and(|text| text.ends_with('\n'))
    })
    .await;
    fs::read_to_string(path).expect("pid file").trim().to_owned()
}

const BACKGROUND_CHILD: &str = "sleep 60 & echo $! > child.pid.tmp && mv child.pid.tmp child.pid; echo $$ > shell.pid.tmp && mv shell.pid.tmp shell.pid; wait";

async fn assert_family_gone(root: &TempRoot, settle: &ProcessSettle) {
    let shell = pid_of(&root.marker("shell.pid")).await;
    let child = pid_of(&root.marker("child.pid")).await;
    tokio::time::timeout(Duration::from_secs(10), settle.wait())
        .await
        .expect("the host reaps every child");
    eventually("the shell and its background child to be gone", || {
        !alive(&shell) && !alive(&child)
    })
    .await;
}

async fn started_within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(60), future)
        .await
        .expect("the call finishes")
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn the_process_role_describes_the_native_workspace_execute_contract() -> anyhow::Result<()> {
    let root = TempRoot::new("describe");
    let Some(described) = run(root.approving(), "true").await? else {
        return Ok(());
    };
    let definition = described.definition;
    assert_eq!(definition.name, NAME);
    assert_eq!(
        definition.description,
        trogonai_harness_tool_text::WORKSPACE_EXECUTE_DESCRIPTION
    );
    assert!(matches!(definition.risk, Risk::Irreversible));
    assert!(matches!(definition.approval_policy, ApprovalPolicy::Standard));
    assert!(matches!(definition.permission_target, PermissionTarget::CommandCwd));
    assert!(definition.requires_approval && definition.available);
    assert!(!definition.runs_in_parallel && !definition.provider_executed);
    assert!(definition.file_mutation.is_none() && definition.execution_policy.is_none());
    assert!(matches!(definition.presentation.activity, ActivityKind::Command));
    assert!(matches!(definition.presentation.label_arg_kind, LabelArgKind::Command));
    assert_eq!(definition.presentation.action_label, "Executing");
    assert_eq!(definition.presentation.completed_action_label, "Executed");
    assert_eq!(definition.presentation.label_arg_default, "workspace command");
    let schema: serde_json::Value = serde_json::from_str(&definition.input_schema_json)?;
    assert_eq!(schema["required"], serde_json::json!(["command"]));
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn stdout_stderr_and_the_exit_code_reach_the_caller() -> anyhow::Result<()> {
    let root = TempRoot::new("happy");
    let Some(run) = run(root.approving(), "echo out; echo err >&2; exit 0").await? else {
        return Ok(());
    };
    assert_eq!(success(&run), "out\nerr\n\n[exit code: 0]");
    assert_eq!(run.state.processes.held(), 0, "the guest released the child");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn a_nonzero_exit_and_a_signal_are_reported_not_hidden() -> anyhow::Result<()> {
    let root = TempRoot::new("exit");
    let Some(failed) = run(root.approving(), "echo before; exit 7").await? else {
        return Ok(());
    };
    assert_eq!(success(&failed), "before\n\n[exit code: 7]");

    let signalled = run(root.approving(), "kill -9 $$").await?.expect("built above");
    assert!(
        success(&signalled).ends_with("[terminated by signal: 9]"),
        "{}",
        success(&signalled)
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn output_past_the_host_cap_is_truncated_and_reported() -> anyhow::Result<()> {
    let root = TempRoot::new("cap");
    let limits = ProcessLimits {
        output_bytes: 1024,
        ..ProcessLimits::default()
    };
    let state = root.state_with(limits, shell_command);
    let Some(run) = run(
        state,
        "head -c 5000 /dev/zero | tr '\\0' x; head -c 3000 /dev/zero | tr '\\0' y >&2",
    )
    .await?
    else {
        return Ok(());
    };
    let content = success(&run);
    let run_of = |letter: char| {
        content
            .lines()
            .filter(|line| line.chars().all(|c| c == letter))
            .map(str::len)
            .sum::<usize>()
    };
    assert_eq!(run_of('x'), 1024, "{content}");
    assert_eq!(run_of('y'), 1024, "{content}");
    assert!(
        content.contains("[output truncated: stdout 1024/5000 bytes, stderr 1024/3000 bytes]"),
        "{content}"
    );
    assert!(content.ends_with("[exit code: 0]"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn a_result_budget_bounds_what_the_guest_returns() -> anyhow::Result<()> {
    let root = TempRoot::new("budget-result");
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    let mut request = call(&input("head -c 4000 /dev/zero | tr '\\0' z"));
    request.max_result_bytes = 256;
    let run = describe_and_call(&engine, &component, root.approving(), request).await?;
    let content = success(&run);
    assert!(content.len() <= 256, "{}", content.len());
    assert!(content.ends_with("[workspace command output truncated: result budget]"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn a_command_past_its_timeout_is_killed_with_its_children() -> anyhow::Result<()> {
    let root = TempRoot::new("timeout");
    let state = root.approving();
    let settle = state.processes.settle();
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    let request = serde_json::json!({"command": BACKGROUND_CHILD, "timeoutMs": 500}).to_string();
    let run = started_within(describe_and_call(&engine, &component, state, call(&request))).await?;
    match failure(run) {
        CallError::Failed(message) => assert!(message.contains("timed out"), "{message}"),
        other => panic!("expected a timeout failure, got {other:?}"),
    }
    assert_family_gone(&root, &settle).await;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn the_host_wall_time_caps_what_the_guest_asks_for() -> anyhow::Result<()> {
    let root = TempRoot::new("wall");
    let limits = ProcessLimits {
        wall_time: Duration::from_millis(400),
        ..ProcessLimits::default()
    };
    let state = root.state_with(limits, shell_command);
    let settle = state.processes.settle();
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    let request = serde_json::json!({"command": BACKGROUND_CHILD, "timeoutMs": 4_000_000}).to_string();
    let run = started_within(describe_and_call(&engine, &component, state, call(&request))).await?;
    assert!(matches!(failure(run), CallError::Failed(message) if message.contains("timed out")));
    assert_family_gone(&root, &settle).await;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn cancelling_the_invocation_kills_the_child_and_its_group() -> anyhow::Result<()> {
    let root = TempRoot::new("cancel");
    let state = root.approving();
    let settle = state.processes.settle();
    let cancellation = state.cancellation();
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    let request = input(BACKGROUND_CHILD);
    let canceller = async {
        pid_of(&root.marker("child.pid")).await;
        pid_of(&root.marker("shell.pid")).await;
        cancellation.cancel();
    };
    let (run, ()) = started_within(async {
        tokio::join!(
            async { describe_and_call(&engine, &component, state, call(&request)).await },
            canceller
        )
    })
    .await;
    let run = run?;
    assert_eq!(run.state.processes.held(), 0);
    assert!(matches!(failure(run), CallError::Cancelled));
    assert_family_gone(&root, &settle).await;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn a_cancellation_before_the_call_never_spawns() -> anyhow::Result<()> {
    let root = TempRoot::new("precancel");
    let state = root.approving();
    state.cancellation().cancel();
    let Some(run) = run(state, "touch spawned").await? else {
        return Ok(());
    };
    assert!(matches!(failure(run), CallError::Cancelled));
    assert!(!root.marker("spawned").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn an_interrupted_store_kills_the_child_and_the_host_stays_usable() -> anyhow::Result<()> {
    let root = TempRoot::new("interrupt");
    let state = root.approving();
    let settle = state.processes.settle();
    let interruption = state.interruption();
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    let request = input(BACKGROUND_CHILD);
    let interrupter = async {
        pid_of(&root.marker("child.pid")).await;
        pid_of(&root.marker("shell.pid")).await;
        interruption.interrupt();
    };
    let (outcome, ()) = started_within(async {
        tokio::join!(
            async { describe_and_call(&engine, &component, state, call(&request)).await },
            interrupter
        )
    })
    .await;
    let error = outcome.err().expect("an interrupted call must fail");
    assert!(format!("{error:#}").contains(INTERRUPTED), "{error:#}");
    assert_family_gone(&root, &settle).await;

    let fresh = describe_and_call(&engine, &component, root.approving(), call(&input("echo again"))).await?;
    assert!(success(&fresh).starts_with("again\n"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn a_guest_that_cannot_grow_inside_its_budget_never_spawns() -> anyhow::Result<()> {
    let root = TempRoot::new("budget");
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    let below_initial = ResourceBudget {
        memory_bytes: 64 * 1024,
        ..ResourceBudget::default()
    };
    describe_and_call(
        &engine,
        &component,
        root.approving().with_budget(below_initial),
        call(&input("touch spawned")),
    )
    .await
    .err()
    .expect("a budget below the guest's initial memory must refuse to instantiate");
    assert!(!root.marker("spawned").exists());

    let fresh = describe_and_call(&engine, &component, root.approving(), call(&input("true"))).await?;
    success(&fresh);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn a_child_sees_only_the_allowlisted_host_environment() -> anyhow::Result<()> {
    let root = TempRoot::new("env");
    let Some(run) = run(root.approving(), "env").await? else {
        return Ok(());
    };
    let content = success(&run);
    assert!(content.contains("HOME=/tmp/trogonai-process-home"), "{content}");
    assert!(content.contains("PATH=/usr/bin:/bin"), "{content}");
    for leaked in ["SECRET_TOKEN", "OPENAI_API_KEY", "do-not-leak", "CARGO_MANIFEST_DIR"] {
        assert!(!content.contains(leaked), "{leaked} leaked: {content}");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn a_child_starts_in_the_admitted_workspace_root() -> anyhow::Result<()> {
    let root = TempRoot::new("cwd");
    let Some(run) = run(root.approving(), "pwd -P").await? else {
        return Ok(());
    };
    let expected = root.workspace().canonicalize()?;
    assert_eq!(success(&run), format!("{}\n\n[exit code: 0]", expected.display()));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn a_command_the_host_does_not_authorize_never_spawns() -> anyhow::Result<()> {
    let root = TempRoot::new("denied");
    let denied = root.state_with(ProcessLimits::default(), |_| false);
    let Some(refused) = run(denied, "touch spawned").await? else {
        return Ok(());
    };
    assert!(matches!(failure(refused), CallError::Denied(_)));
    assert!(!root.marker("spawned").exists());

    let ungranted = ToolRoleState::new(WorkspaceFileLimits::default());
    let refused = run(ungranted, "touch spawned").await?.expect("built above");
    assert!(matches!(failure(refused), CallError::Denied(_)));
    assert!(!root.marker("spawned").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn malformed_arguments_and_foreign_tool_names_are_refused() -> anyhow::Result<()> {
    let root = TempRoot::new("arguments");
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    for bad in [
        "{",
        "{}",
        r#"{"command":""}"#,
        r#"{"command":1}"#,
        r#"{"command":"true","timeoutMs":-1}"#,
        r#"{"command":"true","timeoutMs":4294967296}"#,
    ] {
        let run = describe_and_call(&engine, &component, root.approving(), call(bad)).await?;
        assert!(matches!(failure(run), CallError::InvalidArguments(_)), "{bad}");
    }
    let mut foreign = call(&input("true"));
    foreign.name = "other_tool".to_owned();
    let run = describe_and_call(&engine, &component, root.approving(), foreign).await;
    assert!(run.is_err() || matches!(failure(run?), CallError::Unsupported(_) | CallError::Denied(_)));
    assert!(!root.marker("spawned").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn a_command_that_reads_input_sees_it_closed_not_hung() -> anyhow::Result<()> {
    let root = TempRoot::new("stdin-closed");
    let Some(run) = run(root.approving(), "cat; echo done").await? else {
        return Ok(());
    };
    assert_eq!(success(&run), "done\n\n[exit code: 0]");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn approved_input_the_guest_never_writes_is_not_delivered() -> anyhow::Result<()> {
    let root = TempRoot::new("stdin-unwritten");
    let state = root.approving().with_process_input(b"approved\n".to_vec());
    let Some(run) = run(state, "cat; echo done").await? else {
        return Ok(());
    };
    assert_eq!(success(&run), "done\n\n[exit code: 0]");
    assert_eq!(run.state.processes.held(), 0);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-process-tool.wasm")]
#[tokio::test]
async fn an_input_argument_is_ignored_and_never_reaches_the_child() -> anyhow::Result<()> {
    let root = TempRoot::new("stdin-argument");
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    let state = root.approving().with_process_input(b"approved\n".to_vec());
    let run = describe_and_call(
        &engine,
        &component,
        state,
        call(&serde_json::json!({"command": "cat", "input": "approved\n"}).to_string()),
    )
    .await?;
    assert_eq!(success(&run), "\n[exit code: 0]");
    Ok(())
}
