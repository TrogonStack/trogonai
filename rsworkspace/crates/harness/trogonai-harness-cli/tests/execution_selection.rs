//! Execution policy must be validated before any native command surface starts.
#![allow(clippy::expect_used, clippy::panic)]

use std::os::unix::ffi::OsStringExt;
use std::process::Command;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[path = "support/agent_binary.rs"]
mod agent_binary;

#[test]
fn an_egress_policy_cannot_be_ignored_by_direct_or_hidden_terminal_surfaces() {
    for backend in [None, Some("direct")] {
        for arguments in [
            vec![],
            vec!["tui"],
            vec!["acp"],
            vec!["ask", "hello"],
            vec!["--trogonai-internal-terminal-host"],
        ] {
            let mut command = Command::new(agent_binary::path());
            command
                .env_clear()
                .env("TROGONAI_AGENT_EGRESS_POLICY", "policy.json")
                .args(&arguments);
            if let Some(backend) = backend {
                command.env("TROGONAI_AGENT_EXECUTION_BACKEND", backend);
            }
            let output = command.output().expect("trogonai-agent starts");
            assert!(!output.status.success(), "{backend:?} {arguments:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains("TROGONAI_AGENT_EGRESS_POLICY requires TROGONAI_AGENT_EXECUTION_BACKEND=docker"),
                "{backend:?} {arguments:?}: {error}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_non_utf8_egress_policy_cannot_disappear_from_execution_configuration() {
    let output = Command::new(agent_binary::path())
        .env_clear()
        .env("TROGONAI_AGENT_EXECUTION_BACKEND", "docker")
        .env("TROGONAI_AGENT_EGRESS_POLICY", std::ffi::OsString::from_vec(vec![0xff]))
        .args(["ask", "hello"])
        .output()
        .expect("trogonai-agent starts");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("TROGONAI_AGENT_EGRESS_POLICY must be valid UTF-8"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn persistent_shell_approval_docker_refuses_native_session_surfaces_before_initialization() {
    for arguments in [
        vec![],
        vec!["tui"],
        vec!["acp"],
        vec!["terminal"],
        vec!["--foreground-session"],
        vec!["--trogonai-internal-terminal-host"],
    ] {
        let mut child = Command::new(agent_binary::path())
            .env_clear()
            .env("TROGONAI_AGENT_EXECUTION_BACKEND", "docker")
            .args(&arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the actual CLI starts");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if child.try_wait().expect("the owned child is observable").is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("Docker selection must reject {arguments:?} before a native session starts");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().expect("the owned CLI is reaped");
        assert!(!output.status.success(), "{arguments:?}");
        assert!(output.stdout.is_empty(), "{arguments:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("Docker execution supports headless `trogonai-agent ask` only; interactive, ACP, and foreground launch surfaces are unavailable"),
            "{arguments:?}: {error}"
        );
        assert!(
            !error.contains("requires TROGONAI_AGENT_DOCKER_IMAGE"),
            "surface admission must precede backend initialization: {arguments:?}: {error}"
        );
    }
}
