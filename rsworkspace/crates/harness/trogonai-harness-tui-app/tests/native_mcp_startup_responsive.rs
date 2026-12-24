//! Startup must retain terminal ownership while external MCP work is held.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use std::os::unix::fs::PermissionsExt;
use terminal_acceptance_tests as terminal_acceptance;

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_required_startup_failure_remains_fatal() {
    const TEST: &str = "native_required_startup_failure_remains_fatal";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new(TEST, Some(provider.url()), false);
    std::fs::write(
        profile.home().join(".trogonai-agent/mcp.json"),
        serde_json::json!({"mcp":{"wire":{
            "command":"/bin/sh", "args":["-c","exit 1"], "required":true
        }}})
        .to_string(),
    )
    .unwrap();
    let trogonai_harness_host_native::pty::Pty { master, slave } =
        trogonai_harness_host_native::pty::open_pty().unwrap();
    let mut shepherd = pty_harness::spawn_shepherd_with_environment(
        TEST,
        profile.home(),
        slave,
        Some(&["tui"]),
        &[],
        pty_harness::SCENARIO_WATCHDOG,
    );
    let output = pty_harness::read_master_until(&master, pty_harness::HANG_GUARD, |bytes| {
        pty_harness::contains(bytes, b"required MCP server failed before publication: wire")
    });
    // The expected error is the assertion target. Keep the shepherd watchdog
    // out of the subsequent drain so a watchdog kill cannot masquerade as a
    // clean startup failure.
    shepherd.hold_watchdog(pty_harness::HANG_GUARD);
    let status = shepherd
        .wait_for_exit_while_draining(&master, pty_harness::HANG_GUARD)
        .expect("required failure must end startup");
    assert!(!status.success());
    let stderr = shepherd.stderr_buffer.lock().unwrap();
    assert!(
        pty_harness::contains(&output, b"required MCP server failed before publication: wire")
            || stderr.contains("required MCP server failed before publication: wire"),
        "terminal={} stderr={stderr}",
        String::from_utf8_lossy(&output)
    );
    assert_eq!(provider.request_count(), 0);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_optional_startup_failure_keeps_the_menu_usable() {
    const TEST: &str = "native_optional_startup_failure_keeps_the_menu_usable";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new(TEST, Some(provider.url()), false);
    std::fs::write(
        profile.home().join(".trogonai-agent/mcp.json"),
        serde_json::json!({"mcp":{"wire":{
            "command":"/bin/sh", "args":["-c","exit 1"]
        }}})
        .to_string(),
    )
    .unwrap();
    let mut pty = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    require_frame_and_menu(&mut pty, profile.home(), None);
    assert_eq!(provider.request_count(), 0);
}

fn require_frame_and_menu(pty: &mut pty_harness::AcceptancePty, home: &std::path::Path, expected_status: Option<&str>) {
    let mut bytes = pty.startup.clone();
    if !pty_harness::contains(&bytes, b"\x1b[?2026l") {
        bytes.extend(pty_harness::read_master_until(&pty.master, pty.remaining(), |more| {
            pty_harness::contains(more, b"\x1b[?2026l")
        }));
    }
    std::fs::write(home.join("startup-frame.internal.trogonai.md"), &bytes).unwrap();
    assert!(
        pty_harness::contains(&bytes, b"\x1b[?2026l"),
        "no committed first frame while gate held: {}",
        String::from_utf8_lossy(&bytes)
    );
    pty.submit("/mcp");
    let mut menu = pty.until("wire");
    if let Some(expected) = expected_status {
        if !pty_harness::contains(&menu, expected.as_bytes()) {
            menu.extend(pty_harness::read_master_until(&pty.master, pty.remaining(), |bytes| {
                pty_harness::contains(bytes, expected.as_bytes())
            }));
        }
        assert!(
            pty_harness::contains(&menu, expected.as_bytes()),
            "expected {expected} while initialize held: {}",
            String::from_utf8_lossy(&menu)
        );
    }
    std::fs::write(home.join("startup-menu.internal.trogonai.md"), menu).unwrap();
    pty_harness::write_master(&pty.master, b"\x1b[C");
    pty.until("[Tools]");
    pty_harness::write_master(&pty.master, b"\x1b");
    pty.until("\x1b[?25h");
    pty.submit("/quit");
    assert!(
        pty.shepherd
            .wait_for_exit_while_draining(&pty.master, pty_harness::HANG_GUARD)
            .is_some_and(|s| s.success()),
        "/quit must complete while gate remains held"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_startup_remains_responsive_during_held_initialize() {
    const TEST: &str = "native_startup_remains_responsive_during_held_initialize";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new(TEST, Some(provider.url()), false);
    let marker = profile.home().join("initialize-entered");
    let gate = profile.home().join("initialize-gate");
    assert!(Command::new("/usr/bin/mkfifo").arg(&gate).status().unwrap().success());
    let script = "import sys,json,pathlib,http.server\nclass H(http.server.BaseHTTPRequestHandler):\n def do_POST(self):\n  r=json.loads(self.rfile.read(int(self.headers['Content-Length'])))\n  if r.get('method')=='initialize':\n   pathlib.Path(sys.argv[1]).write_text('entered');open(sys.argv[2]).read()\n  body=json.dumps({'jsonrpc':'2.0','id':r.get('id'),'error':{'code':-32601,'message':'Method not found'}}).encode();self.send_response(200);self.send_header('Content-Type','application/json');self.send_header('Content-Length',str(len(body)));self.end_headers();self.wfile.write(body)\n def log_message(self,*args):pass\ns=http.server.ThreadingHTTPServer(('127.0.0.1',0),H);print(s.server_port,flush=True);s.serve_forever()\n";
    let mut server = Command::new("/usr/bin/python3")
        .args(["-I", "-S", "-c", script])
        .arg(&marker)
        .arg(&gate)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    std::fs::write(profile.home().join(".trogonai-agent/mcp.json"), serde_json::json!({"mcp":{"wire":{"type":"http","url":format!("http://127.0.0.1:{}/mcp",port.trim()),"startup_timeout_ms":300000}}}).to_string()).unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let trace = profile.home().join("startup-trace.internal.trogonai.md");
        let mut pty = pty_harness::AcceptancePty::start_with_environment(
            TEST,
            &profile,
            &["tui"],
            &[
                ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().unwrap()),
                ("TROGONAI_AGENT_TRACE_SCOPES", "mcp"),
            ],
        );
        let deadline = pty.deadline();
        while !marker.is_file() {
            let output = pty_harness::read_master_for(&pty.master, Duration::from_millis(20));
            assert!(
                Instant::now() < deadline,
                "initialize not reached: startup={} output={} stderr={}",
                String::from_utf8_lossy(&pty.startup),
                String::from_utf8_lossy(&output),
                pty.shepherd.stderr_buffer.lock().unwrap()
            );
        }
        require_frame_and_menu(&mut pty, profile.home(), Some("Connecting"));
    }));
    server.kill().unwrap();
    server.wait().unwrap();
    if let Err(error) = outcome {
        std::panic::resume_unwind(error);
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_startup_remains_responsive_during_held_credential_store_lock() {
    const TEST: &str = "native_startup_remains_responsive_during_held_credential_store_lock";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new(TEST, Some(provider.url()), false);
    let directory = profile.home().join(".trogonai-agent/mcp-credentials");
    std::fs::create_dir(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut holder = Command::new("/usr/bin/python3").args(["-I","-S","-c", "import fcntl,sys,os\nf=open(sys.argv[1],'w');os.chmod(sys.argv[1],0o600);fcntl.flock(f,fcntl.LOCK_EX);print('LOCKED',flush=True);sys.stdin.read()"])
        .arg(directory.join("credentials.lock")).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut ack = String::new();
    BufReader::new(holder.stdout.take().unwrap())
        .read_line(&mut ack)
        .unwrap();
    assert_eq!(ack, "LOCKED\n");
    std::fs::write(
        profile.home().join(".trogonai-agent/mcp.json"),
        serde_json::json!({"mcp":{"wire":{"type":"http","url":"http://127.0.0.1:9/mcp"}}}).to_string(),
    )
    .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut pty = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
        require_frame_and_menu(&mut pty, profile.home(), None);
    }));
    drop(holder.stdin.take());
    holder.wait().unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}
