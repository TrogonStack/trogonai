//! Drives the real `trogonai-agent ask` binary against the scripted provider and
//! reads the first chat-completions request it sends: which tools it declares,
//! and how many bytes of system text and tool definitions every round resends.
#![allow(clippy::expect_used)]

use std::process::{Command, Output};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{Profile, Provider, Reply};

/// Ceilings for what a plain `ask` resends on every round, in bytes of JSON.
///
/// Set just above what the request measured when the budget was introduced, so
/// growth is a deliberate change to these numbers rather than an accident.
/// Lower them when a change makes the request smaller.
const SYSTEM_BYTES_BUDGET: usize = 13_000;
const TOOL_BYTES_BUDGET: usize = 34_000;

fn ask(profile: &Profile) -> Output {
    Command::new(agent_binary::path())
        .args(["ask", "--no-save", "--", "Answer the fixture request."])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .output()
        .expect("the actual trogonai binary runs")
}

fn first_request(permission: Option<Value>) -> Value {
    let provider = Provider::with_titles_apart(vec![Reply::Text("done")]);
    let profile = Profile::new("request-budget", Some(provider.url()), false);
    if let Some(permission) = permission {
        let path = profile.home().join(".trogonai-agent/settings.json");
        let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).expect("settings")).expect("json");
        settings["permission"] = permission;
        std::fs::write(path, settings.to_string()).expect("settings are writable");
    }
    let output = ask(&profile);
    assert!(
        output.status.success(),
        "ask failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    provider
        .requests()
        .into_iter()
        .find(|request| request.get("tools").is_some())
        .expect("a model turn request carries a tool list")
}

fn declared_tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .expect("tools is a list")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn a_tool_a_permission_rule_denies_is_not_declared_to_the_model() {
    let request = first_request(Some(json!({ "delete_file": "deny" })));
    let names = declared_tool_names(&request);

    assert!(
        names.iter().any(|name| name == "read_file"),
        "an allowed tool is still declared: {names:?}"
    );
    assert!(
        !names.iter().any(|name| name == "delete_file"),
        "a denied tool must not be offered: {names:?}"
    );
}

#[test]
fn the_first_request_stays_within_its_size_budget() {
    let request = first_request(None);
    let system_bytes: usize = request["messages"]
        .as_array()
        .expect("messages is a list")
        .iter()
        .filter(|message| message["role"] == "system")
        .map(|message| message["content"].to_string().len())
        .sum();
    let tool_bytes = request["tools"].to_string().len();

    eprintln!(
        "system={system_bytes} bytes, tools={tool_bytes} bytes across {} tools",
        declared_tool_names(&request).len()
    );
    assert!(
        system_bytes <= SYSTEM_BYTES_BUDGET,
        "system text grew to {system_bytes} bytes, budget {SYSTEM_BYTES_BUDGET}"
    );
    assert!(
        tool_bytes <= TOOL_BYTES_BUDGET,
        "tool definitions grew to {tool_bytes} bytes, budget {TOOL_BYTES_BUDGET}"
    );
}
