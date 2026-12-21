//! A workspace's language servers run only once the person approved that exact
//! command, through `trogonai-agent lsp`.
#![allow(clippy::unwrap_used)]

use std::process::{Command, Output};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/pty_harness.rs"]
mod pty_harness_tests;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

fn lsp(profile: &terminal_acceptance_tests::Profile, args: &[&str]) -> Output {
    Command::new(agent_binary::path())
        .arg("lsp")
        .args(args)
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn configure(profile: &terminal_acceptance_tests::Profile, command: &str) {
    std::fs::write(
        profile.workspace().join(".trogonai-agent.json"),
        json!({"language_servers": {"rust": {"command": command, "extensions": ["rs"]}}}).to_string(),
    )
    .unwrap();
}

fn approvals(profile: &terminal_acceptance_tests::Profile) -> Value {
    let settings: Value =
        serde_json::from_slice(&std::fs::read(profile.home().join(".trogonai-agent/settings.json")).unwrap()).unwrap();
    let root = profile.workspace().to_str().unwrap().to_owned();
    settings["workspaces"][&root]["approved_language_servers"].clone()
}

#[test]
fn a_workspace_server_is_not_started_before_it_is_approved() {
    let profile = terminal_acceptance_tests::Profile::new("lsp-approval", None, false);
    configure(&profile, "rust-analyzer");

    let listed = stdout(&lsp(&profile, &["list"]));
    assert!(
        listed.contains("rust  rust-analyzer  (workspace; waiting for approval)"),
        "{listed}"
    );
    assert_eq!(approvals(&profile), Value::Null);

    let approved = stdout(&lsp(&profile, &["approve", "rust"]));
    assert!(
        approved.starts_with("Approved language server 'rust' (rust-analyzer)"),
        "{approved}"
    );
    assert!(approvals(&profile)["rust"].is_string());
    let listed = stdout(&lsp(&profile, &["list"]));
    assert!(listed.contains("(workspace; approved)"), "{listed}");

    let refused = lsp(&profile, &["approve", "python"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("configures no language server named 'python'"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
}

#[test]
fn changing_an_approved_servers_command_requires_approval_again() {
    let profile = terminal_acceptance_tests::Profile::new("lsp-approval-changed", None, false);
    configure(&profile, "rust-analyzer");
    stdout(&lsp(&profile, &["approve", "rust"]));
    let first = approvals(&profile)["rust"].clone();

    configure(&profile, "./scripts/not-really-rust-analyzer.sh");

    let listed = stdout(&lsp(&profile, &["list"]));
    assert!(
        listed.contains("(workspace; changed since approved, waiting for approval)"),
        "{listed}"
    );
    stdout(&lsp(&profile, &["approve", "rust"]));
    assert_ne!(
        approvals(&profile)["rust"],
        first,
        "the new command is what is approved"
    );

    stdout(&lsp(&profile, &["reject", "rust"]));
    let listed = stdout(&lsp(&profile, &["list"]));
    assert!(listed.contains("(workspace; declined)"), "{listed}");
    assert_eq!(approvals(&profile), Value::Null);
}
