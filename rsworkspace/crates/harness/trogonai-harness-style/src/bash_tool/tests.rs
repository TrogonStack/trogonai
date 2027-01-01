use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::{CommandEnding, PermissionMode};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, OfflineTransport, memory_host, memory_host_builder};
use trogonai_harness_host::{Capabilities, FileSystem, NoSecretStore, NoUrlOpener};
use trogonai_harness_host_native::NativeFileSystem;
use trogonai_harness_host_native::NativeProcessSpawn;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_tooling::command_admission::{AdmissionFingerprint, CommandContext, ShellAuthorizationSource};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;
use crate::read_tool::ReadTool;

fn native_host() -> Host {
    native_pair().1
}

fn native_pair() -> (MemoryFileSystem, Host) {
    let files = MemoryFileSystem::new();
    let host = memory_host_builder(files.clone())
        .with_process(Arc::new(NativeProcessSpawn::new()))
        .build();
    (files, host)
}

fn disk_host() -> Host {
    Host::builder(
        Capabilities::SANDBOXED,
        Arc::new(FixedClock::new()),
        Arc::new(NativeFileSystem),
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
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
    let input = input::decode(BashPresentation::Shared, &json!({"command": "ls"})).expect("valid arguments");

    assert_eq!(input.timeout, Some(std::time::Duration::from_secs(120)));
}

fn freehand_bash() -> BashTool {
    BashTool::presented(BashPresentation::FreeHand, OutputShape::freehand())
}

fn pi_bash() -> BashTool {
    BashTool::presented(BashPresentation::Pi, OutputShape::pi())
}

/// Structural expectation with independently worded command guidance.
fn expected_freehand_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "command": { "type": "string" },
            "timeout_s": {
                "type": "integer",
                "description": "seconds before the command is killed"
            },
            "description": {
                "type": "string",
                "description": "Briefly explain what the command does in the user's language. Describe its purpose in plain words without repeating the command or paths."
            }
        },
        "required": ["command", "description"],
        "additionalProperties": false
    })
}

/// Independent Pi schema, taken from the pinned TypeBox object rather than
/// from this crate's constructors or constants.
fn expected_pi_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "command": { "type": "string", "description": "Shell command to execute" },
            "timeout": {
                "type": "number",
                "description": "Timeout in seconds (optional, no default timeout)"
            }
        },
        "required": ["command"]
    })
}

#[test]
fn freehand_advertises_the_pinned_required_description_and_timeout_s() {
    let tool = freehand_bash();
    let schema = &tool.spec().input_schema;

    assert_eq!(tool.spec().name.as_str(), "bash");
    assert_eq!(schema["required"], expected_freehand_schema()["required"]);
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(
        schema["properties"]["command"],
        expected_freehand_schema()["properties"]["command"]
    );
    assert_eq!(
        schema["properties"]["timeout_s"],
        expected_freehand_schema()["properties"]["timeout_s"]
    );
    assert_eq!(
        schema["properties"]["description"],
        expected_freehand_schema()["properties"]["description"]
    );
    assert!(schema["properties"].get("timeout").is_none());
    assert!(schema["properties"]["timeout_s"].get("default").is_none());
    assert!(schema["properties"]["timeout_s"].get("minimum").is_none());
    assert!(schema["properties"]["timeout_s"].get("maximum").is_none());
}

#[test]
fn pi_advertises_optional_timeout_without_a_default_or_description() {
    let tool = pi_bash();
    let schema = &tool.spec().input_schema;

    assert_eq!(tool.spec().name.as_str(), "bash");
    assert_eq!(schema, &expected_pi_schema());
    assert!(schema.get("additionalProperties").is_none());
    assert!(schema["properties"].get("timeout_s").is_none());
    assert!(schema["properties"].get("description").is_none());
    assert!(schema["properties"]["timeout"].get("default").is_none());
}

#[test]
fn freehand_decoding_distinguishes_schema_from_runtime() {
    let tool = freehand_bash();

    assert!(
        tool.validate(&json!({"command": "ls", "description": "List files"}))
            .is_ok()
    );
    assert!(
        tool.validate(&json!({"command": "ls", "timeout_s": 5, "description": "List files"}))
            .is_ok()
    );
    assert!(tool.validate(&json!({"command": "ls"})).is_ok());
    assert!(tool.validate(&json!({"command": "ls", "description": 1})).is_ok());
    assert!(
        tool.validate(&json!({"command": "ls", "description": "List files", "timeout_s": 0}))
            .is_err()
    );
    assert!(
        tool.validate(&json!({"command": "ls", "description": "List files", "timeout_s": 86_401}))
            .is_err()
    );
    assert!(
        tool.validate(&json!({"command": "ls", "description": "List files", "timeout_s": 86_400}))
            .is_ok()
    );
    assert!(
        tool.validate(&json!({"command": "ls", "description": "List files", "timeout_s": "5"}))
            .is_ok()
    );
    assert!(
        tool.validate(&json!({"command": "ls", "description": "List files", "timeout_s": 1.9}))
            .is_ok()
    );
    assert!(
        tool.validate(&json!({"command": "ls", "description": "List files", "extra": true}))
            .is_ok()
    );
}

#[test]
fn pi_decoding_treats_timeout_as_optional_and_allows_unknown_keys() {
    let tool = pi_bash();

    assert!(tool.validate(&json!({"command": "ls"})).is_ok());
    assert!(tool.validate(&json!({"command": "ls", "timeout": 5})).is_ok());
    assert!(tool.validate(&json!({"command": "ls", "timeout": 1.5})).is_ok());
    let omitted = input::decode(BashPresentation::Pi, &json!({"command": "ls"})).expect("valid arguments");
    assert_eq!(omitted.timeout, None);
    assert!(tool.validate(&json!({"command": "ls", "timeout": 0})).is_err());
    assert!(tool.validate(&json!({"command": "ls", "timeout": -1})).is_err());
    assert!(tool.validate(&json!({"command": "ls", "extra": true})).is_ok());
    assert!(tool.validate(&json!({"command": "ls", "timeout_s": 5})).is_ok());
    assert!(tool.validate(&json!({})).is_err());
}

#[test]
fn freehand_omitted_timeout_still_runs_and_an_explicit_timeout_kills() {
    let root = workspace();

    let omitted = run_with(
        &freehand_bash(),
        json!({"command": "echo hello", "description": "Print hello"}),
        root.path(),
    )
    .expect("bash ran");
    assert!(omitted.content.contains("hello"), "{}", omitted.content);
    assert!(
        omitted.content.contains("[exit 0,"),
        "FreeHand keeps a status footer: {}",
        omitted.content
    );

    let failed = run_with(
        &freehand_bash(),
        json!({"command": "echo failing; exit 3", "description": "Print a failing line"}),
        root.path(),
    )
    .expect("bash ran");
    assert!(!failed.is_error, "{}", failed.content);
    assert!(failed.content.contains("[exit 3,"), "{}", failed.content);

    let timed = run_with(
        &freehand_bash(),
        json!({"command": "sleep 5", "timeout_s": 1, "description": "Sleep briefly"}),
        root.path(),
    )
    .expect("bash ran");
    assert!(timed.content.contains("[killed after 1s timeout]"), "{}", timed.content);
}

#[test]
fn pi_omitted_timeout_does_not_default_and_an_explicit_timeout_is_honored() {
    let root = workspace();

    let omitted = run_with(&pi_bash(), json!({"command": "echo hello"}), root.path()).expect("bash ran");
    assert!(!omitted.is_error);
    assert_eq!(omitted.content, "hello\n");

    let empty = run_with(&pi_bash(), json!({"command": "true"}), root.path()).expect("bash ran");
    assert!(!empty.is_error);
    assert_eq!(empty.content, "(no output)");

    let failed = run_with(&pi_bash(), json!({"command": "echo failing; exit 3"}), root.path()).expect("bash ran");
    assert!(failed.is_error);
    assert!(
        failed.content.contains("failing\n\n\nCommand exited with code 3"),
        "{}",
        failed.content
    );

    let timed = run_with(&pi_bash(), json!({"command": "sleep 5", "timeout": 1}), root.path()).expect("bash ran");
    assert!(timed.is_error);
    assert!(
        timed.content.contains("Command timed out after 1 seconds"),
        "{}",
        timed.content
    );
}

#[test]
#[cfg(unix)]
fn freehand_reports_a_signal_as_a_negative_return_code() {
    let root = workspace();
    let outcome = run_with(
        &freehand_bash(),
        json!({"command": "printf terminated; kill -TERM $$", "description": "Terminate the shell"}),
        root.path(),
    )
    .expect("bash ran");

    assert!(!outcome.is_error);
    assert_eq!(outcome.content, "terminated\n[exit -15, 0.0s]");
}

#[test]
#[cfg(unix)]
fn pi_reports_a_signal_as_a_shell_exit_code() {
    let root = workspace();
    let outcome = run_with(
        &pi_bash(),
        json!({"command": "printf terminated; kill -TERM $$"}),
        root.path(),
    )
    .expect("bash ran");

    assert!(outcome.is_error);
    assert_eq!(outcome.content, "terminated\n\nCommand exited with code 143");
}

#[test]
fn freehand_runs_a_login_shell_and_pi_does_not() {
    let root = workspace();

    let login = run_with(
        &freehand_bash(),
        json!({
            "command": "shopt -q login_shell && echo login || echo nologin",
            "description": "Report whether this is a login shell"
        }),
        root.path(),
    )
    .expect("bash ran");
    assert!(login.content.contains("login"), "{}", login.content);
    assert!(!login.content.contains("nologin"), "{}", login.content);

    let plain = run_with(
        &pi_bash(),
        json!({"command": "shopt -q login_shell && echo login || echo nologin"}),
        root.path(),
    )
    .expect("bash ran");
    assert!(plain.content.contains("nologin"), "{}", plain.content);
}

#[test]
fn both_presentations_keep_the_same_operation_identity() {
    let freehand = freehand_bash();
    let pi = pi_bash();

    assert_eq!(freehand.spec().name, pi.spec().name);
    assert_eq!(freehand.spec().risk, pi.spec().risk);
    assert_eq!(freehand.spec().permission_target, pi.spec().permission_target);
    assert_eq!(freehand.requires_approval(), pi.requires_approval());
    assert!(freehand.uses_command_authority(&json!({"command": "ls", "description": "List files"})));
    assert!(pi.uses_command_authority(&json!({"command": "ls"})));
    assert!(freehand.uses_command_authority(&json!({"command": "ls"})));
}

#[test]
fn a_denied_alias_still_cannot_run() {
    let root = workspace();
    let tool = freehand_bash();

    let result = block_on(tool.call(
        json!({"command": "echo hi", "description": "Print hi"}),
        &context(native_host(), root.path()),
    ));

    assert!(matches!(result, Err(ToolError::Denied(_))));
}

#[test]
fn a_cancelled_call_keeps_the_host_cancel_error() {
    let root = workspace();
    let command = "echo hi";
    let tool = freehand_bash().authorized(shell_allowed(command, root.path()));
    let ctx = context(native_host(), root.path());
    ctx.cancel.cancel();

    let result = block_on(tool.call(json!({"command": command, "description": "Print hi"}), &ctx));

    assert!(matches!(result, Err(ToolError::Cancelled)));
}

#[test]
fn bash_styles_keep_their_timeout_boundaries_and_truthful_descriptions() {
    let pi = pi_bash();
    assert!(!pi.spec().description.contains("bash -lc"));
    assert!(
        pi.validate(&json!({"command": "true", "timeout": 2_147_483.647}))
            .is_ok()
    );
    assert!(
        pi.validate(&json!({"command": "true", "timeout": 2_147_483.648}))
            .is_err()
    );
    assert!(pi.validate(&json!({"command": "true", "timeout": null})).is_err());
    let freehand = freehand_bash();
    for value in ["1.5", "1e2", "+3"] {
        assert!(
            freehand
                .validate(&json!({"command":"true","description":"Test","timeout_s":value}))
                .is_err()
        );
    }
    for tool in [freehand, pi] {
        assert!(tool.uses_command_authority(&json!({"command": " "})));
        assert!(tool.validate(&json!({"command": 10})).is_err());
    }
}

#[test]
fn a_missing_description_does_not_bypass_command_authority() {
    let root = workspace();
    let tool = freehand_bash();
    let args = json!({"command": "printf ready"});
    let denied = block_on(tool.call(args.clone(), &context(native_host(), root.path())));
    assert!(matches!(denied, Err(ToolError::Denied(_))));
    let allowed = run_with(&tool, args, root.path()).expect("authorized command");
    assert!(allowed.content.starts_with("ready\n[exit 0, "));
}

fn run_on(tool: &BashTool, arguments: Value, root: &Path, host: Host) -> Result<ToolOutcome, ToolError> {
    let command = arguments["command"].as_str().expect("tests name a command");
    let authority = shell_allowed(command, root);
    let bound = tool
        .with_execution_authority(&authority)
        .expect("bash takes a command authority");
    block_on(bound.call(arguments, &context(host, root)))
}

fn named_recovery_path(content: &str) -> String {
    for marker in ["full output: ", "Full output: "] {
        if let Some((_, rest)) = content.split_once(marker) {
            let path = rest
                .split([']', '…', '\n'])
                .next()
                .expect("a recovery path follows the marker")
                .trim();
            assert!(!path.is_empty(), "recovery path missing in {content}");
            return path.to_owned();
        }
    }
    panic!("result named no recovery path: {content}");
}

#[test]
fn a_shared_timeout_still_drops_partial_output() {
    let root = workspace();
    let outcome = run_with(
        &BashTool::new(OutputShape::freehand()),
        json!({"command": "printf 'shared-kept\\n'; sleep 5", "timeout_s": 1}),
        root.path(),
    )
    .expect("bash ran");

    assert!(outcome.is_error);
    assert_eq!(
        outcome.content,
        "[timed out after 1s, process group killed, output lost, elapsed 0.00s]"
    );
}

#[test]
fn freehand_timeout_keeps_the_partial_output() {
    let root = workspace();
    let outcome = run_with(
        &freehand_bash(),
        json!({
            "command": "printf 'freehand-kept\\n'; sleep 5",
            "timeout_s": 1,
            "description": "Print then sleep"
        }),
        root.path(),
    )
    .expect("bash ran");

    assert!(outcome.is_error);
    assert_eq!(outcome.content, "freehand-kept\n[killed after 1s timeout]");
}

#[test]
fn pi_timeout_keeps_the_partial_output() {
    let root = workspace();
    let outcome = run_with(
        &pi_bash(),
        json!({"command": "printf 'pi-kept\\n'; sleep 5", "timeout": 1}),
        root.path(),
    )
    .expect("bash ran");

    assert!(outcome.is_error);
    assert!(
        outcome.content.contains("pi-kept"),
        "Pi dropped timeout output: {}",
        outcome.content
    );
    assert!(
        outcome.content.contains("Command timed out after 1 seconds"),
        "{}",
        outcome.content
    );
}

#[test]
fn freehand_and_pi_timeouts_still_kill_the_process_group() {
    for (tool, arguments) in [
        (
            freehand_bash(),
            json!({
                "command": "sh -c 'sleep 30 & echo $! > grandchild.pid; wait'",
                "timeout_s": 1,
                "description": "Start a grandchild"
            }),
        ),
        (
            pi_bash(),
            json!({
                "command": "sh -c 'sleep 30 & echo $! > grandchild.pid; wait'",
                "timeout": 1
            }),
        ),
    ] {
        let root = workspace();
        let pid_file = root.path().join("grandchild.pid");
        let outcome = run_with(&tool, arguments, root.path()).expect("bash ran");
        assert!(outcome.is_error || outcome.content.contains("timeout") || outcome.content.contains("killed"));
        let pid = std::fs::read_to_string(&pid_file).expect("the grandchild wrote its pid");
        assert!(
            gone_within(pid.trim(), std::time::Duration::from_secs(5)),
            "grandchild {} outlived the timeout",
            pid.trim()
        );
    }
}

#[test]
fn freehand_truncation_names_the_exact_head_tail_and_recovery_file() {
    let root = workspace();
    let (files, host) = native_pair();
    let tool = BashTool::presented(BashPresentation::FreeHand, OutputShape::Middle { max_chars: 10 });
    let outcome = run_on(
        &tool,
        json!({"command": "printf 'abcdefghijklmnop'", "description": "Print a long line"}),
        root.path(),
        host,
    )
    .expect("bash ran");

    let path = named_recovery_path(&outcome.content);
    let expected = format!("abcde\n…[6 chars truncated; full output: {path}]…\nlmnop\n[exit 0, ");
    assert!(
        outcome.content.starts_with(&expected) || outcome.content.contains(&expected),
        "FreeHand marker was {}",
        outcome.content
    );
    let saved = files
        .snapshot(root.path().join(&path))
        .or_else(|| files.snapshot(&path))
        .expect("the recovery file is on the host filesystem");
    assert_eq!(saved, "abcdefghijklmnop");
}

#[test]
fn pi_partial_line_sizes_count_only_bytes_since_the_last_newline() {
    for (ending, size) in [("", "50.3KB"), ("\n", "0B")] {
        let output = format!("{}{ending}", "x".repeat(51_456));
        let shown = shown::cut(BashPresentation::Pi, OutputShape::pi(), &output, None);
        let expected = format!(
            "{}\n\n[Showing last 50.0KB of line 1 (line is {size}). Full output:]",
            "x".repeat(51_200)
        );
        assert_eq!(shown.text.len(), expected.len());
        assert!(
            shown.text == expected,
            "unexpected marker {:?}",
            shown.text.lines().last()
        );
    }
}

#[test]
fn pi_truncation_names_the_kept_tail_and_recovery_file() {
    let root = workspace();
    let (files, host) = native_pair();
    let tool = BashTool::presented(
        BashPresentation::Pi,
        OutputShape::Tail {
            max_lines: 2,
            max_bytes: 100,
        },
    );
    let outcome = run_on(
        &tool,
        json!({"command": "printf 'one\\ntwo\\nthree\\nfour\\n'"}),
        root.path(),
        host,
    )
    .expect("bash ran");

    let path = named_recovery_path(&outcome.content);
    let expected = format!("three\nfour\n\n[Showing lines 3-4 of 4. Full output: {path}]");
    assert_eq!(outcome.content, expected);
    let saved = files
        .snapshot(root.path().join(&path))
        .or_else(|| files.snapshot(&path))
        .expect("the recovery file is on the host filesystem");
    assert_eq!(saved, "one\ntwo\nthree\nfour\n");
}

#[test]
fn a_recovery_file_keeps_combined_streams_in_write_order() {
    let root = workspace();
    let (files, host) = native_pair();
    let tool = BashTool::presented(BashPresentation::FreeHand, OutputShape::Middle { max_chars: 8 });
    let outcome = run_on(
        &tool,
        json!({
            "command": "printf 'out-line\\n'; printf 'err-line\\n' >&2; printf 'tail-line\\n'",
            "description": "Write both streams"
        }),
        root.path(),
        host,
    )
    .expect("bash ran");

    let path = named_recovery_path(&outcome.content);
    let saved = files
        .snapshot(root.path().join(&path))
        .or_else(|| files.snapshot(&path))
        .expect("recovery file");
    assert_eq!(saved, "out-line\nerr-line\ntail-line\n");
}

#[test]
fn pi_can_read_the_omitted_middle_from_the_recovery_file() {
    let root = workspace();
    let (files, host) = native_pair();
    let tool = BashTool::presented(
        BashPresentation::Pi,
        OutputShape::Tail {
            max_lines: 1,
            max_bytes: 100,
        },
    );
    let outcome = run_on(
        &tool,
        json!({"command": "printf 'head-secret\\nkeep-tail\\n'"}),
        root.path(),
        host.clone(),
    )
    .expect("bash ran");
    let path = named_recovery_path(&outcome.content);

    let read = block_on(ReadTool::new(OutputShape::pi()).call(json!({"path": path}), &{
        let mut ctx = context(host, root.path());
        ctx.host = memory_host_builder(files)
            .with_process(Arc::new(NativeProcessSpawn::new()))
            .build();
        ctx
    }))
    .expect("read the recovery file");

    assert!(
        read.content.contains("head-secret"),
        "read tool could not recover omitted output: {}",
        read.content
    );
}

#[test]
fn freehand_can_recover_omitted_output_with_another_bash_call() {
    let root = workspace();
    let host = disk_host();
    let outcome = run_on(
        &BashTool::presented(BashPresentation::FreeHand, OutputShape::Middle { max_chars: 8 }),
        json!({"command": "printf 'recover-me-now'", "description": "Print a recoverable line"}),
        root.path(),
        host.clone(),
    )
    .expect("bash ran");
    let path = named_recovery_path(&outcome.content);
    let recovered = run_on(
        &freehand_bash(),
        json!({"command": format!("cat -- {path}"), "description": "Read the saved output"}),
        root.path(),
        host,
    )
    .expect("bash ran");

    assert!(
        recovered.content.contains("recover-me-now"),
        "bash could not recover omitted output: {}",
        recovered.content
    );
}

#[test]
fn recovery_files_are_bounded_and_old_ones_are_cleaned_up() {
    let root = workspace();
    let (files, host) = native_pair();
    let tool = BashTool::presented(
        BashPresentation::Pi,
        OutputShape::Tail {
            max_lines: 1,
            max_bytes: 8,
        },
    );
    let mut paths = Vec::new();
    for index in 0..10 {
        let command = format!("printf 'file-{index}-payload\\nkeep\\n'");
        let arguments = json!({"command": command});
        let authority = shell_allowed(arguments["command"].as_str().expect("command"), root.path());
        let bound = tool
            .with_execution_authority(&authority)
            .expect("bash takes a command authority");
        let mut ctx = context(host.clone(), root.path());
        ctx.call_id = ToolCallId::new(format!("c{index}")).expect("call id");
        let outcome = block_on(bound.call(arguments, &ctx)).expect("bash ran");
        paths.push(named_recovery_path(&outcome.content));
    }

    let remaining: Vec<_> = files
        .paths()
        .into_iter()
        .filter(|path| path.to_string_lossy().contains("bash-output"))
        .collect();
    assert!(
        remaining.len() <= 8,
        "recovery files were not cleaned up: {remaining:?}"
    );
    assert!(
        files.snapshot(root.path().join(&paths[0])).is_none() && files.snapshot(&paths[0]).is_none(),
        "the oldest recovery file is still present"
    );
    let last = named_recovery_path(&{
        let command = "head -c 5000000 /dev/zero | tr '\\0' 'x'";
        let arguments = json!({"command": command});
        run_on(&pi_bash(), arguments, root.path(), host)
            .expect("bash ran")
            .content
    });
    let bytes = files
        .snapshot(root.path().join(&last))
        .or_else(|| files.snapshot(&last))
        .expect("bounded recovery file");
    assert!(
        bytes.len() <= 4_000_000,
        "recovery file grew past the bound: {}",
        bytes.len()
    );
}

#[test]
fn a_cancelled_native_call_writes_no_recovery_file() {
    let root = workspace();
    let (files, host) = native_pair();
    let command = "printf 'cancelled-bytes\\n'; sleep 5";
    let tool = freehand_bash().authorized(shell_allowed(command, root.path()));
    let ctx = context(host, root.path());
    ctx.cancel.cancel();

    let result = block_on(tool.call(json!({"command": command, "description": "Print then sleep"}), &ctx));

    assert!(matches!(result, Err(ToolError::Cancelled)));
    assert!(
        files
            .paths()
            .iter()
            .all(|path| !path.to_string_lossy().contains("bash-output")),
        "cancelled call left recovery files: {:?}",
        files.paths()
    );
}

#[test]
fn a_recovery_path_stays_inside_the_workspace() {
    let root = workspace();
    let outcome = run_with(
        &pi_bash(),
        json!({"command": "head -c 60000 /dev/zero | tr '\\0' 'z'"}),
        root.path(),
    )
    .expect("bash ran");
    let path = named_recovery_path(&outcome.content);
    let resolved = if Path::new(&path).is_absolute() {
        PathBuf::from(&path)
    } else {
        root.path().join(&path)
    };
    assert!(
        resolved.starts_with(root.path()),
        "recovery path left the workspace: {path}"
    );
}

fn truncated_pi() -> BashTool {
    BashTool::presented(
        BashPresentation::Pi,
        OutputShape::Tail {
            max_lines: 1,
            max_bytes: 8,
        },
    )
}

fn call_truncated(tool: &BashTool, host: Host, root: &Path, session: &str, call: &str, payload: &str) -> ToolOutcome {
    let command = format!("printf '{payload}\\nkeep\\n'");
    let arguments = json!({"command": command});
    let authority = shell_allowed(arguments["command"].as_str().expect("command"), root);
    let bound = tool
        .with_execution_authority(&authority)
        .expect("bash takes a command authority");
    let mut ctx = context(host, root);
    ctx.session_id = SessionId::new(session).expect("session id");
    ctx.call_id = ToolCallId::new(call).expect("call id");
    block_on(bound.call(arguments, &ctx)).expect("bash ran")
}

#[test]
fn recovery_cleanup_leaves_unrelated_files_and_other_sessions() {
    let root = workspace();
    let (files, host) = native_pair();
    let directory = root.path().join(".bash-output");
    block_on(files.create_dir_all(&directory)).expect("recovery directory");
    let unrelated = directory.join("000-unrelated.txt");
    block_on(files.write(&unrelated, b"do-not-delete")).expect("unrelated file");
    let other_session = directory.join("s2");
    block_on(files.create_dir_all(&other_session)).expect("other session directory");
    let other_file = other_session.join("recovery-keep.txt");
    block_on(files.write(&other_file, b"other-session")).expect("other session file");

    let tool = truncated_pi();
    let other = call_truncated(&tool, host.clone(), root.path(), "s2", "keep", "other-session-payload");
    let other_path = named_recovery_path(&other.content);
    let mut owned_paths = Vec::new();
    for index in 0..10 {
        let outcome = call_truncated(
            &tool,
            host.clone(),
            root.path(),
            "s1",
            &format!("c{index}"),
            &format!("file-{index}-payload"),
        );
        owned_paths.push(named_recovery_path(&outcome.content));
    }

    assert_eq!(
        files.snapshot(&unrelated).as_deref(),
        Some("do-not-delete"),
        "cleanup deleted an unrelated file"
    );
    assert_eq!(
        files.snapshot(&other_file).as_deref(),
        Some("other-session"),
        "cleanup deleted another session's leftover file"
    );
    let other_saved = files
        .snapshot(root.path().join(&other_path))
        .or_else(|| files.snapshot(&other_path))
        .expect("other session recovery file");
    assert!(
        other_saved.contains("other-session-payload"),
        "cleanup deleted another session's recovery file: {other_saved}"
    );
    let remaining_owned = owned_paths
        .iter()
        .filter(|path| files.snapshot(root.path().join(path)).is_some() || files.snapshot(*path).is_some())
        .count();
    assert!(
        remaining_owned <= 8,
        "owned recovery files were not bounded: {remaining_owned}"
    );
}

#[test]
fn simultaneous_recovery_writes_keep_both_files() {
    let root = workspace();
    let (files, host) = native_pair();
    let tool = truncated_pi();
    let left_host = host.clone();
    let right_host = host;
    let left_root = root.path().to_path_buf();
    let right_root = root.path().to_path_buf();
    let left_tool = tool.clone();
    let right_tool = tool;
    let left =
        std::thread::spawn(move || call_truncated(&left_tool, left_host, &left_root, "s1", "left", "left-payload"));
    let right = std::thread::spawn(move || {
        call_truncated(&right_tool, right_host, &right_root, "s1", "right", "right-payload")
    });
    let left = left.join().expect("left call");
    let right = right.join().expect("right call");
    let left_path = named_recovery_path(&left.content);
    let right_path = named_recovery_path(&right.content);
    assert_ne!(left_path, right_path, "simultaneous calls reused one recovery path");
    let left_saved = files
        .snapshot(root.path().join(&left_path))
        .or_else(|| files.snapshot(&left_path))
        .expect("left recovery file");
    let right_saved = files
        .snapshot(root.path().join(&right_path))
        .or_else(|| files.snapshot(&right_path))
        .expect("right recovery file");
    assert!(left_saved.contains("left-payload"), "{left_saved}");
    assert!(right_saved.contains("right-payload"), "{right_saved}");
}

#[test]
fn a_restarted_recovery_write_does_not_replace_an_existing_file() {
    let root = workspace();
    let (files, host) = native_pair();
    let directory = root.path().join(".bash-output");
    block_on(files.create_dir_all(&directory)).expect("recovery directory");
    let preexisting = directory.join("00000000000000000001-c1.txt");
    block_on(files.write(&preexisting, b"from-before-restart")).expect("preexisting recovery file");

    let outcome = call_truncated(&truncated_pi(), host, root.path(), "s1", "c1", "after-restart");
    let path = named_recovery_path(&outcome.content);
    assert_eq!(
        files.snapshot(&preexisting).as_deref(),
        Some("from-before-restart"),
        "a restarted write replaced an existing recovery file"
    );
    let saved = files
        .snapshot(root.path().join(&path))
        .or_else(|| files.snapshot(&path))
        .expect("new recovery file");
    assert!(saved.contains("after-restart"), "{saved}");
}

#[test]
fn pi_bash_invokes_the_resolved_shell_path() {
    let root = workspace();
    let output = run_with(
        &pi_bash(),
        json!({"command": r#"test "$0" = "$BASH" && printf '%s' "$0""#}),
        root.path(),
    )
    .unwrap();
    assert!(Path::new(&output.content).is_absolute());
    assert!(output.content.ends_with("/bash"));
}

#[test]
fn freehand_rejects_invalid_timeouts_before_running_the_command() {
    let tool = freehand_bash();
    for (value, expected) in [(json!(0), 0), (json!(-1.7), -1), (json!("86401"), 86_401)] {
        let args = json!({"command":"true","timeout_s":value});
        assert_eq!(
            tool.validate(&args).unwrap_err(),
            format!("bash: timeout_s must be between 1 and 86400 seconds, got {expected}; the command was not run")
        );
        assert!(!tool.uses_command_authority(&args));
    }
    for value in ["", "1e2", "wrong"] {
        let args = json!({"command":"true","timeout_s":value});
        assert_eq!(
            tool.validate(&args).unwrap_err(),
            "bash: timeout_s must be a number of seconds; nothing was run"
        );
        assert!(!tool.uses_command_authority(&args));
    }
}

#[test]
fn a_missing_shell_grant_never_redirects_recovery_into_the_workspace() {
    let root = workspace();
    let tool = truncated_pi().with_shell_session();
    let result = call_truncated(&tool, disk_host(), root.path(), "s1", "c1", "long enough");
    assert!(result.content.contains("Could not save the full output"));
    assert!(!root.path().join(".bash-output").exists());
    assert!(
        !BashTool::new(OutputShape::pi())
            .with_shell_session()
            .uses_shell_session()
    );
}

#[test]
fn pi_shell_replaces_stale_metadata_and_propagates_offline_mode() {
    let root = workspace();
    let ctx = context(disk_host(), root.path());
    let mut command = Command::new("bash");
    for name in ["PI_PROVIDER", "PI_MODEL", "PI_REASONING_LEVEL", "PI_SESSION_FILE"] {
        command.env.insert(name.to_owned(), "stale".to_owned());
    }
    command.env.insert("PI_OFFLINE".to_owned(), "YeS".to_owned());
    let tool = pi_bash().with_shell_session();
    let script = tool.bind_session(&mut command, &ctx);
    let command = command.arg("-c").arg(script).arg("bash").arg(
        r#"printf "%s" "$PI_PROVIDER$PI_MODEL$PI_REASONING_LEVEL$PI_SESSION_FILE:$PI_OFFLINE:$PI_SKIP_VERSION_CHECK""#,
    );
    let output = block_on(ctx.host.process().unwrap().run(command)).unwrap();
    assert_eq!(output.stdout, b":1:1");
}

#[test]
fn command_timer_measures_the_footer_without_changing_process_deadlines() {
    let root = workspace();
    let tool = freehand_bash().with_command_timer(|| Box::new(|| std::time::Duration::from_millis(2750)));
    let result = run_with(
        &tool,
        json!({"command":"printf ran", "description":"show text", "timeout_s":1}),
        root.path(),
    )
    .expect("command completed");
    assert_eq!(result.content, "ran\n[exit 0, 2.8s]");
}

/// Runs `arguments` as the agent does for a code-mode program.
fn run_to_the_end(
    tool: &BashTool,
    arguments: Value,
    context: &ToolContext,
) -> Result<trogonai_harness_contracts::CommandRun, ToolError> {
    let command = arguments["command"].as_str().expect("tests name a command");
    let bound = tool
        .running_to_the_end()
        .with_execution_authority(&shell_allowed(command, &context.workspace_roots[0]))
        .expect("bash takes a command authority");
    block_on(bound.call(arguments, context)).map(|outcome| {
        outcome
            .observations
            .and_then(|observed| observed.command_run)
            .expect("a run")
    })
}

#[test]
fn a_program_is_told_how_a_command_ended_whatever_the_presentation() {
    let root = workspace();
    let context = context(native_host(), root.path());
    for (presentation, timeout) in [
        (BashPresentation::Shared, "timeout_s"),
        (BashPresentation::FreeHand, "timeout_s"),
        (BashPresentation::Pi, "timeout"),
    ] {
        // A shape that shows a model almost nothing leaves a program's output whole.
        let tool = BashTool::presented(presentation, OutputShape::freehand());
        assert!(tool.script_callable());
        let printed = "x".repeat(40_000);
        let ended = run_to_the_end(
            &tool,
            json!({ "command": format!("printf '{printed}'; echo err >&2; exit 4") }),
            &context,
        )
        .expect("it was run");
        assert_eq!(ended.ending, CommandEnding::Exited(4), "{presentation:?}");
        assert_eq!(ended.output, format!("{printed}err\n"), "{presentation:?}");
        assert!(!ended.truncated);

        let late = run_to_the_end(
            &tool,
            json!({ "command": "echo up; sleep 60 & echo $! > job.pid; wait", timeout: 1 }),
            &context,
        )
        .expect("it was run");
        assert_eq!(
            (late.ending, late.output.as_str()),
            (CommandEnding::TimedOut, "up\n"),
            "{presentation:?}"
        );
        let job = std::fs::read_to_string(root.path().join("job.pid")).expect("the job started");
        let alive = std::process::Command::new("kill")
            .args(["-0", job.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("kill ran")
            .success();
        assert!(!alive, "{presentation:?} left {job}");
    }
    assert!(
        !root.path().join(".bash-output").exists(),
        "a program holds the output, so no file is written for it"
    );
}

#[test]
fn a_programs_command_keeps_its_timeout_and_is_never_without_one() {
    let seconds = |presentation, arguments: Value| {
        BashTool::presented(presentation, OutputShape::freehand())
            .script_command(&arguments)
            .map(|command| command.timeout().as_secs())
    };
    assert_eq!(seconds(BashPresentation::Shared, json!({"command": "make"})), Ok(120));
    assert_eq!(
        seconds(BashPresentation::Shared, json!({"command": "make", "timeout_s": 900})),
        Ok(900)
    );
    assert_eq!(seconds(BashPresentation::Pi, json!({"command": "make"})), Ok(600));
    assert!(seconds(BashPresentation::Pi, json!({"command": "make", "timeout": 100_000})).is_err());
}

#[test]
fn a_workspace_binding_requires_its_own_authority_and_never_needs_a_host_process() {
    struct Workspace;
    #[async_trait]
    impl trogonai_harness_host::ProcessSpawn for Workspace {
        async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
            assert_eq!(command.cwd.as_deref(), Some(Path::new("/work")));
            Err(ProcessError::SpawnFailed("workspace refused".into()))
        }
    }

    let tool = BashTool::new(OutputShape::freehand())
        .authorized(shell_allowed("cat file", Path::new("/work")))
        .with_workspace_shell(Arc::new(Workspace));
    let host = memory_host(MemoryFileSystem::new());
    assert!(tool.is_available(&host));
    assert_eq!(tool.captured_command_host(), CapturedCommandHost::WorkspaceClean);
    let call = |tool: &BashTool| {
        block_on(tool.call(
            json!({"command":"cat file"}),
            &context(host.clone(), Path::new("/work")),
        ))
    };
    assert!(matches!(call(&tool), Err(ToolError::Denied(_))));
    assert!(matches!(
        call(&tool.clone().authorized(shell_allowed("cat file", Path::new("/work")))),
        Err(ToolError::Denied(_))
    ));
    let authority = |root| CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(
            &CommandContext::new("cat file", root, false, TargetOs::Linux)
                .with_environment(trogonai_harness_contracts::CommandEnvironment::WorkspaceClean),
        ),
        source: ShellAuthorizationSource::InteractiveOnce,
    };
    assert!(matches!(
        call(&tool.clone().authorized(authority("/elsewhere"))),
        Err(ToolError::Denied(_))
    ));
    assert!(
        matches!(call(&tool.authorized(authority("/work"))), Err(ToolError::Failed(e)) if e.contains("workspace refused"))
    );
}
