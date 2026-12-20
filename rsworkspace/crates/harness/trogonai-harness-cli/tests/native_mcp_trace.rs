//! Command tracing must reach actual MCP operations under the requested scope.
#![allow(clippy::unwrap_used)]

use std::process::Command;

use serde_json::json;

use terminal_acceptance_tests::private_modes;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/pty_harness.rs"]
mod pty_harness_tests;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

#[test]
fn configured_mcp_trace_records_an_actual_connection_failure() {
    check_trace(Some("mcp"), true, None);
}

#[test]
fn another_trace_scope_does_not_record_mcp_events() {
    check_trace(Some("terminal"), false, None);
}

#[test]
fn an_unconfigured_trace_does_not_create_a_log() {
    check_trace(None, false, None);
}

#[test]
fn protocol_refusals_keep_the_event_without_persisting_echoed_credentials() {
    for refusal in [Refusal::Modern, Refusal::Legacy] {
        for scope in [Some("mcp"), Some("terminal"), None] {
            check_trace(scope, scope == Some("mcp"), Some(refusal));
        }
    }
}

#[derive(Clone, Copy)]
enum Refusal {
    Modern,
    Legacy,
}

fn check_trace(scope: Option<&str>, expect_event: bool, refusal: Option<Refusal>) {
    let profile = terminal_acceptance_tests::Profile::new("mcp-command-trace", None, false);
    let log = profile.home().join("mcp-trace.internal.trogonai.md");
    let server = if let Some(refusal) = refusal {
        let protocol = match refusal {
            Refusal::Modern => "modern",
            Refusal::Legacy => "legacy",
        };
        json!({"command":"python3", "args":["-I", "-S", fixture::path("mcp_trace_refusal.py").to_str().unwrap()], "restart_limit":0,
            "env":{"SERVICE_PASSWORD":"fixture-sensitive-value", "TROGONAI_AGENT_TRACE_REFUSAL_PROTOCOL":protocol,
                "TROGONAI_AGENT_TRACE_FIXTURE_REQUESTS":profile.home().join("trace-requests.internal.trogonai.md")}})
    } else {
        json!({"command":"/bin/sh", "args":["-c", "printf 'SERVICE_PASSWORD=%s\\n' \"$SERVICE_PASSWORD\" >&2; exit 1"], "restart_limit":0,
            "env":{"SERVICE_PASSWORD":"fixture-sensitive-value"}})
    };
    private_modes::write_private(
        profile.home().join(".trogonai-agent/mcp.json"),
        json!({"mcp":{"trace-fixture":server}}).to_string(),
    )
    .unwrap();
    let mut command = Command::new(agent_binary::path());
    command
        .args(["mcp", "list", "--connect"])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace());
    if let Some(scope) = scope {
        command
            .env("TROGONAI_AGENT_TRACE_LOG", &log)
            .env("TROGONAI_AGENT_TRACE_SCOPES", scope);
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !text.contains("fixture-sensitive-value"),
        "trace exposed a credential value"
    );
    assert_eq!(
        text.contains("connection failed for server trace-fixture"),
        expect_event,
        "{text}"
    );
    if let Some(refusal) = refusal {
        let requests = std::fs::read_to_string(profile.home().join("trace-requests.internal.trogonai.md")).unwrap();
        assert_eq!(requests.lines().next(), Some("server/discover"));
        assert_eq!(
            requests.lines().any(|method| method == "initialize"),
            matches!(refusal, Refusal::Legacy),
            "{requests}"
        );
        if expect_event {
            let category = match refusal {
                Refusal::Modern => "MCP protocol error -32021",
                Refusal::Legacy => "the server refused legacy initialization",
            };
            assert!(text.contains(category), "{text}");
        }
    }
    if scope.is_none() {
        assert!(!log.exists());
    }
}
