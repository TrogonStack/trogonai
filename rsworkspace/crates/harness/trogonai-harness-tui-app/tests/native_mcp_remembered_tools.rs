//! Remembered MCP calls still use the current catalog and ordinary permissions.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/tui_binary.rs"]
mod tui_binary;

use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::time::Duration;

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[expect(
    dead_code,
    reason = "shared fixtures also define scenarios used by the stale-identity test target"
)]
#[path = "../../trogonai-harness-cli/tests/support/stale_tool_scenarios.rs"]
mod stale_tool_scenarios;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance::{Profile, Provider, Reply};
use terminal_acceptance_tests as terminal_acceptance;

fn configure(profile: &Profile) -> std::path::PathBuf {
    let wire = profile.home().join("remembered-wire.internal.trogonai.md");
    std::fs::write(profile.home().join(".trogonai-agent/mcp.json"), json!({"mcp":{"wire":{
        "command":"/usr/bin/python3", "args":["-I","-S",stale_tool_scenarios::fixture(),"stdio-mutable-large",wire],"required":true
    }}}).to_string()).unwrap();
    wire
}

fn select() -> Reply {
    Reply::Tool {
        id: "select",
        name: "mcp_select_tool",
        arguments: json!({"name":"mcp_wire_echo_0"}),
    }
}
fn echo(id: &'static str) -> Reply {
    Reply::Tool {
        id,
        name: "mcp_wire_echo_0",
        arguments: json!({}),
    }
}
fn ask(profile: &Profile, resume: Option<&str>) -> Value {
    let mut command = Command::new(tui_binary::path());
    command.args(["ask", "--json"]);
    if let Some(session) = resume {
        command.args(["--resume", session]);
    }
    let output = command
        .arg("Call the remembered MCP tool.")
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TERM", "xterm-256color")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).expect("ask JSON")
}

#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn a_resumed_ask_executes_a_remembered_mcp_tool_without_another_selection() {
    let provider = Provider::new(vec![
        select(),
        echo("first"),
        Reply::Text("FIRST_DONE"),
        echo("remembered"),
        Reply::Text("RESUMED_DONE"),
    ]);
    let profile = stale_tool_scenarios::prepared_profile("remembered-ask", &provider);
    let wire = configure(&profile);
    let first = ask(&profile, None);
    let session = first["session_id"].as_str().expect("saved session");
    let _ = ask(&profile, Some(session));
    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    let resumed_tools: Vec<_> = requests[3]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    // The server is deferred, so the resumed turn offers selection, and offers the tool only
    // because the session selected it before. It runs without being selected again.
    assert!(
        resumed_tools.contains(&"mcp_select_tool") && resumed_tools.contains(&"mcp_wire_echo_0"),
        "{resumed_tools:?}"
    );
    let output = pty_harness::tool_result(&requests[4], "remembered");
    assert!(!output.contains("not selected"), "{output}");
    assert_eq!(
        stale_tool_scenarios::executions(&wire),
        vec![(0, json!({})), (0, json!({}))]
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_turns_recover_an_mcp_definition_before_permissions_and_count_mcp_calls() {
    let name = "native_turns_recover_an_mcp_definition_before_permissions_and_count_mcp_calls";
    if pty_harness::acceptance_child_or_skip(name) {
        return;
    }
    let provider = Provider::new(vec![
        select(),
        echo("first"),
        Reply::Text("FIRST_NATIVE_DONE"),
        echo("remembered"),
        echo("remembered-again"),
        Reply::Text("SECOND_NATIVE_DONE"),
    ]);
    let profile = stale_tool_scenarios::prepared_profile("remembered-native", &provider);
    let wire = configure(&profile);
    let terminal =
        pty_harness::AcceptancePty::start_with_watchdog(name, &profile, &["tui"], &[], Duration::from_secs(30));
    terminal.submit("/appearance minimal");
    terminal.until("Tool-call grouping is on");
    terminal.submit("Load and call the echo tool.");
    terminal.until("FIRST_NATIVE_DONE");
    terminal.submit("Call it again without selecting.");
    let bytes = terminal.until("SECOND_NATIVE_DONE");
    let shown = String::from_utf8_lossy(&bytes);
    assert!(shown.contains("MCP call"), "{shown}");
    let requests = provider.requests();
    assert_eq!(requests.len(), 6);
    assert!(!pty_harness::tool_result(&requests[4], "remembered").contains("not selected"));
    assert_eq!(stale_tool_scenarios::executions(&wire).len(), 3);
    terminal.finish();
}

#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn a_denied_unselected_mcp_tool_never_reaches_the_server() {
    let provider = Provider::new(vec![echo("denied"), Reply::Text("DENIED_DONE")]);
    let profile = stale_tool_scenarios::prepared_profile("remembered-denied", &provider);
    let wire = configure(&profile);
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["permission"]["mcp_wire_echo_0"] = json!("deny");
    std::fs::write(path, settings.to_string()).unwrap();
    let _ = ask(&profile, None);
    assert!(stale_tool_scenarios::executions(&wire).is_empty());
    let output = pty_harness::tool_result(&provider.requests()[1], "denied");
    assert!(!output.contains("fixture echo"), "{output}");
}

#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn an_unknown_unselected_mcp_name_never_reaches_the_server() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "missing",
            name: "mcp_wire_missing",
            arguments: json!({}),
        },
        Reply::Text("MISSING_DONE"),
    ]);
    let profile = stale_tool_scenarios::prepared_profile("remembered-missing", &provider);
    let wire = configure(&profile);
    let _ = ask(&profile, None);
    assert!(stale_tool_scenarios::executions(&wire).is_empty());
    let output = pty_harness::tool_result(&provider.requests()[1], "missing");
    assert!(output.contains("mcp_wire_missing"), "{output}");
    assert!(
        output.contains("not selected") || output.contains("Unsupported tool"),
        "{output}"
    );
}
