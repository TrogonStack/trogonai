#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Runs the real binary: `--help` works and impossible flag combinations are refused before
//! anything is connected.

use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_trogon-sandbox-wasmcloud-worker");

fn run(args: &[&str]) -> Output {
    let ledger = std::env::temp_dir().join("trogon-wasmcloud-worker-smoke.ledger");
    Command::new(BIN)
        .arg("--dispatch-ledger-file")
        .arg(ledger)
        .args(args)
        .env_remove("SANDBOX_WASMCLOUD_CONTROL")
        .env_remove("SANDBOX_WASMCLOUD_INGRESS_URL")
        .output()
        .expect("the binary runs")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn help_runs_and_names_the_control_flags() {
    let output = Command::new(BIN).arg("--help").output().expect("the binary runs");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    for flag in [
        "--control",
        "--host-id",
        "--host-group",
        "--host-nats-url",
        "--host-freshness-secs",
        "--guest-registry-allow",
    ] {
        assert!(text.contains(flag), "--help does not mention {flag}");
    }
}

#[test]
fn nats_control_needs_a_host_selection() {
    let output = run(&["--control", "nats"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("--host-id or --host-group"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_host_id_and_a_host_group_are_exclusive() {
    let output = run(&["--control", "nats", "--host-id", "h", "--host-group", "g"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("cannot be used with"), "{}", stderr(&output));
}

#[test]
fn nats_flags_are_refused_with_the_desktop_control() {
    let output = run(&["--control", "desktop", "--host-id", "h"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("only apply to --control nats"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn the_desktop_socket_is_refused_with_the_nats_control() {
    let output = run(&["--control", "nats", "--host-id", "h", "--desktop-socket", "/tmp/x.sock"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("only applies to --control desktop"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_zero_freshness_window_is_refused() {
    let output = run(&["--control", "nats", "--host-group", "g", "--host-freshness-secs", "0"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("at least 1"), "{}", stderr(&output));
}

#[test]
fn a_host_group_requires_explicit_shared_ingress() {
    let output = run(&["--control", "nats", "--host-group", "g"]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("shared --ingress-url"));
}
