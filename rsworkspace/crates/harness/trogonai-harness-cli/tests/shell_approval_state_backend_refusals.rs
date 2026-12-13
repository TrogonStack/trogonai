//! Unsupported shell and approval selections must refuse before command effects.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic)]

use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use terminal_acceptance_tests::Reply;
use trogonai_harness_host::Entropy as _;

#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

fn local_command(profile: &terminal_acceptance_tests::Profile, args: &[&str]) -> Command {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command.args(["-p", &terminal_acceptance_tests::sandbox_policy(profile.home())]);
        command.arg(env!("CARGO_BIN_EXE_trogonai-agent"));
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogonai-agent"));
    command
        .args(args)
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TERM", "dumb")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.home().join("workspace"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn bounded_output(mut command: Command) -> Output {
    let mut child = command.spawn().expect("the actual isolated saved ask starts");
    let mut stdout = child.stdout.take().expect("captured ask stdout");
    let mut stderr = child.stderr.take().expect("captured ask stderr");
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).expect("actual ask stdout");
        bytes
    });
    let err = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).expect("actual ask stderr");
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().expect("the owned ask remains waitable") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "saved ask exceeded its bound: stdout={} stderr={}",
                String::from_utf8_lossy(&out.join().expect("stdout reader")),
                String::from_utf8_lossy(&err.join().expect("stderr reader"))
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Output {
        status,
        stdout: out.join().expect("stdout reader"),
        stderr: err.join().expect("stderr reader"),
    }
}

fn model_tool_result(request: &serde_json::Value, call: &str) -> String {
    request["messages"]
        .as_array()
        .expect("actual model messages")
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == call)
        .unwrap_or_else(|| panic!("the exact tool result {call} is missing: {request}"))["content"]
        .as_str()
        .expect("actual tool result text")
        .to_owned()
}

fn write_settings(profile: &terminal_acceptance_tests::Profile, settings: impl FnOnce(&mut serde_json::Value)) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut value = serde_json::from_slice(&std::fs::read(&path).expect("isolated settings")).expect("settings JSON");
    settings(&mut value);
    std::fs::write(path, value.to_string()).expect("isolated settings are writable");
}

fn owner_id() -> String {
    let entropy = trogonai_harness_host_native::entropy::SystemEntropy::open().expect("native entropy");
    let mut bytes = [0_u8; 16];
    entropy.fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn assert_no_effect(marker: &Path, output: &Output, sentinel: &str) {
    assert!(!marker.exists(), "the refused mutation must never occur");
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).expect("actual saved ask JSON output");
    for field in ["output", "final_output"] {
        assert!(
            !envelope[field]
                .as_str()
                .expect("assistant output text")
                .contains(sentinel)
        );
    }
    assert!(!String::from_utf8_lossy(&output.stderr).contains(sentinel));
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn persistent_shell_approval_docker_saved_ask_refuses_tty_before_effect() {
    let provider = terminal_acceptance_tests::Provider::new(vec![
        Reply::Tool {
            id: "docker-tty-refusal",
            name: "shell_session",
            arguments: serde_json::json!({
                "action":"run", "tty":true, "profile":"clean", "yield_time_ms":1000,
                "command":"printf changed > docker-refused.internal.trogonai.md; printf 'TROGONAI_%s\\n' 'DOCKER_TTY_EXECUTED'",
            }),
        },
        Reply::Text("TROGONAI_DOCKER_TTY_REFUSED"),
    ]);
    let profile = terminal_acceptance_tests::Profile::new("docker-tty-refusal", Some(provider.url()), false);
    provider.retain_requests(&profile);
    write_settings(&profile, |settings| {
        settings["permission_mode"] = serde_json::json!("yolo");
        settings["yolo_acknowledged"] = serde_json::json!(true);
    });
    let marker = profile.home().join("workspace/docker-refused.internal.trogonai.md");
    assert!(!marker.exists());
    // This valid image ID is never executed: the selected route refuses TTY first.
    let image =
        std::env::var("TROGONAI_AGENT_DOCKER_TEST_IMAGE").unwrap_or_else(|_| format!("sha256:{}", "0".repeat(64)));
    let mut command = local_command(
        &profile,
        &["ask", "--json", "--yolo", "Offer the controlled TTY mutation."],
    );
    command
        .env("TROGONAI_AGENT_EXECUTION_BACKEND", "docker")
        .env("TROGONAI_AGENT_DOCKER_IMAGE", image)
        .env("TROGONAI_AGENT_DOCKER_OWNER", owner_id());
    let output = bounded_output(command);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(provider.request_count(), 2);
    let result = model_tool_result(&provider.request(1), "docker-tty-refusal");
    assert!(!trogonai_harness_contracts::is_permission_denied(&result), "{result}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&result).expect("actual shell refusal JSON"),
        serde_json::json!({"error":{"tool":"shell","code":"unavailable","retryable":false}})
    );
    assert_no_effect(&marker, &output, "TROGONAI_DOCKER_TTY_EXECUTED");
    assert!(profile.has_committed_turn(), "the actual saved ask retained its turn");
    terminal_acceptance_tests::persist_requests(&profile, &provider);
}

#[test]
fn persistent_shell_approval_child_runner_requires_permission_before_mutation() {
    let provider = terminal_acceptance_tests::Provider::new(vec![
        Reply::Tool {
            id: "permission-child-create",
            name: "subagent",
            arguments: serde_json::json!({"command":{"create":{
                "name":"permission-check", "mode":"one_off", "prompt":"Offer the controlled shell mutation requiring human permission."
            }}}),
        },
        Reply::Tool {
            id: "permission-child-mutation",
            name: "shell_session",
            arguments: serde_json::json!({
                "action":"run", "tty":true, "profile":"clean", "yield_time_ms":1000,
                "command":"printf changed > child-refused.internal.trogonai.md; printf 'TROGONAI_%s\\n' 'CHILD_MUTATION_EXECUTED'",
            }),
        },
        Reply::Text("TROGONAI_CHILD_PERMISSION_REQUIRED_OBSERVED"),
        Reply::Text("TROGONAI_PARENT_PERMISSION_REFUSAL_DONE"),
    ]);
    let profile = terminal_acceptance_tests::Profile::new("child-permission-refusal", Some(provider.url()), false);
    provider.retain_requests(&profile);
    write_settings(&profile, |settings| {
        settings["permission_mode"] = serde_json::json!("ask");
        settings["permission"] = serde_json::json!({"*":"ask", "subagent":"allow", "shell":"ask"});
    });
    let marker = profile.home().join("workspace/child-refused.internal.trogonai.md");
    assert!(!marker.exists());
    let output = bounded_output(local_command(
        &profile,
        &[
            "ask",
            "--json",
            "--tools",
            "+subagent",
            "Have a child offer the controlled mutation.",
        ],
    ));
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let first_followup = provider.request(2);
    let child_cancelled = first_followup["messages"]
        .as_array()
        .expect("actual child refusal followup messages")
        .iter()
        .filter(|message| message["role"] == "tool" && message["tool_call_id"] == "permission-child-create")
        .filter_map(|message| message["content"].as_str())
        .filter_map(|content| serde_json::from_str::<serde_json::Value>(content).ok())
        .any(|result| result["error_code"] == "child_cancelled");
    assert!(
        !child_cancelled,
        "unavailable approval delivery must return the ordinary permission_required refusal to the child without cancelling its turn"
    );
    assert_eq!(provider.request_count(), 4);
    let child_result = model_tool_result(&provider.request(2), "permission-child-mutation");
    assert!(
        trogonai_harness_contracts::is_permission_denied(&child_result),
        "{child_result}"
    );
    assert_eq!(
        trogonai_harness_contracts::permission_denial_reason(&child_result),
        Some(trogonai_harness_contracts::ToolPermissionDenialReason::PermissionRequired)
    );
    let parent_result = model_tool_result(&provider.request(3), "permission-child-create");
    assert!(
        !trogonai_harness_contracts::is_permission_denied(&parent_result),
        "{parent_result}"
    );
    assert!(
        parent_result.contains("TROGONAI_CHILD_PERMISSION_REQUIRED_OBSERVED"),
        "{parent_result}"
    );
    assert_no_effect(&marker, &output, "TROGONAI_CHILD_MUTATION_EXECUTED");
    let parent: serde_json::Value = serde_json::from_slice(&output.stdout).expect("actual parent JSON result");
    let parent_id =
        trogonai_harness_types::SessionId::new(parent["session_id"].as_str().expect("the actual parent session id"))
            .expect("valid parent session id");
    let events = std::fs::read_to_string(
        profile
            .home()
            .join(".trogonai-agent/sessions")
            .join(parent_id.as_str())
            .join("events.jsonl"),
    )
    .expect("the correlated parent event log");
    let state = trogonai_harness_session::event_log::reduce_jsonl(&events, None)
        .expect("actual parent event reduction")
        .state;
    assert_eq!(state.id, parent_id);
    assert!(
        state
            .history
            .turns()
            .iter()
            .any(|turn| turn
                .execution()
                .is_some_and(|execution| execution
                    .tool_steps
                    .iter()
                    .any(|step| step.tool_calls.iter().any(
                        |call| call.id.as_str() == "permission-child-create" && call.name.as_str() == "subagent"
                    )))),
        "the parent committed the actual child-creation turn"
    );
    terminal_acceptance_tests::persist_requests(&profile, &provider);
}
