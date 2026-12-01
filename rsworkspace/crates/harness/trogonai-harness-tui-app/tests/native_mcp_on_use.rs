//! External MCP edits are adopted at an idle native use boundary.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance::Reply;
use terminal_acceptance_tests as terminal_acceptance;

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn opening_the_mcp_menu_adopts_external_profile_changes() {
    const TEST: &str = "opening_the_mcp_menu_adopts_external_profile_changes";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-on-use", Some(provider.url()), false);
    let mut fixture = Command::new("/usr/bin/python3")
        .args(["-I", "-S"])
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../trogonai-harness-cli/tests/fixtures/mcp_oauth_server.py"),
        )
        .arg(profile.home().join("oauth-wire.internal.trogonai.md"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut base = String::new();
    BufReader::new(fixture.stdout.take().unwrap())
        .read_line(&mut base)
        .unwrap();
    let pty = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    std::fs::write(
        profile.home().join(".trogonai-agent/mcp.json"),
        serde_json::json!({"mcp":{"outside-profile":{"type":"http", "url":format!("{}/old", base.trim())}}})
            .to_string(),
    )
    .unwrap();
    pty.submit("/mcp");
    let output = pty.until("outside-profile");
    pty_harness::write_master(&pty.master, b"\x1b");
    pty.finish();
    let _ = fixture.kill();
    let _ = fixture.wait();
    assert!(String::from_utf8_lossy(&output).contains("outside-profile"));
}

#[test]
fn no_login_add_saves_without_contacting_the_endpoint() {
    let profile = terminal_acceptance::Profile::new("mcp-add-no-login", None, false);
    let endpoint = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    endpoint.set_nonblocking(true).unwrap();
    let url = format!("http://{}/mcp", endpoint.local_addr().unwrap());
    let output = Command::new(env!("CARGO_BIN_EXE_trogonai-tui"))
        .args(["mcp", "add", "--no-login", "--transport", "http", "outside", &url])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(profile.home().join(".trogonai-agent/mcp.json")).unwrap()).unwrap();
    assert_eq!(saved["mcp"]["outside"]["url"], url);
    assert_eq!(saved["mcp"]["outside"]["type"], "http");
    assert!(matches!(endpoint.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
}

fn headless_add(endpoint: &str) -> (String, Vec<serde_json::Value>) {
    let profile = terminal_acceptance::Profile::new("mcp-add-headless", None, false);
    let mut fixture = Command::new("/usr/bin/python3")
        .args(["-I", "-S"])
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../trogonai-harness-cli/tests/fixtures/mcp_oauth_server.py"),
        )
        .arg(profile.home().join("oauth-wire.internal.trogonai.md"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut base = String::new();
    BufReader::new(fixture.stdout.take().unwrap())
        .read_line(&mut base)
        .unwrap();
    let url = format!("{}{endpoint}", base.trim());
    let output = Command::new(env!("CARGO_BIN_EXE_trogonai-tui"))
        .args(["mcp", "add", "--global", "outside", &url])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("TROGONAI_AGENT_NO_OPEN_BROWSER", "1")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .output()
        .unwrap();
    let _ = fixture.kill();
    let _ = fixture.wait();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(profile.home().join(".trogonai-agent/mcp.json")).unwrap()).unwrap();
    assert_eq!(saved["mcp"]["outside"]["url"], url);
    let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
    (
        String::from_utf8(output.stdout).unwrap(),
        wire.lines().map(|line| serde_json::from_str(line).unwrap()).collect(),
    )
}

#[test]
fn headless_http_add_probes_and_preserves_manual_sign_in_without_a_grant() {
    let (output, wire) = headless_add("/probe");
    assert!(output.contains("trogonai-agent mcp auth outside"), "{output}");
    assert!(wire.iter().any(|event| event["path"] == "/probe"));
    assert!(
        !wire
            .iter()
            .any(|event| event["method"] == "token" || event["path"] == "/register")
    );
}

#[test]
fn auth_free_http_add_probes_without_requesting_sign_in() {
    let (output, wire) = headless_add("/old");
    assert!(!output.contains("trogonai-agent mcp auth"), "{output}");
    assert!(wire.iter().any(|event| event["method"] == "tools/list"));
    assert!(
        !wire
            .iter()
            .any(|event| event["method"] == "token" || event["path"] == "/register")
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn an_idle_prompt_adopts_external_servers_before_provider_submission() {
    const TEST: &str = "an_idle_prompt_adopts_external_servers_before_provider_submission";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![terminal_acceptance::Reply::Text("TROGONAI_ON_USE_READY")]);
    let profile = terminal_acceptance::Profile::new("mcp-on-use-prompt", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut fixture = Command::new("/usr/bin/python3")
        .args(["-I", "-S"])
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../trogonai-harness-cli/tests/fixtures/mcp_oauth_server.py"),
        )
        .arg(profile.home().join("oauth-wire.internal.trogonai.md"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut base = String::new();
    BufReader::new(fixture.stdout.take().unwrap())
        .read_line(&mut base)
        .unwrap();
    let pty = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    std::fs::write(
        profile.home().join(".trogonai-agent/mcp.json"),
        serde_json::json!({"mcp":{"outside-prompt":{"type":"http", "url":format!("{}/old", base.trim())}}}).to_string(),
    )
    .unwrap();
    pty.submit("Check the externally configured MCP server");
    pty.until("TROGONAI_ON_USE_READY");
    let request = provider.request(0).to_string();
    pty.finish();
    let _ = fixture.kill();
    let _ = fixture.wait();
    assert!(
        request.contains("outside-prompt"),
        "provider request must see the externally added server: {request}"
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn a_failed_external_workspace_read_retains_the_loaded_roster() {
    const TEST: &str = "a_failed_external_workspace_read_retains_the_loaded_roster";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        terminal_acceptance::Reply::Text("TROGONAI_CONFIG_SEEDED"),
        terminal_acceptance::Reply::Text("TROGONAI_BAD_CONFIG_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new("mcp-on-use-workspace", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let config = profile.workspace().join(".mcp.json");
    std::fs::write(
        &config,
        serde_json::json!({"mcpServers":{"held-workspace":{"type":"http", "url":"http://127.0.0.1:9/mcp"}}})
            .to_string(),
    )
    .unwrap();
    let trace = profile.home().join("mcp-trace.internal.trogonai.md");
    let pty = pty_harness::AcceptancePty::start_with_environment(
        TEST,
        &profile,
        &["tui"],
        &[
            ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().unwrap()),
            ("TROGONAI_AGENT_TRACE_SCOPES", "mcp"),
        ],
    );
    pty.submit("Inspect the initial configuration.");
    pty.until("TROGONAI_CONFIG_SEEDED");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while profile.committed_turn_count() != 1 {
        assert!(std::time::Instant::now() < deadline, "seed turn was not committed");
        pty_harness::read_master_for(&pty.master, std::time::Duration::from_millis(20));
    }
    std::fs::write(&config, "[").unwrap();
    pty.submit("Use the current configuration after the invalid edit.");
    let output = pty.until("TROGONAI_BAD_CONFIG_DONE");
    let request = provider.request(1).to_string();
    pty.finish();
    assert!(
        request.contains("held-workspace"),
        "failed configuration read discarded loaded authority: {request}"
    );
    assert!(
        String::from_utf8_lossy(&output).contains("Could not reload MCP configuration"),
        "missing reload warning: {}",
        String::from_utf8_lossy(&output)
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn busy_and_queued_prompts_keep_the_roster_until_the_next_idle_prompt() {
    const TEST: &str = "busy_and_queued_prompts_keep_the_roster_until_the_next_idle_prompt";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::HeldText("TROGONAI_MCP_BUSY"),
        Reply::Text("TROGONAI_MCP_QUEUED"),
        Reply::Text("TROGONAI_MCP_IDLE"),
    ]);
    let profile = terminal_acceptance::Profile::new("mcp-on-use-busy", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let trace = profile.home().join("input-trace.internal.trogonai.md");
    let mut fixture = Command::new("/usr/bin/python3")
        .args(["-I", "-S"])
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../trogonai-harness-cli/tests/fixtures/mcp_oauth_server.py"),
        )
        .arg(profile.home().join("oauth-wire.internal.trogonai.md"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut base = String::new();
    BufReader::new(fixture.stdout.take().unwrap())
        .read_line(&mut base)
        .unwrap();
    let config = profile.home().join(".trogonai-agent/mcp.json");
    std::fs::write(
        &config,
        serde_json::json!({"mcp":{"busy-roster":{"type":"http", "url":format!("{}/old", base.trim())}}}).to_string(),
    )
    .unwrap();
    let pty = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["tui"],
        &[
            ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().unwrap()),
            ("TROGONAI_AGENT_TRACE_SCOPES", "input,worker,mcp"),
        ],
        std::time::Duration::from_secs(30),
    );
    pty.submit("Hold the first turn open.");
    pty.until("TROGONAI_MCP_BUSY");
    std::fs::write(&config, "{}").unwrap();
    const QUEUED: &str = "Queue this turn while the first is held.";
    pty.submit(QUEUED);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !std::fs::read_to_string(&trace)
        .unwrap_or_default()
        .contains(&format!("queued prompt bytes={}", QUEUED.len()))
    {
        assert!(std::time::Instant::now() < deadline, "queued turn was not admitted");
        pty_harness::read_master_for(&pty.master, std::time::Duration::from_millis(20));
    }
    assert_eq!(provider.request_count(), 1);
    provider.finish_held_request(1);
    pty.until("TROGONAI_MCP_QUEUED");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while profile.committed_turn_count() < 2
        || !std::fs::read_to_string(&trace)
            .unwrap_or_default()
            .contains("finish processing queued=0")
    {
        assert!(std::time::Instant::now() < deadline, "queued turn was not committed");
        pty_harness::read_master_for(&pty.master, std::time::Duration::from_millis(20));
    }
    pty.submit("Use the current idle roster.");
    pty.until("TROGONAI_MCP_IDLE");
    let requests = provider.requests();
    let system = |request: &serde_json::Value| {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "system")
            .map(serde_json::Value::to_string)
            .collect::<String>()
    };
    assert!(system(&requests[0]).contains("busy-roster"));
    assert!(system(&requests[1]).contains("busy-roster"));
    assert_eq!(
        system(&requests[0]),
        system(&requests[2]),
        "the frozen system prefix remains cacheable"
    );
    let current = requests[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .filter_map(|message| message["content"].as_str())
        .find(|content| content.contains("<context-note kind=\"runtime-context\">"))
        .expect("the idle turn carries an admitted runtime context update");
    assert!(
        current.contains("<mcp_servers>\n  <none />\n</mcp_servers>"),
        "{current}"
    );
    assert!(current.contains("busy-roster: removed"), "{current}");
    pty.finish();
    let _ = fixture.kill();
    let _ = fixture.wait();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn an_external_required_server_failure_refuses_the_next_provider_request() {
    const TEST: &str = "an_external_required_server_failure_refuses_the_next_provider_request";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![terminal_acceptance::Reply::Text("MUST_NOT_RUN")]);
    let profile = terminal_acceptance::Profile::new("mcp-on-use-required", Some(provider.url()), false);
    let pty = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    std::fs::write(
        profile.home().join(".trogonai-agent/mcp.json"),
        serde_json::json!({"mcp":{"wire":{"command":"/bin/sh", "args":["-c", "exit 1"], "required":true}}}).to_string(),
    )
    .unwrap();
    pty.submit("This turn must obey the required server failure.");
    pty.until("required MCP");
    assert_eq!(provider.request_count(), 0);
    pty.finish();
}
