//! A configured trace must record what the agent loop of `trogonai-agent ask` does, not only
//! what the host around it does.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::process::Command;

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{Profile, Provider, Reply};

fn read(id: &'static str) -> Reply {
    Reply::Tool {
        id,
        name: "read_file",
        arguments: json!({"path":"status.txt"}),
    }
}

#[test]
fn a_headless_ask_traces_its_agent_loop_into_the_configured_log() {
    let provider = Provider::new(vec![
        read("r1"),
        read("r2"),
        read("r3"),
        read("r4"),
        read("r5"),
        read("r6"),
        Reply::Text("still waiting"),
    ]);
    let profile = Profile::new("ask-agent-trace", Some(provider.url()), false);
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["providers"]["pty"]["model_metadata"] =
        json!({"pty/model":{"context_window":65536,"max_output_tokens":4096,"supports_tool_use":true}});
    std::fs::write(path, settings.to_string()).unwrap();
    std::fs::write(profile.workspace().join("status.txt"), "status: waiting\n").unwrap();
    let log = profile.home().join("agent-trace.internal.trogonai.md");

    let output = Command::new(agent_binary::path())
        .args(["ask", "--", "Wait until status.txt says ready."])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_TRACE_LOG", &log)
        .env("TROGONAI_AGENT_TRACE_SCOPES", "agent")
        .current_dir(profile.workspace())
        .output()
        .expect("the actual trogonai binary runs");

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let trace = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        trace
            .lines()
            .any(|line| line.contains("[agent] event=tool_progress_warned")),
        "the loop's warning that its steps only repeated is in the trace: {trace}"
    );
}
