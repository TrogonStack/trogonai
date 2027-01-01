//! Drives the real `trogonai-agent acp` and `trogonai-agent ask` binary with a
//! model-call component named by `TROGONAI_AGENT_MODEL_CALL_COMPONENT`.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;
use std::process::{Output, Stdio};

use serde_json::{Value, json};
use trogonai_harness_host::model_call_plugin::fixture;

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::{AcpClient, model_turns, user_texts};
use terminal_acceptance_tests::{Profile, Provider, Reply};

const VARIABLE: &str = "TROGONAI_AGENT_MODEL_CALL_COMPONENT";
const NOTE: &str = "[model-call-plugin] plugin note";

fn installed(profile: &Profile) -> PathBuf {
    let path = profile.home().join("model-call.wasm");
    std::fs::write(&path, fixture::component()).unwrap();
    path
}

fn carries_note(request: &Value) -> bool {
    user_texts(request).iter().any(|text| text.contains(NOTE))
}

#[test]
fn a_selected_model_call_component_reaches_the_parent_turn_and_its_subagent() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "call_child",
            name: "subagent",
            arguments: json!({"command": {"create": {
                "name": "counter", "mode": "one_off", "prompt": "Say how many files the workspace holds."
            }}}),
        },
        Reply::Text("The workspace holds one file."),
        Reply::Text("The child counted one file."),
    ]);
    let profile = Profile::new("model-call-component", Some(provider.url()), false);
    profile.enable_project_context();
    let workspace = profile.workspace();
    provider.retain_requests(&profile);
    let path = installed(&profile);

    let mut client = AcpClient::spawn_with(&profile, &workspace, 1, |command| {
        command.env(VARIABLE, &path);
    });
    let session = client.new_session(&workspace);
    client.prompt(&session, "Ask a child to count the files.");

    let (parent, child): (Vec<_>, Vec<_>) = model_turns(&provider)
        .into_iter()
        .partition(|request| user_texts(request).iter().any(|text| text.contains("Ask a child")));
    assert_eq!((parent.len(), child.len()), (2, 1));
    assert!(carries_note(&parent[0]), "{}", parent[0]);
    assert!(carries_note(&child[0]), "{}", child[0]);
    assert!(child[0].to_string().contains("Say how many files"), "{}", child[0]);
    assert!(!child[0].to_string().contains("Ask a child"), "{}", child[0]);
}

#[test]
fn an_acp_subagent_without_a_model_call_component_sends_no_plugin_note() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "call_child",
            name: "subagent",
            arguments: json!({"command": {"create": {
                "name": "counter", "mode": "one_off", "prompt": "Say how many files the workspace holds."
            }}}),
        },
        Reply::Text("The workspace holds one file."),
        Reply::Text("The child counted one file."),
    ]);
    let profile = Profile::new("model-call-component-acp-child-absent", Some(provider.url()), false);
    profile.enable_project_context();
    let workspace = profile.workspace();
    provider.retain_requests(&profile);

    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.prompt(&session, "Ask a child to count the files.");

    let (parent, child): (Vec<_>, Vec<_>) = model_turns(&provider)
        .into_iter()
        .partition(|request| user_texts(request).iter().any(|text| text.contains("Ask a child")));
    assert_eq!((parent.len(), child.len()), (2, 1));
    assert!(!parent[0].to_string().contains("[model-call-plugin]"), "{}", parent[0]);
    assert!(!child[0].to_string().contains("[model-call-plugin]"), "{}", child[0]);
}

#[test]
fn an_acp_launch_without_a_model_call_component_sends_no_plugin_note() {
    let provider = Provider::new(vec![Reply::Text("Hello.")]);
    let profile = Profile::new("model-call-component-absent", Some(provider.url()), false);
    let workspace = profile.workspace();
    provider.retain_requests(&profile);

    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.prompt(&session, "Say hello.");

    let requests = model_turns(&provider);
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].to_string().contains("[model-call-plugin]"));
}

#[test]
fn an_invalid_model_call_component_stops_the_acp_launch() {
    let profile = Profile::new("model-call-component-invalid", None, false);
    let garbage = profile.home().join("garbage.wasm");
    std::fs::write(&garbage, b"\0asm not a component").unwrap();
    let missing = profile.home().join("missing.wasm");
    for selection in [
        String::new(),
        "model-call.wasm".to_owned(),
        missing.display().to_string(),
        garbage.display().to_string(),
    ] {
        let output = AcpClient::command(&profile, &profile.workspace())
            .env(VARIABLE, &selection)
            .args(["acp", "--model", "pty/model"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{selection:?} launched");
        assert!(stderr.contains(VARIABLE), "{selection:?}: {stderr}");
    }
}

fn ask(profile: &Profile, selection: Option<&str>, prompt: &str) -> Output {
    let mut command = AcpClient::command(profile, &profile.workspace());
    command
        .args(["ask", "--json", "--model", "pty/model", "--tools", "+subagent", prompt])
        .stdin(Stdio::null());
    if let Some(selection) = selection {
        command.env(VARIABLE, selection);
    }
    command.output().unwrap()
}

fn succeeded(output: &Output) {
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_selected_model_call_component_reaches_an_ask_turn_and_its_subagent() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "call_child",
            name: "subagent",
            arguments: json!({"command": {"create": {
                "name": "counter", "mode": "one_off", "prompt": "Say how many files the workspace holds."
            }}}),
        },
        Reply::Text("The workspace holds one file."),
        Reply::Text("The child counted one file."),
    ]);
    let profile = Profile::new("model-call-component-ask", Some(provider.url()), false);
    profile.set_setting("permission", json!({"*": "ask", "subagent": "allow"}));
    provider.retain_requests(&profile);
    let path = installed(&profile);

    succeeded(&ask(&profile, path.to_str(), "Ask a child to count the files."));

    let (parent, child): (Vec<_>, Vec<_>) = model_turns(&provider)
        .into_iter()
        .partition(|request| user_texts(request).iter().any(|text| text.contains("Ask a child")));
    assert_eq!((parent.len(), child.len()), (2, 1));
    assert!(carries_note(&parent[0]), "{}", parent[0]);
    assert!(carries_note(&child[0]), "{}", child[0]);
    assert!(child[0].to_string().contains("Say how many files"), "{}", child[0]);
    assert!(!child[0].to_string().contains("Ask a child"), "{}", child[0]);
}

#[test]
fn an_ask_run_without_a_model_call_component_sends_no_plugin_note() {
    let provider = Provider::new(vec![Reply::Text("Hello.")]);
    let profile = Profile::new("model-call-component-ask-absent", Some(provider.url()), false);
    provider.retain_requests(&profile);

    succeeded(&ask(&profile, None, "Say hello."));

    let requests = model_turns(&provider);
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].to_string().contains("[model-call-plugin]"));
}

#[test]
fn an_ask_subagent_without_a_model_call_component_sends_no_plugin_note() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "call_child",
            name: "subagent",
            arguments: json!({"command": {"create": {
                "name": "counter", "mode": "one_off", "prompt": "Say how many files the workspace holds."
            }}}),
        },
        Reply::Text("The workspace holds one file."),
        Reply::Text("The child counted one file."),
    ]);
    let profile = Profile::new("model-call-component-ask-child-absent", Some(provider.url()), false);
    profile.set_setting("permission", json!({"*": "ask", "subagent": "allow"}));
    provider.retain_requests(&profile);

    succeeded(&ask(&profile, None, "Ask a child to count the files."));

    let (parent, child): (Vec<_>, Vec<_>) = model_turns(&provider)
        .into_iter()
        .partition(|request| user_texts(request).iter().any(|text| text.contains("Ask a child")));
    assert_eq!((parent.len(), child.len()), (2, 1));
    assert!(!parent[0].to_string().contains("[model-call-plugin]"), "{}", parent[0]);
    assert!(!child[0].to_string().contains("[model-call-plugin]"), "{}", child[0]);
}

#[test]
fn an_invalid_model_call_component_stops_the_ask_run() {
    let provider = Provider::new(vec![Reply::Text("Never sent.")]);
    let profile = Profile::new("model-call-component-ask-invalid", Some(provider.url()), false);
    let missing = profile.home().join("missing.wasm").display().to_string();
    for selection in ["", "model-call.wasm", missing.as_str()] {
        let output = ask(&profile, Some(selection), "Say hello.");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{selection:?} ran");
        assert!(stderr.contains(VARIABLE), "{selection:?}: {stderr}");
    }
    assert_eq!(provider.request_count(), 0);
}
