//! A launch that names a component runs in it or does not run.
#![allow(clippy::expect_used, clippy::panic)]

use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
#[cfg(unix)]
use std::time::{Duration, Instant};

use serde_json::json;
use trogon_std::env::{ReadEnv, SystemEnv};

#[path = "support/agent_binary.rs"]
mod agent_binary;

fn launch(component: &Path, home: &Path, port: u16) -> Output {
    command(component, home, port).output().expect("launch")
}

fn command(component: &Path, home: &Path, port: u16) -> Command {
    let mut command = Command::new(agent_binary::path());
    command
        .env_clear()
        .arg("hosted-acp")
        .current_dir(home)
        .env("HOME", home)
        .env("TROGONAI_HOSTED_COMPONENT", component)
        .env(
            "TROGONAI_HOSTED_PROVIDER",
            json!({"localproxy":{
                "protocol":"openai-chat-completions", "base_url":format!("http://127.0.0.1:{port}/v1"),
                "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
                "model_metadata":{"pty/model":{"context_window":128000}}
            }})
            .to_string(),
        )
        .env("TROGONAI_HOSTED_PROXY_KEY", "secret-proxy-key");
    // Without it a coverage build writes its profile into the home under test.
    if let Some(profile) = SystemEnv.var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    command
}

#[test]
fn both_launch_paths_refuse_relative_policy_paths_before_reading_a_turn() {
    let home = tempfile::tempdir().expect("home");
    for native in [true, false] {
        let mut launch = command(Path::new("/hosted.wasm"), home.path(), 9);
        if native {
            launch.env_remove("TROGONAI_HOSTED_COMPONENT");
        }
        let ended = launch
            .env("TROGONAI_HOSTED_POLICY_COMPONENT", "relative.wasm")
            .output()
            .expect("launch");
        assert!(!ended.status.success());
        assert!(ended.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&ended.stderr)
                .contains("TROGONAI_HOSTED_POLICY_COMPONENT: expected an absolute component path")
        );
    }
}

#[test]
fn policy_excerpts_opt_in_validates_flag_and_requires_policy_component() {
    let home = tempfile::tempdir().expect("home");
    let missing_policy = command(Path::new("/hosted.wasm"), home.path(), 9)
        .env_remove("TROGONAI_HOSTED_COMPONENT")
        .env("TROGONAI_HOSTED_POLICY_EXCERPTS", "1")
        .output()
        .expect("launch");
    assert!(!missing_policy.status.success());
    assert!(missing_policy.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&missing_policy.stderr)
            .contains("TROGONAI_HOSTED_POLICY_EXCERPTS requires TROGONAI_HOSTED_POLICY_COMPONENT")
    );

    let invalid = command(Path::new("/hosted.wasm"), home.path(), 9)
        .env_remove("TROGONAI_HOSTED_COMPONENT")
        .env("TROGONAI_HOSTED_POLICY_COMPONENT", "/missing-policy.wasm")
        .env("TROGONAI_HOSTED_POLICY_EXCERPTS", "private-secret")
        .output()
        .expect("launch");
    let stderr = String::from_utf8_lossy(&invalid.stderr);
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
    assert!(
        stderr.contains("TROGONAI_HOSTED_POLICY_EXCERPTS must be 0, 1, false or true"),
        "{stderr}"
    );
    assert!(!stderr.contains("private-secret"), "{stderr}");
}

#[test]
fn a_component_launch_validates_hook_selection_before_startup() {
    let home = tempfile::tempdir().expect("home");
    let ended = command(Path::new("/hosted.wasm"), home.path(), 9)
        .env("TROGONAI_HOSTED_HOOK_COMPONENT", "relative.wasm")
        .output()
        .expect("launch");
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert!(!ended.status.success());
    assert!(ended.stdout.is_empty());
    assert!(
        stderr.contains("TROGONAI_HOSTED_HOOK_COMPONENT: expected an absolute component path"),
        "{stderr}"
    );
}

#[test]
fn a_component_that_cannot_run_ends_the_launch_without_a_native_turn() {
    let home = tempfile::tempdir().expect("home");
    let files = tempfile::tempdir().expect("files");
    let garbage = files.path().join("garbage.wasm");
    std::fs::write(&garbage, b"private file").expect("write");
    let empty = files.path().join("trogonai-hosted-acp.wasm");
    // A valid component that exports none of the hosted world.
    std::fs::write(&empty, b"\0asm\x0d\0\x01\0").expect("write");
    let proxy = TcpListener::bind("127.0.0.1:0").expect("proxy");
    proxy.set_nonblocking(true).expect("nonblocking");
    let port = proxy.local_addr().expect("address").port();

    for (component, reason) in [
        (Path::new(""), "absolute component path"),
        (Path::new("relative.wasm"), "absolute component path"),
        (&files.path().join("missing.wasm"), "component:"),
        (&garbage, "component:"),
        (&empty, "component:"),
    ] {
        let ended = launch(component, home.path(), port);
        let stderr = String::from_utf8_lossy(&ended.stderr);
        assert!(!ended.status.success(), "{}", component.display());
        assert!(ended.stdout.is_empty(), "{}", component.display());
        assert!(stderr.contains(reason), "{}: {stderr}", component.display());
        assert!(
            !stderr.contains("secret-proxy-key") && !stderr.contains("private file"),
            "{stderr}"
        );
    }
    assert!(proxy.accept().is_err(), "a failed launch reached the proxy");
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}

#[test]
fn invalid_guest_limits_stop_before_component_loading() {
    let home = tempfile::tempdir().expect("home");
    for name in ["TROGONAI_HOSTED_COMPONENT_FUEL", "TROGONAI_HOSTED_COMPONENT_TIMEOUT_MS"] {
        for value in ["", "0", "-1", "+2", "1.5", "18446744073709551616", "private value"] {
            let ended = command(Path::new("/missing.wasm"), home.path(), 9)
                .env(name, value)
                .output()
                .expect("launch");
            assert!(!ended.status.success());
            assert!(ended.stdout.is_empty());
            let diagnostic = String::from_utf8_lossy(&ended.stderr);
            assert!(
                diagnostic.contains(&format!("{name} must be a positive integer")),
                "{diagnostic}"
            );
            assert!(!diagnostic.contains("private value"));
        }
        let native = command(Path::new("/missing.wasm"), home.path(), 9)
            .env_remove("TROGONAI_HOSTED_COMPONENT")
            .env(name, "1")
            .output()
            .expect("native launch");
        assert!(!native.status.success());
        assert!(String::from_utf8_lossy(&native.stderr).contains("limits require TROGONAI_HOSTED_COMPONENT"));
    }
}

#[test]
fn invalid_process_deadlines_fail_before_loading_the_guest() {
    let home = tempfile::tempdir().expect("home");
    for value in ["", "0", "-1", "+2", "18446744073709551616", "private value"] {
        let output = command(Path::new("/missing.wasm"), home.path(), 9)
            .env("TROGONAI_HOSTED_PROCESS_TIMEOUT_MS", value)
            .output()
            .expect("launch");
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1));
        assert!(error.contains("TROGONAI_HOSTED_PROCESS_TIMEOUT_MS"), "{error}");
        assert!(!error.contains("private value"));
        assert!(output.stdout.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn the_process_deadline_interrupts_a_blocked_component_load() {
    let home = tempfile::tempdir().expect("home");
    let pipe = home.path().join("guest.wasm");
    assert!(Command::new("mkfifo").arg(&pipe).status().expect("mkfifo").success());
    let proxy = TcpListener::bind("127.0.0.1:0").expect("proxy");
    proxy.set_nonblocking(true).expect("nonblocking");
    let mut child = command(&pipe, home.path(), proxy.local_addr().expect("address").port())
        .env("TROGONAI_HOSTED_PROCESS_TIMEOUT_MS", "200")
        .spawn()
        .expect("launch");
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("child status") {
            assert_eq!(status.code(), Some(124));
            assert!(started.elapsed() >= Duration::from_millis(150));
            break;
        }
        if started.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the process remained blocked while loading the component");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(proxy.accept().is_err());
}

#[test]
fn embedded_requires_a_bundled_guest_and_enforces_fuel() {
    let home = tempfile::tempdir().expect("home");
    let output = command(Path::new("embedded"), home.path(), 9)
        .env("TROGONAI_HOSTED_COMPONENT_FUEL", "1")
        .output()
        .expect("launch");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    if cfg!(trogonai_embedded_hosted_acp) {
        assert!(error.contains("hosted guest fuel exhausted"), "{error}");
    } else {
        assert!(error.contains("no embedded hosted component"), "{error}");
    }
}
