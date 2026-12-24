//! Request-only settings share safe configuration admission.
#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use std::process::{Command, Output};
#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests::{Profile, Provider, Reply};

fn ask(profile: &Profile, args: &[&str], step_env: Option<&str>) -> Output {
    let mut command = Command::new(agent_binary::path());
    command
        .args(["ask", "--json", "--no-save", "--timeout", "10000"])
        .args(args)
        .arg("Answer the fixture request.")
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace());
    if let Some(value) = step_env {
        command.env("TROGONAI_AGENT_MAX_AGENT_STEPS", value);
    }
    command.output().unwrap()
}
fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
#[test]
fn request_only_context_override_reaches_the_actual_provider_without_saving() {
    const MARKER: &str = "CONFIG_REQUEST_ONLY_CONTEXT_FIXTURE";
    let provider = Provider::new(vec![Reply::Text("context override delivered")]);
    let profile = Profile::new("native-config-context", Some(provider.url()), false);
    std::fs::write(profile.workspace().join("AGENTS.md"), MARKER).unwrap();
    let settings = profile.home().join(".trogonai-agent/settings.json");
    let original = std::fs::read(&settings).unwrap();
    success(ask(&profile, &["--config", "context=true"], None));
    assert_eq!(provider.request_count(), 1);
    assert!(provider.request(0)["messages"].to_string().contains(MARKER));
    assert_eq!(std::fs::read(settings).unwrap(), original);
}
fn two_steps() -> Vec<Reply> {
    vec![
        Reply::Tool {
            id: "config-step",
            name: "glob_files",
            arguments: json!({"pattern":"*.md"}),
        },
        Reply::Text("configured steps completed"),
    ]
}
#[test]
fn repeated_config_last_value_and_process_step_override_reach_the_run() {
    for (args, env) in [
        (
            vec!["--config", "max_agent_steps=1", "--config", "max_agent_steps=2"],
            None,
        ),
        (vec!["--config", "max_agent_steps=1"], Some("2")),
    ] {
        let provider = Provider::new(two_steps());
        let profile = Profile::new("native-config-steps", Some(provider.url()), false);
        let settings = profile.home().join(".trogonai-agent/settings.json");
        let original = std::fs::read(&settings).unwrap();
        let value = success(ask(&profile, &args, env));
        assert_eq!(value["output"], "configured steps completed");
        assert_eq!(provider.request_count(), 2);
        assert_eq!(std::fs::read(settings).unwrap(), original);
    }
}
#[test]
fn dedicated_authority_in_generic_config_is_refused_before_a_provider_request() {
    for assignment in [
        "permission_mode=full-access",
        "provider=other",
        "model=other/model",
        "review_model=other/reviewer",
        "credential_source=stored_key",
        "mcp={}",
        "workspaces={}",
    ] {
        let provider = Provider::new(vec![Reply::Text("unexpected request")]);
        let profile = Profile::new("native-config-refused", Some(provider.url()), false);
        let settings = profile.home().join(".trogonai-agent/settings.json");
        let original = std::fs::read(&settings).unwrap();
        let output = ask(&profile, &["--config", assignment], None);
        assert!(!output.status.success(), "{assignment}");
        assert_eq!(provider.request_count(), 0, "{assignment}");
        assert_eq!(std::fs::read(settings).unwrap(), original);
    }
}
