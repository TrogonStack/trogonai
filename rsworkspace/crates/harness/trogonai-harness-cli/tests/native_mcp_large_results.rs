//! Large MCP text must survive native saved turns without growing model output.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use terminal_acceptance_tests::Reply;

use terminal_acceptance_tests::private_modes;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

const TAIL: &str = "MCP_LARGE_TEXT_UNIQUE_TAIL";

fn replies() -> Vec<terminal_acceptance_tests::Reply> {
    vec![
        Reply::Tool {
            id: "find",
            name: "capability_search",
            arguments: json!({"query":"large", "server":"bulk"}),
        },
        Reply::Tool {
            id: "select",
            name: "mcp_select_tool",
            arguments: json!({"name":"mcp_bulk_large"}),
        },
        Reply::Tool {
            id: "large",
            name: "mcp_bulk_large",
            arguments: json!({}),
        },
        Reply::Text("MCP_LARGE_RESULT_FINISHED"),
    ]
}

fn configure(profile: &terminal_acceptance_tests::Profile) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["permission"] = json!({"*":"deny", "capability_search":"allow", "mcp_select_tool":"allow", "mcp_bulk_large":"allow", "read_tool_result":"allow"});
    std::fs::write(path, settings.to_string()).unwrap();
    let fixture = fixture::path("mcp_large_text_server.py");
    private_modes::write_private(
        profile.home().join(".trogonai-agent/mcp.json"),
        json!({"mcp":{"bulk":{
            "command":"/usr/bin/python3", "args":["-I","-S",fixture], "required":true
        }}})
        .to_string(),
    )
    .unwrap();
}

fn run_ask(profile: &terminal_acceptance_tests::Profile, label: &str, extra: &[&str]) {
    let stdout = profile.home().join(format!("{label}-stdout.internal.trogonai.md"));
    let stderr = profile.home().join(format!("{label}-stderr.internal.trogonai.md"));
    let mut child = Command::new(agent_binary::path())
        .arg("ask")
        .args(extra)
        .arg("Run the controlled tool acceptance request.")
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
        .stdout(std::fs::File::create(stdout).unwrap())
        .stderr(std::fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(
                status.success(),
                "native ask failed: {}",
                std::fs::read_to_string(stderr).unwrap()
            );
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "native ask exceeded its bound: {}",
                std::fs::read_to_string(stderr).unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn result(request: &Value, id: &str) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The script that reads the tail of the `large` result back in the same turn,
/// and the handle its complete envelope is filed under.
fn tail_read_script(text: &str, id: &'static str) -> (Vec<Reply>, trogonai_harness_tools::result_store::ResultHandle) {
    let envelope = format!(
        "{{\"server\":\"bulk\",\"tool\":\"mcp_bulk_large\",\"result\":{}}}",
        json!({"content":[{"type":"text","text":text}]})
    );
    let handle = trogonai_harness_tools::result_store::ResultHandle::for_call("large", "mcp_bulk_large", &envelope);
    let mut script = replies();
    script.insert(3, Reply::Tool {
        id, name: "read_tool_result",
        arguments: json!({"handle":handle.as_str(), "start_byte":envelope.len().saturating_sub(1024), "byte_count":2048}),
    });
    (script, handle)
}

/// Has the fixture server pad its text to `bytes`.
fn pad_fixture_to(profile: &terminal_acceptance_tests::Profile, bytes: usize) {
    let path = profile.home().join(".trogonai-agent/mcp.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["mcp"]["bulk"]["args"]
        .as_array_mut()
        .unwrap()
        .push(json!(bytes.to_string()));
    std::fs::write(path, settings.to_string()).unwrap();
}

fn assert_capped_result(provider: &terminal_acceptance_tests::Provider) {
    let text = result(&provider.request(3), "large");
    let value: Value = serde_json::from_str(&text).unwrap_or_else(|error| {
        panic!("large MCP text must be a successful capped JSON envelope, got {error}: {text}")
    });
    assert_eq!(value["result"]["truncated"], true);
    assert!(text.len() <= 64 * 1024);
    assert!(!text.contains("handle="));
    assert!(value.get("full_output_handle").is_none());
}

#[test]
fn large_mcp_text_is_readable_after_a_saved_native_session_reopens() {
    let expected_text = format!("{}\n{TAIL}\n", "x".repeat(1536 * 1024));
    let (script, expected_handle) = tail_read_script(&expected_text, "same-turn-tail");
    let provider = terminal_acceptance_tests::Provider::new(script);
    let profile = terminal_acceptance_tests::Profile::new("mcp-large-saved", Some(provider.url()), false);
    configure(&profile);
    provider.retain_requests(&profile);
    run_ask(&profile, "first", &[]);
    let told = result(&provider.request(3), "large");
    assert!(
        told.contains(expected_handle.as_str()),
        "saved MCP result must name its complete stored text, got: {told}"
    );
    assert!(told.len() <= 64 * 1024);
    assert!(
        result(&provider.request(4), "same-turn-tail").contains(TAIL),
        "the same turn can read the saved tail"
    );
    let id = profile.only_session_id();
    let session = profile.home().join(".trogonai-agent/sessions").join(&id);
    let results = session.join("tool-results");
    let handle = expected_handle.as_str().to_owned();
    let bytes = std::fs::read(results.join(&handle)).expect("the saved MCP artifact exists");
    assert!(bytes.len() > 1536 * 1024);
    assert!(bytes.windows(TAIL.len()).any(|window| window == TAIL.as_bytes()));
    let events = std::fs::read_to_string(session.join("events.jsonl")).unwrap();
    assert!(
        !events.contains(&"x".repeat(128 * 1024)),
        "full text must not enter the durable event log"
    );
    let reopened = terminal_acceptance_tests::Provider::new(vec![
        terminal_acceptance_tests::Reply::Tool {
            id: "tail",
            name: "read_tool_result",
            arguments: json!({"handle":handle, "start_byte":bytes.len().saturating_sub(1024), "byte_count":2048}),
        },
        terminal_acceptance_tests::Reply::Text("MCP_LARGE_TAIL_READ"),
    ]);
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["providers"]["pty"]["base_url"] = json!(reopened.url());
    std::fs::write(path, settings.to_string()).unwrap();
    run_ask(&profile, "reopened", &["--resume-id", &id]);
    assert!(result(&reopened.request(1), "tail").contains(TAIL));
}

#[test]
fn large_mcp_text_without_save_is_valid_bounded_json_without_a_false_handle() {
    let provider = terminal_acceptance_tests::Provider::new(replies());
    let profile = terminal_acceptance_tests::Profile::new("mcp-large-unsaved", Some(provider.url()), false);
    configure(&profile);
    provider.retain_requests(&profile);
    run_ask(&profile, "unsaved", &["--no-save"]);
    assert_capped_result(&provider);
    let sessions = profile.home().join(".trogonai-agent/sessions");
    assert!(!sessions.exists() || std::fs::read_dir(sessions).unwrap().next().is_none());
}

#[test]
fn a_large_mcp_wire_frame_is_refused_without_publishing_a_full_text_handle() {
    let provider = terminal_acceptance_tests::Provider::new(replies());
    let profile = terminal_acceptance_tests::Profile::new("mcp-large-wire", Some(provider.url()), false);
    configure(&profile);
    provider.retain_requests(&profile);
    pad_fixture_to(&profile, 8 * 1024 * 1024 + 1024);
    run_ask(&profile, "over-wire", &["--no-save"]);
    let text = result(&provider.request(3), "large");
    assert!(
        text.contains("response_frame_too_large"),
        "wire frame refusal must stay distinct from text storage: {text}"
    );
    assert!(text.len() <= 64 * 1024);
    assert!(!text.contains("handle="));
}

#[test]
fn a_result_over_the_filing_threshold_but_under_the_cap_is_filed_with_a_preview() {
    let pad = trogonai_harness_types::DurableToolText::OUT_OF_LINE_ABOVE_BYTES + 8 * 1024;
    let (script, expected_handle) = tail_read_script(&format!("{}\n{TAIL}\n", "x".repeat(pad)), "tail");
    let provider = terminal_acceptance_tests::Provider::new(script);
    let profile = terminal_acceptance_tests::Profile::new("mcp-threshold-saved", Some(provider.url()), false);
    configure(&profile);
    pad_fixture_to(&profile, pad);
    provider.retain_requests(&profile);
    run_ask(&profile, "threshold", &[]);
    let told = result(&provider.request(3), "large");
    assert!(
        told.contains(expected_handle.as_str()),
        "a result over the filing threshold must be filed, got {} bytes inline",
        told.len()
    );
    assert!(told.contains(TAIL), "the preview keeps the end of the filed result");
    assert!(told.len() < trogonai_harness_types::DurableToolText::OUT_OF_LINE_ABOVE_BYTES);
    assert!(result(&provider.request(4), "tail").contains(TAIL));
}
