//! Native OAuth completion must retain the authority selected by reload.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/tui_binary.rs"]
mod tui_binary;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use std::os::unix::fs::PermissionsExt;
use terminal_acceptance_tests as terminal_acceptance;
#[path = "../../trogonai-harness-cli/tests/support/fixture_server.rs"]
mod fixture_server;
use fixture_server::FixtureServer;

struct OwnedChild(Child);

impl std::ops::Deref for OwnedChild {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}
impl std::ops::DerefMut for OwnedChild {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn oauth_fixture(home: &Path, gate_metadata: bool) -> FixtureServer {
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-S"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../trogonai-harness-cli/tests/fixtures/mcp_oauth_server.py"))
        .arg(home.join("oauth-wire.internal.trogonai.md"));
    if gate_metadata {
        command.arg("gate-metadata");
    }
    FixtureServer::start(command)
}

fn configure(fixture: &FixtureServer, home: &Path, endpoint: &str) {
    std::fs::write(
        home.join(".trogonai-agent/mcp.json"),
        json!({"mcp":{"api":{
            "type":"http", "url":format!("{}{endpoint}", fixture.base),
            "auth":{"client_id":"fixture-client"}
        }}})
        .to_string(),
    )
    .unwrap();
}

fn capture_launcher(home: &Path) -> String {
    let bin = home.join("bin");
    std::fs::create_dir(&bin).unwrap();
    for launcher in ["open", "xdg-open"] {
        let path = bin.join(launcher);
        std::fs::write(&path, "#!/usr/bin/python3 -I\nimport json,sys,pathlib,urllib.parse\nquery=urllib.parse.parse_qs(urllib.parse.urlsplit(sys.argv[1]).query)\nquery['__url']=sys.argv[1]\npathlib.Path(__file__).parent.parent.joinpath('authorization.internal.trogonai.md').write_text(json.dumps(query))\nwith pathlib.Path(__file__).parent.parent.joinpath('launches.internal.trogonai.md').open('a') as log: log.write(sys.argv[1]+'\\n')\nsys.exit(1 if pathlib.Path(__file__).parent.parent.joinpath('launcher-fails').exists() else 0)\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display())
}

fn await_authorization(home: &Path, pty: &pty_harness::AcceptancePty) -> (Value, Vec<u8>) {
    let mut captured = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(bytes) = std::fs::read(home.join("authorization.internal.trogonai.md"))
            && let Ok(value) = serde_json::from_slice(&bytes)
        {
            captured.extend(pty_harness::read_master_for(&pty.master, Duration::from_millis(200)));
            return (value, captured);
        }
        let output = pty_harness::read_master_for(&pty.master, Duration::from_millis(20));
        captured.extend_from_slice(&output);
        assert!(
            Instant::now() < deadline,
            "OAuth launcher was not reached: {}",
            String::from_utf8_lossy(&output)
        );
    }
}

fn release_callback(authorization: &Value) {
    let uri = authorization["redirect_uri"][0].as_str().unwrap();
    let authority = uri.strip_prefix("http://").unwrap();
    let (address, path) = authority.split_once('/').unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    write!(
        stream,
        "GET /{path}?code=fixture-code&state={} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n",
        authorization["state"][0].as_str().unwrap()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.contains("200"), "callback response: {response}");
}

fn await_completion(pty: &pty_harness::AcceptancePty) -> Vec<u8> {
    let completion = pty_harness::read_master_until(&pty.master, Duration::from_secs(5), |bytes| {
        let text = String::from_utf8_lossy(bytes);
        text.contains("Authenticated MCP server 'api'.") || text.contains("MCP authentication for 'api' failed:")
    });
    let completion_text = String::from_utf8_lossy(&completion);
    assert!(
        completion_text.contains("Authenticated MCP server 'api'.")
            || completion_text.contains("MCP authentication for 'api' failed:"),
        "authentication did not finish: {completion_text}"
    );
    completion
}

fn tools_menu(pty: &pty_harness::AcceptancePty) -> Vec<u8> {
    pty.submit("/mcp list");
    pty.until("[Servers]");
    pty_harness::write_master(&pty.master, b"\x1b[C");
    let output = pty_harness::read_master_until(&pty.master, Duration::from_secs(5), |bytes| {
        let text = String::from_utf8_lossy(bytes);
        text.contains("authority_") || text.contains("No MCP tools available.")
    });
    pty_harness::write_master(&pty.master, b"\x1b");
    pty_harness::read_master_for(&pty.master, Duration::from_millis(200));
    output
}

#[cfg_attr(
    trogonai_ignore_terminal_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set at build time, or the tool components are missing; run mise run harness:file-tool-components"
)]
#[test]
fn delayed_native_authentication_cannot_replace_a_changed_endpoint() {
    const TEST: &str = "delayed_native_authentication_cannot_replace_a_changed_endpoint";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-auth-reload", Some(provider.url()), false);
    let fixture = oauth_fixture(profile.home(), false);
    configure(&fixture, profile.home(), "/old");
    let path = capture_launcher(profile.home());
    let pty = pty_harness::AcceptancePty::start_with_environment(TEST, &profile, &["tui"], &[("PATH", &path)]);
    pty.submit("/mcp auth api --open");
    let (authorization, _) = await_authorization(profile.home(), &pty);
    configure(&fixture, profile.home(), "/new");
    pty.submit("/mcp reload");
    let mut completion = pty.until("MCP reloaded.");
    let before_completion = tools_menu(&pty);
    assert!(
        String::from_utf8_lossy(&before_completion).contains("authority_new"),
        "reload must first publish the replacement catalog: {}",
        String::from_utf8_lossy(&before_completion)
    );
    let redirect = authorization["redirect_uri"][0].as_str().unwrap();
    let address = redirect.strip_prefix("http://").unwrap().split_once('/').unwrap().0;
    assert!(
        TcpStream::connect(address).is_err(),
        "retirement closes the old callback listener before replacement publication"
    );
    if !String::from_utf8_lossy(&completion).contains("MCP authentication for 'api' failed:") {
        completion.extend(await_completion(&pty));
    }
    let completion_text = String::from_utf8_lossy(&completion);
    let output = tools_menu(&pty);
    let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
    let credentials = std::fs::read_to_string(profile.home().join(".trogonai-agent/mcp-credentials/credentials.json"))
        .unwrap_or_default();
    pty.finish();
    assert!(
        !wire
            .lines()
            .any(|line| serde_json::from_str::<Value>(line).unwrap()["method"] == "token"),
        "retiring a pending callback cannot exchange a grant"
    );
    assert!(
        String::from_utf8_lossy(&output).contains("authority_new"),
        "reload must retain the replacement endpoint; terminal={} completion={} wire={}",
        String::from_utf8_lossy(&output),
        completion_text,
        wire
    );
    assert!(
        !completion_text.contains("Authenticated MCP server"),
        "obsolete completion must not report success: {completion_text}"
    );
    assert!(
        !credentials.contains("fixture-old-access"),
        "obsolete credentials must not be saved: {credentials}"
    );
}

#[cfg_attr(
    trogonai_ignore_terminal_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set at build time, or the tool components are missing; run mise run harness:file-tool-components"
)]
#[test]
fn native_authentication_survives_a_different_servers_endpoint_reload() {
    const TEST: &str = "native_authentication_survives_a_different_servers_endpoint_reload";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-kept-auth-reload", Some(provider.url()), false);
    let fixture = oauth_fixture(profile.home(), false);
    let configure = |other: &str| {
        std::fs::write(
            profile.home().join(".trogonai-agent/mcp.json"),
            json!({"mcp":{
                "api":{"type":"http", "url":format!("{}/old", fixture.base), "auth":{"client_id":"fixture-client"}},
                "other":{"type":"http", "url":format!("{}{other}", fixture.base)}
            }})
            .to_string(),
        )
        .unwrap();
    };
    configure("/other-old");
    let path = capture_launcher(profile.home());
    let pty = pty_harness::AcceptancePty::start_with_environment(TEST, &profile, &["tui"], &[("PATH", &path)]);
    pty.submit("/mcp auth api --open");
    let (authorization, _) = await_authorization(profile.home(), &pty);
    configure("/other-new");
    pty.submit("/mcp reload");
    let reload = pty.until("MCP reloaded.");
    assert!(
        !String::from_utf8_lossy(&reload).contains("MCP authentication for 'api' failed:"),
        "an unrelated endpoint change cannot cancel the active callback"
    );
    release_callback(&authorization);
    let completion = await_completion(&pty);
    assert!(String::from_utf8_lossy(&completion).contains("Authenticated MCP server 'api'."));
    let wire: Vec<Value> = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let count = |method: &str, path: &str| {
        wire.iter()
            .filter(|frame| frame["method"] == method && frame["path"] == path)
            .count()
    };
    assert_eq!(
        count("initialize", "/old"),
        1,
        "the authenticating server keeps its concrete original session"
    );
    assert_eq!(count("DELETE", "/old"), 0);
    assert_eq!(count("initialize", "/other-old"), 1);
    assert_eq!(count("DELETE", "/other-old"), 1);
    assert_eq!(count("initialize", "/other-new"), 1);
    assert_eq!(wire.iter().filter(|frame| frame["method"] == "token").count(), 1);
    pty.finish();
    assert!(provider.requests().is_empty());
}

#[cfg_attr(
    trogonai_ignore_terminal_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set at build time, or the tool components are missing; run mise run harness:file-tool-components"
)]
#[test]
fn native_exit_closes_the_concrete_session_owned_by_a_pending_sign_in() {
    const TEST: &str = "native_exit_closes_the_concrete_session_owned_by_a_pending_sign_in";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-exit-pending-auth", Some(provider.url()), false);
    let fixture = oauth_fixture(profile.home(), false);
    configure(&fixture, profile.home(), "/old");
    let path = capture_launcher(profile.home());
    let pty = pty_harness::AcceptancePty::start_with_environment(TEST, &profile, &["tui"], &[("PATH", &path)]);
    pty.submit("/mcp auth api --open");
    let _ = await_authorization(profile.home(), &pty);
    pty.finish();
    let wire: Vec<Value> = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        wire.iter()
            .filter(|frame| frame["method"] == "DELETE" && frame["path"] == "/old")
            .count(),
        1,
        "exit must await the actual session owner, not just disconnect its placeholder"
    );
    assert!(!wire.iter().any(|frame| frame["method"] == "token"));
}

#[cfg_attr(
    trogonai_ignore_terminal_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set at build time, or the tool components are missing; run mise run harness:file-tool-components"
)]
#[test]
fn native_authentication_without_reload_keeps_its_completion() {
    const TEST: &str = "native_authentication_without_reload_keeps_its_completion";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-auth-current", Some(provider.url()), false);
    let fixture = oauth_fixture(profile.home(), false);
    configure(&fixture, profile.home(), "/old");
    let path = capture_launcher(profile.home());
    let pty = pty_harness::AcceptancePty::start_with_environment(TEST, &profile, &["tui"], &[("PATH", &path)]);
    pty.submit("/mcp auth api");
    let consent = pty.until("confirm opening your browser");
    assert!(!profile.home().join("authorization.internal.trogonai.md").exists());
    pty.submit("/mcp auth api --open");
    let (authorization, initial) = await_authorization(profile.home(), &pty);
    let initial_text = String::from_utf8_lossy(&initial);
    let target = authorization["__url"].as_str().unwrap();
    assert!(initial_text.contains("Open the sign-in page"), "{initial_text}");
    assert!(
        initial_text.contains(&format!("\x1b]8;;{target}\x1b\\")),
        "{initial_text}"
    );
    let mut grid = trogonai_harness_terminal::engine::Grid::new(80, 24).unwrap();
    for bytes in [&pty.startup[..], &consent[..], &initial[..]] {
        grid.feed(bytes).unwrap();
    }
    let mut visible = String::new();
    let mut linked = String::new();
    for row in 1..=24 {
        for col in 1..=80 {
            let cell = grid.cell_at(row, col).unwrap();
            visible.push(cell.codepoint);
            if cell.style.hyperlink_id != 0 && grid.hyperlink_url(cell.style.hyperlink_id) == Some(target.as_bytes()) {
                assert!(cell.style.flags.underline);
                linked.push(cell.codepoint);
            }
        }
        visible.push('\n');
    }
    assert!(visible.contains("Open the sign-in page"), "{visible}");
    assert!(
        !visible.contains("/authorize?"),
        "raw targets must stay out of visible cells: {visible}"
    );
    assert_eq!(linked, "Open the sign-in page");
    pty.submit("/mcp auth api --open");
    let repeated = pty_harness::read_master_for(&pty.master, Duration::from_millis(300));
    for frame in [&initial[..], &repeated[..]] {
        let frame = String::from_utf8_lossy(frame);
        for open in frame.split("\x1b]8;;").skip(1) {
            let candidate = open.split("\x1b\\").next().unwrap();
            if candidate.contains("/authorize?") {
                assert_eq!(candidate, target);
            }
        }
    }
    let launches = std::fs::read_to_string(profile.home().join("launches.internal.trogonai.md")).unwrap();
    assert_eq!(launches.lines().count(), 1);
    release_callback(&authorization);
    let completion = await_completion(&pty);
    pty.finish();
    assert!(String::from_utf8_lossy(&completion).contains("Authenticated MCP server 'api'."));
    let credentials =
        std::fs::read_to_string(profile.home().join(".trogonai-agent/mcp-credentials/credentials.json")).unwrap();
    assert!(credentials.contains("fixture-old-access"));
    let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
    assert_eq!(wire.lines().filter(|line| line.contains("\"token\"")).count(), 1);
}

#[cfg_attr(
    trogonai_ignore_terminal_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set at build time, or the tool components are missing; run mise run harness:file-tool-components"
)]
#[test]
fn native_authentication_preserves_the_manual_link_when_the_browser_fails() {
    const TEST: &str = "native_authentication_preserves_the_manual_link_when_the_browser_fails";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-auth-browser-fails", Some(provider.url()), false);
    let fixture = oauth_fixture(profile.home(), false);
    configure(&fixture, profile.home(), "/old");
    let path = capture_launcher(profile.home());
    std::fs::write(profile.home().join("launcher-fails"), "").unwrap();
    let pty = pty_harness::AcceptancePty::start_with_environment(TEST, &profile, &["tui"], &[("PATH", &path)]);
    pty.submit("/mcp auth api --open");
    let (authorization, mut output) = await_authorization(profile.home(), &pty);
    output.extend(pty_harness::read_master_for(&pty.master, Duration::from_millis(200)));
    let text = String::from_utf8_lossy(&output);
    assert!(text.contains("Open the sign-in page"), "{text}");
    assert!(text.contains(authorization["__url"].as_str().unwrap()), "{text}");
    assert!(text.contains("MCP authentication for 'api' failed:"), "{text}");
    let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
    assert!(!wire.contains("\"token\""));
    pty.finish();
}

#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn fresh_process_mcp_auth_probes_the_resource_and_skips_non_json_issuer_metadata() {
    headless_auth(false, false, false);
}

#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn headless_auth_open_launches_the_printed_url_once() {
    headless_auth(true, false, false);
}

#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn headless_auth_environment_suppresses_explicit_open() {
    headless_auth(true, true, false);
}

#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn headless_auth_error_callback_fails_without_exchanging_a_token() {
    headless_auth(false, false, true);
}

fn headless_auth(open: bool, suppress: bool, denied: bool) {
    let profile = terminal_acceptance::Profile::new("fresh-mcp-auth", None, false);
    let fixture = oauth_fixture(profile.home(), false);
    configure(&fixture, profile.home(), "/probe");
    let path = capture_launcher(profile.home());
    let stdout = profile.home().join("auth-stdout.internal.trogonai.md");
    let stderr = profile.home().join("auth-stderr.internal.trogonai.md");
    let mut command = Command::new(tui_binary::path());
    command.args(["mcp", "auth", "api"]);
    if open {
        command.arg("--open");
    }
    command.env_clear();
    if suppress {
        command.env("TROGONAI_AGENT_NO_OPEN_BROWSER", "1");
    }
    let mut child = OwnedChild(
        command
            .env("HOME", profile.home())
            .env("PATH", path)
            .env("SHELL", "/bin/bash")
            .env("TERM", "xterm-256color")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .current_dir(profile.workspace())
            .stdin(Stdio::null())
            .stdout(Stdio::from(std::fs::File::create(&stdout).unwrap()))
            .stderr(Stdio::from(std::fs::File::create(&stderr).unwrap()))
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut callback_sent = false;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        let output = std::fs::read_to_string(&stdout).unwrap();
        if !callback_sent && let Some(url) = output.lines().find(|line| line.starts_with("http://127.0.0.1:")) {
            let query = url.split_once('?').unwrap().1;
            let mut parsed = serde_json::Map::new();
            for pair in query.split('&') {
                let (key, value) = pair.split_once('=').unwrap();
                let value = percent_decode(value);
                parsed.insert(key.to_owned(), json!([value]));
            }
            let parsed = Value::Object(parsed);
            if open && !suppress {
                let deadline = Instant::now() + Duration::from_secs(5);
                let launches = loop {
                    if let Ok(launches) = std::fs::read_to_string(profile.home().join("launches.internal.trogonai.md"))
                        && !launches.is_empty()
                    {
                        break launches;
                    }
                    assert!(Instant::now() < deadline, "explicit launcher not reached");
                    std::thread::sleep(Duration::from_millis(10));
                };
                assert_eq!(launches.lines().collect::<Vec<_>>(), vec![url]);
            }
            if denied {
                let uri = parsed["redirect_uri"][0].as_str().unwrap();
                let authority = uri.strip_prefix("http://").unwrap();
                let (address, path) = authority.split_once('/').unwrap();
                let mut stream = TcpStream::connect(address).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                write!(
                    stream,
                    "GET /{path}?error=access_denied&state={} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n",
                    parsed["state"][0].as_str().unwrap()
                )
                .unwrap();
                let mut response = String::new();
                stream.read_to_string(&mut response).unwrap();
                assert!(!response.is_empty());
            } else {
                release_callback(&parsed);
            }
            callback_sent = true;
        }
        if !open || suppress {
            assert!(
                !profile.home().join("authorization.internal.trogonai.md").exists(),
                "manual auth launched a browser"
            );
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("fresh auth timed out: {}", std::fs::read_to_string(&stderr).unwrap());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let output = std::fs::read_to_string(&stdout).unwrap();
    let errors = std::fs::read_to_string(&stderr).unwrap();
    assert!(
        callback_sent,
        "authorization URL must be observed and its callback sent before accepting an auth outcome"
    );
    for secret in ["fixture-old-access", "fixture-old-refresh", "fixture-code"] {
        assert!(!output.contains(secret) && !errors.contains(secret));
    }
    assert_eq!(status.success(), !denied, "stdout={output} stderr={errors}");
    if denied {
        assert!(
            errors.ends_with("trogonai-agent mcp auth failed: McpAuthorizationFailed.\n"),
            "{errors}"
        );
        let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
        assert!(
            !wire
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .any(|frame| frame["method"] == "token")
        );
        return;
    }
    assert!(
        status.success(),
        "stdout={} stderr={}",
        std::fs::read_to_string(&stdout).unwrap(),
        std::fs::read_to_string(&stderr).unwrap()
    );
    assert!(
        std::fs::read_to_string(&stdout)
            .unwrap()
            .contains("Authenticated MCP server 'api'.")
    );
    let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
    let frames: Vec<Value> = wire.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let probe = frames
        .iter()
        .position(|frame| frame["path"] == "/probe" && frame["authorization"].is_null())
        .expect("fresh resource probe");
    let metadata = frames
        .iter()
        .position(|frame| frame["path"] == "/.well-known/oauth-protected-resource/probe")
        .expect("challenge metadata");
    let non_json = frames
        .iter()
        .position(|frame| frame["path"] == "/.well-known/oauth-authorization-server/issuer")
        .expect("first guessed issuer candidate");
    let fallback = frames
        .iter()
        .position(|frame| frame["path"] == "/.well-known/openid-configuration/issuer")
        .expect("valid fallback issuer candidate");
    assert!(probe < metadata && metadata < non_json && non_json < fallback, "{wire}");
    assert_eq!(frames.iter().filter(|frame| frame["method"] == "token").count(), 1);
}

fn menu_visible_text(frames: &[u8]) -> String {
    let mut grid = trogonai_harness_terminal::engine::Grid::new(80, 24).unwrap();
    grid.feed(frames).unwrap();
    (1..=24)
        .map(|row| {
            (1..=80)
                .map(|col| grid.cell_at(row, col).unwrap().codepoint)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn menu_until_visible(pty: &pty_harness::AcceptancePty, frames: &mut Vec<u8>, needle: &str) {
    let bytes = pty_harness::read_master_until(&pty.master, Duration::from_secs(5), |bytes| {
        let mut candidate = frames.clone();
        candidate.extend_from_slice(bytes);
        menu_visible_text(&candidate).contains(needle)
    });
    frames.extend(bytes);
    let visible = menu_visible_text(frames);
    assert!(visible.contains(needle), "menu did not show {needle:?}: {visible}");
}

fn menu_link_label(frames: &[u8], target: &str) -> String {
    let mut grid = trogonai_harness_terminal::engine::Grid::new(80, 24).unwrap();
    grid.feed(frames).unwrap();
    let heading = (1..=24).rev().find(|row| {
        (1..=80)
            .map(|col| grid.cell_at(*row, col).unwrap().codepoint)
            .collect::<String>()
            .contains("[Servers]")
    });
    let Some(heading) = heading else {
        return String::new();
    };
    let mut label = String::new();
    for row in heading + 1..=24 {
        for col in 1..=80 {
            let cell = grid.cell_at(row, col).unwrap();
            if cell.style.hyperlink_id != 0 && grid.hyperlink_url(cell.style.hyperlink_id) == Some(target.as_bytes()) {
                assert!(cell.style.flags.underline);
                label.push(cell.codepoint);
            }
        }
    }
    label
}

fn finish_menu(pty: pty_harness::AcceptancePty, frames: &mut Vec<u8>) {
    pty_harness::send_ctrl_c(&pty.master);
    let closed = pty_harness::read_master_until(&pty.master, Duration::from_secs(5), |bytes| {
        let mut candidate = frames.clone();
        candidate.extend_from_slice(bytes);
        !menu_visible_text(&candidate).contains("[Servers]")
    });
    frames.extend(closed);
    assert!(
        !menu_visible_text(frames).contains("[Servers]"),
        "menu must close before the shutdown gesture: {}",
        menu_visible_text(frames)
    );
    pty.finish();
}

fn menu_sign_in_roundtrip(test: &str, opener_fails: bool) {
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-menu-sign-in", Some(provider.url()), false);
    let fixture = oauth_fixture(profile.home(), true);
    configure(&fixture, profile.home(), "/probe");
    let path = capture_launcher(profile.home());
    if opener_fails {
        std::fs::write(profile.home().join("launcher-fails"), b"yes").unwrap();
    }
    let pty = pty_harness::AcceptancePty::start_with_watchdog(
        test,
        &profile,
        &["tui"],
        &[("PATH", &path)],
        Duration::from_secs(45),
    );
    let mut frames = pty.startup.clone();
    pty.submit("/mcp list");
    frames.extend(pty.until("[Servers]"));
    pty_harness::write_master(&pty.master, b"\r");
    frames.extend(pty.until("Log in"));
    pty_harness::write_master(&pty.master, b"\r");
    frames.extend(pty.until("Open your browser"));
    assert!(!profile.home().join("authorization.internal.trogonai.md").exists());
    pty_harness::write_master(&pty.master, b"\r");
    menu_until_visible(&pty, &mut frames, "Signing in");
    for _ in 0..2 {
        pty_harness::write_master(&pty.master, b"\r");
        frames.extend(pty_harness::read_master_for(&pty.master, Duration::from_millis(50)));
    }
    assert!(
        !profile.home().join("authorization.internal.trogonai.md").exists(),
        "metadata gate must precede browser launch"
    );
    let address = fixture.base.strip_prefix("http://").unwrap();
    let mut release = TcpStream::connect(address).unwrap();
    release.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    write!(
        release,
        "GET /fixture/release-metadata HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    release.read_to_string(&mut answer).unwrap();
    assert!(answer.contains("200"), "{answer}");
    let (authorization, ready) = await_authorization(profile.home(), &pty);
    frames.extend(ready);
    let target = authorization["__url"].as_str().unwrap();
    if opener_fails {
        menu_until_visible(&pty, &mut frames, "no browser could be opened");
        assert!(
            !menu_visible_text(&frames).contains("Signing in"),
            "failed completion clears the pending state"
        );
        let mut grid = trogonai_harness_terminal::engine::Grid::new(80, 24).unwrap();
        grid.feed(&frames).unwrap();
        let mut recovery = String::new();
        for row in 1..=24 {
            for col in 1..=80 {
                let cell = grid.cell_at(row, col).unwrap();
                if cell.style.hyperlink_id != 0
                    && grid.hyperlink_url(cell.style.hyperlink_id) == Some(target.as_bytes())
                {
                    assert!(cell.style.flags.underline);
                    recovery.push(cell.codepoint);
                }
            }
        }
        assert_eq!(
            recovery, "Open the sign-in page",
            "failure retains exactly one transcript action"
        );
        let launches = std::fs::read_to_string(profile.home().join("launches.internal.trogonai.md")).unwrap();
        assert_eq!(launches.lines().count(), 1);
        let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
        assert_eq!(wire.lines().filter(|line| line.contains("\"token\"")).count(), 0);
        finish_menu(pty, &mut frames);
        return;
    }
    let menu_ready = pty_harness::read_master_until(&pty.master, Duration::from_secs(5), |bytes| {
        let mut candidate = frames.clone();
        candidate.extend_from_slice(bytes);
        menu_link_label(&candidate, target) == "Open the sign-in page"
    });
    frames.extend(menu_ready);
    assert_eq!(
        menu_link_label(&frames, target),
        "Open the sign-in page",
        "link must be on selected menu, not only in transcript: {}",
        menu_visible_text(&frames)
    );
    pty_harness::write_master(&pty.master, b"\r\r");
    frames.extend(pty_harness::read_master_for(&pty.master, Duration::from_millis(100)));
    let launches = std::fs::read_to_string(profile.home().join("launches.internal.trogonai.md")).unwrap();
    assert_eq!(launches.lines().count(), 1);
    let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
    assert_eq!(wire.lines().filter(|line| line.contains("\"token\"")).count(), 0);
    release_callback(&authorization);
    frames.extend(await_completion(&pty));
    frames.extend(pty_harness::read_master_for(&pty.master, Duration::from_millis(200)));
    let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
    assert_eq!(wire.lines().filter(|line| line.contains("\"token\"")).count(), 1);
    let visible = menu_visible_text(&frames);
    assert!(
        !visible.contains("Signing in"),
        "completion clears waiting state: {visible}"
    );
    finish_menu(pty, &mut frames);
}

#[cfg_attr(
    trogonai_ignore_terminal_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set at build time, or the tool components are missing; run mise run harness:file-tool-components"
)]
#[test]
fn native_menu_sign_in_retains_its_link_and_one_attempt_through_completion() {
    const TEST: &str = "native_menu_sign_in_retains_its_link_and_one_attempt_through_completion";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    menu_sign_in_roundtrip(TEST, false);
}

#[cfg_attr(
    trogonai_ignore_terminal_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set at build time, or the tool components are missing; run mise run harness:file-tool-components"
)]
#[test]
fn native_menu_sign_in_keeps_manual_recovery_after_opener_failure() {
    const TEST: &str = "native_menu_sign_in_keeps_manual_recovery_after_opener_failure";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    menu_sign_in_roundtrip(TEST, true);
}

#[cfg_attr(
    trogonai_ignore_terminal_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set at build time, or the tool components are missing; run mise run harness:file-tool-components"
)]
#[test]
fn adding_a_native_http_server_starts_one_owned_sign_in_when_challenged() {
    const TEST: &str = "adding_a_native_http_server_starts_one_owned_sign_in_when_challenged";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-add-sign-in", Some(provider.url()), false);
    let fixture = oauth_fixture(profile.home(), false);
    let path = capture_launcher(profile.home());
    let pty = pty_harness::AcceptancePty::start_with_environment(
        TEST,
        &profile,
        &["tui"],
        &[("PATH", &path), ("DISPLAY", "fixture-display")],
    );
    pty.submit(&format!("/mcp add --transport http api {}/probe", fixture.base));
    let (authorization, _) = await_authorization(profile.home(), &pty);
    release_callback(&authorization);
    let completion = await_completion(&pty);
    assert!(String::from_utf8_lossy(&completion).contains("Authenticated MCP server 'api'."));
    let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
    assert_eq!(
        wire.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|event| event["method"] == "token")
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(profile.home().join("launches.internal.trogonai.md"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    pty.finish();
}

#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
#[test]
fn top_level_http_add_completes_one_owned_oauth_exchange() {
    let profile = terminal_acceptance::Profile::new("mcp-cli-add-sign-in", None, false);
    let fixture = oauth_fixture(profile.home(), false);
    let path = capture_launcher(profile.home());
    let mut child = Command::new(tui_binary::path())
        .args([
            "mcp",
            "add",
            "--transport",
            "http",
            "api",
            &format!("{}/probe", fixture.base),
        ])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", path)
        .env("DISPLAY", "fixture-display")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let authorization = loop {
        if let Ok(bytes) = std::fs::read(profile.home().join("authorization.internal.trogonai.md"))
            && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
        {
            break value;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("automatic top-level add did not request OAuth");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    release_callback(&authorization);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Authenticated MCP server 'api'."));
    let wire = std::fs::read_to_string(profile.home().join("oauth-wire.internal.trogonai.md")).unwrap();
    assert_eq!(
        wire.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|event| event["method"] == "token")
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(profile.home().join("launches.internal.trogonai.md"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

fn percent_decode(value: &str) -> String {
    String::from_utf8(trogonai_harness_mcp::uri::percent_decode(&value.replace('+', " "))).unwrap()
}
