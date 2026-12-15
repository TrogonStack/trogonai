use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host, memory_host_builder};
use trogonai_harness_host_native::NativeProcessSpawn;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_tooling::command_admission::{AdmissionFingerprint, CommandContext, ShellAuthorizationSource};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

fn native_host() -> Host {
    memory_host_builder(MemoryFileSystem::new())
        .with_process(Arc::new(NativeProcessSpawn::new()))
        .build()
}

fn context(host: Host, root: &Path) -> ToolContext {
    ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host,
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![root.to_path_buf()],
        home: None,
        tool_result_store: None,
    }
}

fn fingerprint(command: &str, root: &Path) -> AdmissionFingerprint {
    AdmissionFingerprint::new(&CommandContext::new(
        command,
        root.display().to_string(),
        false,
        TargetOs::Linux,
    ))
}

fn shell_allowed(command: &str, root: &Path) -> CommandExecutionAuthority {
    CommandExecutionAuthority::ShellAllowed {
        fingerprint: fingerprint(command, root),
        source: ShellAuthorizationSource::Yolo,
    }
}

/// Runs `arguments` the way the agent runtime does: the authority admission
/// gave this exact command is bound first, then the bound tool is called.
fn run_with(tool: &BashTool, arguments: Value, root: &Path) -> Result<ToolOutcome, ToolError> {
    let command = arguments["command"].as_str().expect("tests name a command");
    let authority = shell_allowed(command, root);
    let bound = tool
        .with_execution_authority(&authority)
        .expect("bash takes a command authority");
    block_on(bound.call(arguments, &context(native_host(), root)))
}

fn run(command: &str, root: &Path) -> ToolOutcome {
    run_with(
        &BashTool::new(OutputShape::freehand()),
        json!({"command": command}),
        root,
    )
    .expect("bash ran")
}

fn workspace() -> tempfile::TempDir {
    tempfile::tempdir().expect("temporary workspace")
}

#[test]
fn an_echo_comes_back_with_a_zero_exit_footer() {
    let root = workspace();

    let outcome = run("echo hello", root.path());

    assert!(!outcome.is_error);
    assert!(
        outcome.content.ends_with("hello\n[exit code 0, elapsed 0.00s]"),
        "{}",
        outcome.content
    );
}

#[test]
fn a_non_zero_exit_is_named_in_the_footer_and_marks_an_error() {
    let root = workspace();

    let outcome = run("echo failing; exit 3", root.path());

    assert!(outcome.is_error);
    assert!(
        outcome.content.ends_with("failing\n[exit code 3, elapsed 0.00s]"),
        "{}",
        outcome.content
    );
}

#[test]
fn stdout_and_stderr_both_come_back_in_the_order_written() {
    let root = workspace();

    let outcome = run("echo out; echo err >&2; echo out again", root.path());

    assert!(
        outcome
            .content
            .ends_with("out\nerr\nout again\n[exit code 0, elapsed 0.00s]"),
        "{}",
        outcome.content
    );
}

#[test]
fn the_command_runs_in_the_workspace_root() {
    let root = workspace();
    let canonical = std::fs::canonicalize(root.path()).expect("workspace resolves");

    let outcome = run("pwd -P", root.path());

    assert!(
        outcome
            .content
            .ends_with(&format!("{}\n[exit code 0, elapsed 0.00s]", canonical.display())),
        "{}",
        outcome.content
    );
}

#[test]
fn a_timeout_kills_the_whole_group_including_a_grandchild() {
    let root = workspace();
    let pid_file: PathBuf = root.path().join("grandchild.pid");
    let command = "sh -c 'sleep 30 & echo $! > grandchild.pid; wait'";

    let outcome = run_with(
        &BashTool::new(OutputShape::freehand()),
        json!({"command": command, "timeout_s": 1}),
        root.path(),
    )
    .expect("bash ran");

    assert!(outcome.is_error);
    assert_eq!(
        outcome.content,
        "[timed out after 1s, process group killed, output lost, elapsed 0.00s]"
    );
    let pid = std::fs::read_to_string(&pid_file).expect("the grandchild wrote its pid");
    let pid = pid.trim();
    assert!(!pid.is_empty());
    assert!(
        gone_within(pid, std::time::Duration::from_secs(5)),
        "grandchild {pid} outlived the timeout"
    );
}

/// Whether no process answers to `pid` by the end of `wait`.
///
/// The killed grandchild is reparented to init, which reaps it shortly after;
/// until then `kill -0` may still find it.
fn gone_within(pid: &str, wait: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + wait;
    loop {
        let alive = std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("kill runs")
            .success();
        if !alive {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn long_output_is_shaped_and_the_footer_is_kept_whole() {
    let root = workspace();
    let tool = BashTool::new(OutputShape::Middle { max_chars: 6 });

    let outcome = run_with(&tool, json!({"command": "printf 'abcdefghij'"}), root.path()).expect("bash ran");

    assert!(
        outcome.content.ends_with("hij\n[exit code 0, elapsed 0.00s]"),
        "{}",
        outcome.content
    );
    assert!(
        outcome.content.contains("[4 characters omitted]"),
        "{}",
        outcome.content
    );
}

#[test]
fn a_call_without_an_authority_is_refused() {
    let root = workspace();
    let tool = BashTool::new(OutputShape::freehand());

    let result = block_on(tool.call(json!({"command": "echo hi"}), &context(native_host(), root.path())));

    assert!(matches!(result, Err(ToolError::Denied(_))));
}

#[test]
fn an_authority_for_another_command_is_refused() {
    let root = workspace();
    let tool = BashTool::new(OutputShape::freehand()).authorized(shell_allowed("echo other", root.path()));

    let result = block_on(tool.call(json!({"command": "echo hi"}), &context(native_host(), root.path())));

    assert!(matches!(result, Err(ToolError::Denied(_))));
}

#[test]
fn a_direct_only_authority_is_refused() {
    let root = workspace();
    let tool = BashTool::new(OutputShape::freehand()).authorized(CommandExecutionAuthority::DirectOnly(fingerprint(
        "echo hi",
        root.path(),
    )));

    let result = block_on(tool.call(json!({"command": "echo hi"}), &context(native_host(), root.path())));

    assert!(matches!(result, Err(ToolError::Denied(_))));
}

#[test]
fn a_host_that_cannot_run_processes_offers_no_bash() {
    let root = workspace();
    let host = memory_host(MemoryFileSystem::new());
    let tool = BashTool::new(OutputShape::freehand()).authorized(shell_allowed("echo hi", root.path()));

    assert!(!tool.is_available(&host));
    let result = block_on(tool.call(json!({"command": "echo hi"}), &context(host, root.path())));
    assert!(matches!(result, Err(ToolError::Unsupported(_))));
}

#[test]
fn the_spec_names_bash_and_requires_only_a_command() {
    let tool = BashTool::new(OutputShape::pi());

    assert_eq!(tool.spec().name.as_str(), "bash");
    assert_eq!(tool.spec().input_schema["required"], json!(["command"]));
    assert_eq!(
        tool.spec().input_schema["properties"]["timeout_s"]["default"],
        json!(120)
    );
    assert_eq!(tool.shape(), OutputShape::pi());
    assert!(tool.requires_approval());
}

#[test]
fn arguments_are_checked_before_anything_runs() {
    let tool = BashTool::new(OutputShape::freehand());

    assert!(tool.validate(&json!({"command": "ls"})).is_ok());
    assert!(
        tool.validate(&json!({"command": "ls", "timeout_s": 5, "description": "list"}))
            .is_ok()
    );
    assert!(tool.validate(&json!({})).is_err());
    assert!(tool.validate(&json!({"command": "  "})).is_err());
    assert!(tool.validate(&json!({"command": 7})).is_err());
    assert!(tool.validate(&json!({"command": "ls", "timeout_s": 0})).is_err());
    assert!(tool.validate(&json!({"command": "ls", "timeout_s": 3_601})).is_err());
    assert!(tool.validate(&json!({"command": "ls", "timeout_s": "5"})).is_err());
    assert!(tool.validate(&json!({"command": "ls", "description": 1})).is_err());
}

#[test]
fn a_well_formed_call_is_judged_as_a_command() {
    let tool = BashTool::new(OutputShape::freehand());

    assert!(tool.uses_command_authority(&json!({"command": "ls"})));
    assert!(!tool.uses_command_authority(&json!({"cmd": "ls"})));
}

#[test]
fn an_omitted_timeout_defaults_to_two_minutes() {
    let input = input::decode(&json!({"command": "ls"})).expect("valid arguments");

    assert_eq!(input.timeout, std::time::Duration::from_secs(120));
}
