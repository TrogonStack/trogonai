//! A model that was advertised one MCP tool must never see a different tool
//! run under that advertisement, whatever the server did in between.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use terminal_acceptance_tests::private_modes;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

#[path = "support/stale_tool_scenarios.rs"]
mod stale_tool_scenarios;

use stale_tool_scenarios::{
    STALE_REJECTION, executions, fixture, frames, prepared_profile, removal_replies, replacement_replies,
    reshape_replies,
};
use terminal_acceptance_tests::{Profile, Provider, Reply};

const DEADLINE: Duration = Duration::from_secs(40);

struct Run {
    provider: Provider,
    wire: PathBuf,
    stdout: String,
    stderr: String,
    success: bool,
    _profile: Profile,
}

fn tool_result(request: &Value, id: &str) -> Option<String> {
    request["messages"]
        .as_array()?
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .and_then(|message| message["content"].as_str())
        .map(str::to_owned)
}

fn ask(label: &str, replies: Vec<Reply>) -> Run {
    let provider = Provider::new(replies);
    let profile = prepared_profile(label, &provider);
    let wire = profile.home().join("mutable-wire.internal.trogonai.md");
    let mcp = json!({"mcp":{"wire":{"command":"/usr/bin/python3","args":["-I","-S",fixture(),"stdio-mutable",wire],"required":true}}});
    private_modes::write_private(profile.home().join(".trogonai-agent/mcp.json"), mcp.to_string()).unwrap();
    let child = Command::new(agent_binary::path())
        .args(["ask", "Use the wire echo tool."])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TERM", "xterm-256color")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.home().join("workspace"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the actual trogonai binary starts");
    let started = Instant::now();
    let pid = child.id();
    let waiter = std::thread::spawn(move || child.wait_with_output());
    while !waiter.is_finished() {
        if started.elapsed() > DEADLINE {
            let _ = Command::new("/bin/kill").arg(pid.to_string()).status();
            panic!("trogonai-agent ask did not settle; wire={:?}", frames(&wire));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = waiter.join().unwrap().expect("trogonai-agent ask output");
    Run {
        provider,
        wire,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        success: output.status.success(),
        _profile: profile,
    }
}

fn acp(label: &str, replies: Vec<Reply>) -> Run {
    let provider = Provider::with_titles_apart(replies);
    let profile = prepared_profile(label, &provider);
    let wire = profile.home().join("mutable-wire.internal.trogonai.md");
    let workspace = profile.home().join("workspace");
    let mut child = Command::new(agent_binary::path())
        .args(["acp", "--model", "pty/model"])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(&workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(
            std::fs::File::create(profile.home().join("acp-stderr.internal.trogonai.md")).unwrap(),
        ))
        .spawn()
        .expect("the actual trogonai binary starts");
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (sender, frames_out) = std::sync::mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if let Ok(frame) = serde_json::from_str::<Value>(&line)
                && sender.send(frame).is_err()
            {
                break;
            }
        }
    });
    let mut observed = Vec::new();
    let mut send = |frame: Value| {
        writeln!(input, "{frame}").unwrap();
        input.flush().unwrap();
    };
    let mut response = |id: u64| -> Value {
        let started = Instant::now();
        loop {
            let left = DEADLINE
                .checked_sub(started.elapsed())
                .unwrap_or_else(|| panic!("no ACP response {id}; seen={observed:?}"));
            let frame = frames_out
                .recv_timeout(left)
                .unwrap_or_else(|error| panic!("no ACP response {id}: {error}; seen={observed:?}"));
            assert_ne!(
                frame["method"], "session/request_permission",
                "the scenario grants every tool it uses; a prompt means a gate fired: {frame}"
            );
            observed.push(frame.clone());
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
        }
    };
    send(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"stale-identity-client","version":"1"}}}),
    );
    assert!(response(1).get("error").is_none());
    send(
        json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":workspace,"mcpServers":[{"name":"wire","command":"/usr/bin/python3","args":["-I","-S",fixture(),"stdio-mutable",wire],"env":[]}]}}),
    );
    let created = response(2);
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("session/new: {created}"))
        .to_owned();
    send(
        json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":"Use the wire echo tool."}]}}),
    );
    let prompted = response(3);
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    Run {
        provider,
        wire,
        stdout: format!("{observed:?}"),
        stderr: std::fs::read_to_string(profile.home().join("acp-stderr.internal.trogonai.md")).unwrap_or_default(),
        success: prompted.get("error").is_none(),
        _profile: profile,
    }
}

fn result_of(run: &Run, id: &str) -> String {
    let requests = run.provider.requests();
    let last = requests.last().expect("the model was asked at least once");
    tool_result(last, id)
        .unwrap_or_else(|| panic!("no tool result for {id}; stdout={} stderr={}", run.stdout, run.stderr))
}

fn assert_rejected_then_fresh_call_works(run: &Run, fresh_variant: u64, fresh: Value) {
    assert!(run.success, "stdout={} stderr={}", run.stdout, run.stderr);
    let stale = result_of(run, "stale");
    assert!(
        stale.contains(STALE_REJECTION),
        "the stale call must be rejected explicitly, got: {stale}"
    );
    assert!(
        !stale.contains("executed-variant"),
        "the stale call must not report an execution: {stale}"
    );
    assert_eq!(
        executions(&run.wire),
        vec![(fresh_variant, fresh)],
        "only the call made after re-advertisement may reach the server; reselect={:?} fresh={:?}",
        result_of(run, "reselect"),
        result_of(run, "fresh")
    );
    let fresh_result = result_of(run, "fresh");
    assert!(
        fresh_result.contains(&format!("executed-variant-{fresh_variant}")),
        "a fresh call after re-advertisement must succeed, got: {fresh_result}"
    );
}

fn assert_readvertised_with_reshaped_schema(run: &Run) {
    let requests = run.provider.requests();
    let last = requests.last().expect("the model was asked at least once");
    let description = last["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["function"]["name"] == "mcp_wire_echo_0"))
        .map(|tool| tool["function"]["description"].to_string());
    assert!(
        description
            .as_deref()
            .is_some_and(|text| text.contains("Reshaped echo")),
        "after re-selection the model must be shown the current definition, got: {description:?}"
    );
}

#[test]
fn a_reshaped_tool_is_not_run_under_its_old_advertisement() {
    let run = ask("stale-reshape", reshape_replies());
    assert_readvertised_with_reshaped_schema(&run);
    assert_rejected_then_fresh_call_works(&run, 1, json!({"label":"after"}));
}

#[test]
fn a_removed_tool_is_not_run_under_its_old_advertisement() {
    let run = ask("stale-removed", removal_replies());
    assert_rejected_then_fresh_call_works(&run, 0, json!({}));
}

#[test]
fn a_replaced_server_definition_is_not_run_under_the_old_advertisement() {
    let run = ask("stale-replaced", replacement_replies());
    assert_rejected_then_fresh_call_works(&run, 3, json!({}));
}

#[test]
fn acp_does_not_run_a_reshaped_tool_under_its_old_advertisement() {
    let run = acp("acp-stale-reshape", reshape_replies());
    assert_readvertised_with_reshaped_schema(&run);
    assert_rejected_then_fresh_call_works(&run, 1, json!({"label":"after"}));
}

#[test]
fn acp_does_not_run_a_removed_tool_under_its_old_advertisement() {
    let run = acp("acp-stale-removed", removal_replies());
    assert_rejected_then_fresh_call_works(&run, 0, json!({}));
}

#[test]
fn acp_does_not_run_a_replaced_server_definition_under_the_old_advertisement() {
    let run = acp("acp-stale-replaced", replacement_replies());
    assert_rejected_then_fresh_call_works(&run, 3, json!({}));
}

#[test]
fn acp_executes_a_live_mcp_tool_without_this_turn_selecting_it() {
    let run = acp(
        "acp-remembered-direct",
        vec![
            stale_tool_scenarios::echo("remembered", json!({})),
            Reply::Text("REMEMBERED_ACP_DONE"),
        ],
    );
    assert!(run.success, "stdout={} stderr={}", run.stdout, run.stderr);
    assert_eq!(
        executions(&run.wire),
        vec![(0, json!({}))],
        "{}",
        result_of(&run, "remembered")
    );
    assert!(!result_of(&run, "remembered").contains("not selected"));
}
