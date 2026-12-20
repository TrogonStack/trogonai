#![allow(clippy::expect_used, clippy::panic)]
//! A real command that prints more than the shell keeps.
//!
//! Test runners, builds and loaders put their verdict on the last lines, so a
//! run that keeps only the beginning of a long output hides the one line that
//! matters. With nowhere to spill the rest, the run has to keep its two ends,
//! end with its real status, and never be stopped for having said too much.

#![cfg(all(unix, not(target_arch = "wasm32")))]

use std::path::Path;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::{CapturedCommandHost, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host_native::{BlockingTimer, NativeProcessSpawn, SystemClock};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandContext, CommandExecutionAuthority, ShellAuthorizationSource,
};
use trogonai_harness_tooling::command_replay::UnsavedReplay;
use trogonai_harness_tooling::managed_execution::Runtime;
use trogonai_harness_tools::shell::{Action, Input, ShellExecutionContext, call, command_environment};
use trogonai_harness_types::{SessionId, ToolCallId};

/// The allowance the shell tool runs with by default.
const ALLOWANCE: usize = 256 * 1024;

const SHELL: &str = "/bin/sh";

fn target() -> TargetOs {
    if cfg!(target_os = "macos") {
        TargetOs::MacOs
    } else {
        TargetOs::Linux
    }
}

/// Runs `command` through the shell tool the way `ask` and ACP do: a managed
/// runtime on real processes, and no artifact store to spill into.
fn run(work: &Path, command: &str) -> serde_json::Value {
    let cwd = work.display().to_string();
    let tool = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new().with_directory(&cwd)),
        session_id: SessionId::new("retention").expect("static session id"),
        call_id: ToolCallId::new("retention-call").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![work.to_path_buf()],
        home: None,
        tool_result_store: None,
    };
    let environment = command_environment(CapturedCommandHost::Native, Some(Path::new(SHELL)), None, target())
        .expect("command environment");
    let context = CommandContext::new(command, &cwd, false, target()).with_environment(environment);
    let authority = CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(&context),
        source: ShellAuthorizationSource::Yolo,
    };
    let runtime = Arc::new(Runtime::init(
        Some(Arc::new(NativeProcessSpawn::new())),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        target(),
    ));
    let result = block_on(call(
        Input {
            action: Action::Run,
            command: Some(command.to_owned()),
            cwd: Some(cwd.clone()),
            profile: None,
            shell: None,
            tty: false,
            yield_time_ms: 30_000,
            timeout_ms: None,
            reload: false,
            session_id: None,
            chars: None,
            keys: Vec::new(),
            force: false,
        },
        ShellExecutionContext {
            tool: &tool,
            runtime,
            authority: Some(authority),
            captured_command_host: CapturedCommandHost::Native,
            login_shell: Some(Path::new(SHELL)),
            target_os: target(),
            max_command_output_bytes: ALLOWANCE,
            max_tool_result_bytes: 64 * 1024,
            command_timeout_ms: Some(60_000),
            command_artifacts: None,
            replay_capability: Arc::new(UnsavedReplay),
            cancel_flag: None,
            publish_command_result: false,
            publish_tool_result_memory: false,
            result_commit_sink: None,
        },
        None,
    ))
    .expect("the shell call answers");
    serde_json::from_str(&result.body).unwrap_or_else(|error| panic!("{error}: {}", result.body))
}

fn shown(body: &serde_json::Value) -> &str {
    body["output_delta"].as_str().expect("output_delta is text")
}

/// About 600 KB of rows, then a verdict, then a marker file written only if the
/// shell was still alive after all of it.
fn long_run(rows: usize, verdict: &str, exit: u8) -> String {
    format!(
        "i=0; while [ $i -lt {rows} ]; do echo \"row $i of the loader is fine\"; i=$((i+1)); done; \
         echo '{verdict}'; touch finished; exit {exit}"
    )
}

#[test]
fn a_run_past_its_allowance_shows_its_last_line_and_is_left_to_finish() {
    let work = tempfile::tempdir().expect("work directory");
    let body = run(work.path(), &long_run(20_000, "VERDICT: 3 failed, 19997 passed", 3));

    assert_eq!(body["state"], "completed", "{body}");
    assert_eq!(body["exit_code"], 3, "{body}");
    assert_eq!(body["termination_indeterminate"], false, "{body}");
    assert_eq!(body["output_truncated"], true, "{body}");
    let output = shown(&body);
    assert!(output.starts_with("row 0 of the loader is fine\n"), "{output}");
    assert!(
        output.trim_end().ends_with("VERDICT: 3 failed, 19997 passed"),
        "{output}"
    );
    assert!(
        work.path().join("finished").exists(),
        "the shell was stopped before its last step: {body}"
    );
}

#[test]
fn a_run_within_its_allowance_is_shown_whole() {
    let work = tempfile::tempdir().expect("work directory");
    let body = run(work.path(), "printf 'one\\ntwo\\nthree\\n'; touch finished");

    assert_eq!(body["state"], "completed", "{body}");
    assert_eq!(body["exit_code"], 0, "{body}");
    assert_eq!(body["output_truncated"], false, "{body}");
    assert_eq!(shown(&body), "one\ntwo\nthree\n");
    assert!(work.path().join("finished").exists());
}
