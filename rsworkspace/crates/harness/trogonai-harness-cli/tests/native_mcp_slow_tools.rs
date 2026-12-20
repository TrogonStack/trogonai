//! Native deadlines retain their meaning and their configured scope.
#![allow(clippy::panic, clippy::unwrap_used)]
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use terminal_acceptance_tests::Reply;

use terminal_acceptance_tests::private_modes;
#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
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

#[test]
fn a_native_mcp_deadline_reports_timeout_guidance_and_cancels_its_own_request() {
    check_native_mcp(40);
}

#[test]
fn an_admitted_schema_keeps_the_provider_description_cap_explicit() {
    check_native_mcp(400);
}

fn check_native_mcp(description_repeats: usize) {
    let provider = terminal_acceptance_tests::Provider::new(vec![
        Reply::Tool {
            id: "find",
            name: "capability_search",
            arguments: json!({"query":"slow", "server":"slow"}),
        },
        Reply::Tool {
            id: "slow",
            name: "mcp_slow_wait",
            arguments: json!({}),
        },
        Reply::Text("SLOW_TOOL_FINISHED"),
    ]);
    let profile = terminal_acceptance_tests::Profile::new("mcp-slow-deadline", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["context_limits"] = json!({"mcp_description_bytes":8});
    settings["permission"] = json!({"*":"deny", "capability_search":"allow", "mcp_slow_wait":"allow"});
    std::fs::write(settings_path, settings.to_string()).unwrap();
    let fixture = fixture::path("mcp_slow_server.py");
    let log = profile.home().join("slow-wire.internal.trogonai.md");
    private_modes::write_private(
        profile.home().join(".trogonai-agent/mcp.json"),
        json!({"mcp":{"slow":{
            "command":"/usr/bin/python3", "args":["-I","-S",fixture,log,description_repeats.to_string()],
            "operation_timeout_ms":150, "startup_timeout_ms":5000, "required":true
        }}})
        .to_string(),
    )
    .unwrap();
    run_ask(&profile, "slow", &["--no-save"]);
    let next = provider.request(1);
    let page: Value = serde_json::from_str(&result(&next, "find")).unwrap();
    let entry = &page["mcp_tools"][0];
    assert_eq!(page["counts"]["mcp_tools"], 1);
    assert_eq!(entry["schema_loaded"], true);
    assert!(entry.get("purpose").is_none());
    assert!(entry.get("context_limit").is_none());
    let selected = next["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == entry["name"])
        .unwrap();
    assert!(selected["function"]["description"].as_str().unwrap().len() > entry["description"].as_str().unwrap().len());
    let description = format!("slow controlled tool {}", "detail ".repeat(description_repeats));
    let provider_description = selected["function"]["description"].as_str().unwrap();
    assert_eq!(
        provider_description,
        trogonai_harness_contracts::schema::capped_description(&description).as_ref()
    );
    assert_eq!(selected["function"]["parameters"], json!({"type":"object"}));
    if description.len() > trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES {
        assert!(provider_description.ends_with(trogonai_harness_contracts::schema::TRUNCATION_MARKER));
    }
    let told = result(&provider.request(2), "slow");
    assert!(told.contains("timed out"), "{told}");
    assert!(told.contains("operation_timeout_ms"), "{told}");
    assert!(!told.contains("Cancelled"), "{told}");
    let frames: Vec<Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        frames.iter().any(|frame| frame["fixture"] == "exited"),
        "the native runtime closes its child: {frames:?}"
    );
    let call = frames.iter().find(|frame| frame["method"] == "tools/call").unwrap();
    let cancelled = frames
        .iter()
        .find(|frame| frame["method"] == "notifications/cancelled")
        .unwrap();
    assert_eq!(cancelled["params"]["requestId"], call["id"]);
    assert!(
        std::fs::read_to_string(profile.home().join("slow-stdout.internal.trogonai.md"))
            .unwrap()
            .contains("SLOW_TOOL_FINISHED")
    );
}
