#![allow(clippy::expect_used, clippy::panic)]
//! A real command that outlasts the run's wait.
//!
//! A run observes its command for at most 30 s and then returns with the
//! command still running. The model asked for longer once and read an empty
//! result as the command's end; the result has to say the command is still
//! running, how to wait for it, and that the wait it asked for was cut.

#![cfg(all(unix, not(target_arch = "wasm32")))]

use std::path::Path;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::{CapturedCommandHost, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem, memory_host};
use trogonai_harness_host_native::NativeProcessSpawn;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandContext, CommandExecutionAuthority, ShellAuthorizationSource,
};
use trogonai_harness_tooling::command_replay::UnsavedReplay;
use trogonai_harness_tooling::managed_execution::Runtime;
use trogonai_harness_tools::shell::{ShellExecutionContext, call, command_environment, try_decode};
use trogonai_harness_types::{SessionId, ToolCallId};

const SHELL: &str = "/bin/sh";

const COMMAND: &str = "sleep 30";

fn target() -> TargetOs {
    if cfg!(target_os = "macos") {
        TargetOs::MacOs
    } else {
        TargetOs::Linux
    }
}

/// Runs a command that outlasts any wait, asking to wait `yield_time_ms`.
///
/// The process is real, but the timer only moves a clock, so the run's wait
/// passes at once and the command is still running when it ends.
fn run_waiting(yield_time_ms: u32) -> serde_json::Value {
    let work = tempfile::tempdir().expect("work directory");
    let cwd = work.path().display().to_string();
    let tool = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new().with_directory(&cwd)),
        session_id: SessionId::new("yield").expect("static session id"),
        call_id: ToolCallId::new("yield-call").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![work.path().to_path_buf()],
        home: None,
        tool_result_store: None,
    };
    let environment = command_environment(CapturedCommandHost::Native, Some(Path::new(SHELL)), None, target())
        .expect("command environment");
    let context = CommandContext::new(COMMAND, &cwd, false, target()).with_environment(environment);
    let authority = CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(&context),
        source: ShellAuthorizationSource::Yolo,
    };
    let clock = FixedClock::new();
    let runtime = Arc::new(Runtime::init(
        Some(Arc::new(NativeProcessSpawn::new())),
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        target(),
    ));
    let input = try_decode(&serde_json::json!({
        "action": "run",
        "command": COMMAND,
        "cwd": cwd,
        "yield_time_ms": yield_time_ms,
    }))
    .expect("the run decodes");
    let result = block_on(call(
        input,
        ShellExecutionContext {
            tool: &tool,
            runtime: Arc::clone(&runtime),
            authority: Some(authority),
            captured_command_host: CapturedCommandHost::Native,
            login_shell: Some(Path::new(SHELL)),
            target_os: target(),
            max_command_output_bytes: 4096,
            max_tool_result_bytes: 16 * 1024,
            command_timeout_ms: None,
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
    block_on(runtime.shutdown());
    serde_json::from_str(&result.body).unwrap_or_else(|error| panic!("{error}: {}", result.body))
}

#[test]
fn a_run_asked_to_wait_past_the_cap_says_its_wait_was_cut_and_how_to_keep_waiting() {
    let body = run_waiting(180_000);
    assert_eq!(body["state"], "running", "{body}");
    let session = body["session_id"].as_str().expect("a running command keeps a session");
    let notice = body["notice"]
        .as_str()
        .unwrap_or_else(|| panic!("the cut wait is named: {body}"));
    assert!(notice.contains("at most 30000 ms"), "{notice}");
    let note = body["note"]
        .as_str()
        .unwrap_or_else(|| panic!("a running result says so: {body}"));
    assert!(note.contains("still running"), "{note}");
    assert!(
        note.contains(&format!(
            r#"{{"action":"interact","session_id":"{session}","yield_time_ms":300000}}"#
        )),
        "{note}"
    );
}

#[test]
fn a_run_within_the_cap_says_it_is_still_running_without_a_cut_notice() {
    let body = run_waiting(1_000);
    assert_eq!(body["state"], "running", "{body}");
    assert!(body.get("notice").is_none(), "{body}");
    assert!(
        body["note"].as_str().is_some_and(|note| note.contains("still running")),
        "{body}"
    );
}
