//! Scenarios shared by every entry point that must refuse to run an MCP tool
//! under an advertisement the server has since changed.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::terminal_acceptance::{Profile, Provider, Reply};

pub const STALE_REJECTION: &str = "definition changed or removed since it was advertised";

pub fn frames(wire: &Path) -> Vec<Value> {
    std::fs::read_to_string(wire)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("actual MCP wire frame"))
        .collect()
}

pub fn fixture() -> PathBuf {
    // Both crates that include this sit beside trogonai-harness-cli. Bazel names
    // the manifest directory relative to the runfiles root, and the agent starts
    // the server from its own workspace, so the path is made absolute here.
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate sits in a crates directory");
    std::path::absolute(crates.join("trogonai-harness-cli/tests/fixtures/mcp_wire_server.py"))
        .expect("the current directory resolves")
}

pub fn prepared_profile(label: &str, provider: &Provider) -> Profile {
    let profile = Profile::new(label, Some(provider.url()), false);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["permission"] = json!({
        "*": "deny",
        "capability_search": "allow",
        "mcp_select_tool": "allow",
        "mcp_wire_echo_0": "allow",
        "mcp_wire_mutate": "allow",
        "mcp_wire_filler_*": "allow"
    });
    settings["permission_mode"] = json!("ask");
    settings["providers"]["pty"]["model_metadata"] =
        json!({"pty/model":{"context_window":65536,"max_output_tokens":4096,"supports_tool_use":true}});
    std::fs::write(settings_path, settings.to_string()).unwrap();
    profile
}

pub fn discover() -> Vec<Reply> {
    vec![
        Reply::Tool {
            id: "find",
            name: "capability_search",
            arguments: json!({"query":"wire echo","server":"wire"}),
        },
        Reply::Tool {
            id: "select",
            name: "mcp_select_tool",
            arguments: json!({"name":"mcp_wire_echo_0"}),
        },
        Reply::Tool {
            id: "select-mutate",
            name: "mcp_select_tool",
            arguments: json!({"name":"mcp_wire_mutate"}),
        },
    ]
}

pub fn mutate(id: &'static str, variant: u64) -> Reply {
    Reply::Tool {
        id,
        name: "mcp_wire_mutate",
        arguments: json!({"variant": variant}),
    }
}

pub fn echo(id: &'static str, arguments: Value) -> Reply {
    Reply::Tool {
        id,
        name: "mcp_wire_echo_0",
        arguments,
    }
}

pub fn reselect(id: &'static str) -> Reply {
    Reply::Tool {
        id,
        name: "mcp_select_tool",
        arguments: json!({"name":"mcp_wire_echo_0"}),
    }
}

pub fn executions(wire: &Path) -> Vec<(u64, Value)> {
    frames(wire)
        .iter()
        .filter(|frame| frame["fixture"] == "executed")
        .map(|frame| {
            (
                frame["variant"].as_u64().expect("executed variant"),
                frame["arguments"].clone(),
            )
        })
        .collect()
}

pub fn reshape_replies() -> Vec<Reply> {
    let mut replies = discover();
    replies.extend([
        mutate("mutate", 1),
        echo("stale", json!({})),
        reselect("reselect"),
        echo("fresh", json!({"label":"after"})),
        Reply::Text("DONE"),
    ]);
    replies
}

pub fn removal_replies() -> Vec<Reply> {
    let mut replies = discover();
    replies.extend([
        mutate("mutate", 2),
        echo("stale", json!({})),
        mutate("restore", 0),
        Reply::Tool {
            id: "reselect",
            name: "capability_search",
            arguments: json!({"query":"wire echo","server":"wire"}),
        },
        echo("fresh", json!({})),
        Reply::Text("DONE"),
    ]);
    replies
}

pub fn replacement_replies() -> Vec<Reply> {
    let mut replies = discover();
    replies.extend([
        mutate("mutate", 3),
        echo("stale", json!({})),
        reselect("reselect"),
        echo("fresh", json!({})),
        Reply::Text("DONE"),
    ]);
    replies
}
