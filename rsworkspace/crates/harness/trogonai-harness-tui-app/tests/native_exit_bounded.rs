//! Proves native `/exit` is bounded against peers that will not cooperate:
//! a provider stream held open, an HTTP MCP server whose session DELETE is
//! held, and a stdio MCP server that is deaf to both stdin EOF and SIGTERM.
//!
//! Shares `release_binary_pty.rs`'s own re-exec/shepherd dance through
//! `support/pty_harness.rs`, a duplicate rather than an extraction so that
//! file's own passing status cannot be put at risk by a change serving a
//! different test file's needs. See its module doc comment for the dance
//! itself and why each test below is gated the same way.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::time::Duration;

#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

#[path = "../../trogonai-harness-cli/tests/support/mcp_acceptance.rs"]
mod mcp_acceptance_tests;
use mcp_acceptance_tests as mcp_acceptance;

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;

use pty_harness::AcceptancePty;
use std::io::Write as _;
use std::num::NonZeroU64;
use terminal_acceptance::Reply;
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses as _};
use trogonai_harness_session::event_log::{Envelope, Event, EventIdentifier, HistoryTurnCommitted, encode_frame};
use trogonai_harness_terminal::attention::WriteLease;
use trogonai_harness_types::execution::{ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::process_token::TokenMatch;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, UnixMillis};

/// How long native `/exit` gets against any single uncooperative peer
/// before a test calls it a bounded-exit regression. Generous next to the
/// product's own much shorter internal bounds (the MCP DELETE's own 250ms,
/// the stdio shutdown grace plus kill escalation, and the 2s usage ledger
/// lock deadline) so the test fails on the shape of a regression --
/// something stopped bounding at all -- rather than on ordinary scheduling
/// noise.
const EXIT_BUDGET: Duration = Duration::from_secs(8);
/// Hang guard for a whole scenario, startup included. Waits for a state run
/// until it; only `EXIT_BUDGET` and the explicit `until_within` budgets are
/// claims.
const SCENARIO_WATCHDOG: Duration = Duration::from_secs(45);

fn start_scenario(test: &str, profile: &terminal_acceptance::Profile, environment: &[(&str, &str)]) -> AcceptancePty {
    AcceptancePty::start_with_watchdog(test, profile, &["tui"], environment, SCENARIO_WATCHDOG)
}

fn declare_local_mcp_server(home: &Path, args: &[&str]) {
    let settings = serde_json::json!({"mcp":{"wire":{
        "type": "local",
        "command": args,
        "startup_timeout_ms": 1500
    }}});
    std::fs::write(home.join(".trogonai-agent/mcp.json"), settings.to_string())
        .expect("the isolated profile owns its MCP configuration");
}

fn fixture_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../trogonai-harness-cli/tests/fixtures/mcp_wire_server.py")
}

/// Every owned pid this test started must be gone once exit returns: no
/// zombie that only looks dead until a terminal host reaps it, and no
/// process still answering to a signal.
fn no_owned_survivors(pids: &[u32]) {
    for pid in pids {
        assert!(
            pty_harness::wait_for_process_exit(*pid, Duration::from_secs(5)),
            "pid {pid} must not survive native exit"
        );
    }
}

#[derive(Clone)]
struct FixtureProcess {
    pid: String,
    token: trogonai_harness_types::process_token::ProcessInstanceToken,
}

impl FixtureProcess {
    fn capture(pid: u32) -> Option<Self> {
        let pid = pid.to_string();
        let token = fixture_processes().capture_token(&pid).ok()?;
        Some(Self { pid, token })
    }

    fn is_live(&self) -> bool {
        fixture_processes().match_token(&self.pid, &self.token)
            == trogonai_harness_types::process_token::TokenMatch::Matched
    }

    /// A zombie still matches its birth token, so a dead process counts as
    /// gone too while it waits for a reaper other than this test. The host
    /// and its shell are orphans by then, and some container inits reap
    /// orphans only seconds later; nothing this test owns could reap them.
    fn is_gone(&self) -> bool {
        matches!(
            fixture_processes().match_token(&self.pid, &self.token),
            trogonai_harness_types::process_token::TokenMatch::Missing
                | trogonai_harness_types::process_token::TokenMatch::Mismatched
        ) || awaiting_another_reaper(&self.pid)
    }

    fn end(&self) {
        let _ = fixture_processes().signal_process(&self.pid, &self.token);
    }
}

/// Whether `pid` is a zombie whose parent is not this test process.
#[cfg(target_os = "linux")]
fn awaiting_another_reaper(pid: &str) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let mut fields = stat
        .rfind(')')
        .map(|paren| stat[paren + 1..].split_whitespace())
        .into_iter()
        .flatten();
    fields.next() == Some("Z")
        && fields
            .next()
            .is_some_and(|parent| parent != std::process::id().to_string())
}

/// Whether `pid` is a zombie whose parent is not this test process.
#[cfg(not(target_os = "linux"))]
fn awaiting_another_reaper(pid: &str) -> bool {
    std::process::Command::new("/bin/ps")
        .args(["-o", "state=,ppid=", "-p", pid])
        .output()
        .is_ok_and(|output| {
            let text = String::from_utf8_lossy(&output.stdout);
            let mut fields = text.split_whitespace();
            output.status.success()
                && fields.next().is_some_and(|state| state.starts_with('Z'))
                && fields
                    .next()
                    .is_some_and(|parent| parent != std::process::id().to_string())
        })
}

fn fixture_processes() -> trogonai_harness_host_native::background_process::NativeBackgroundProcesses {
    trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
        trogonai_harness_host::Tracer::disabled(),
    )
}

fn profile_processes(home: &Path) -> Vec<FixtureProcess> {
    fn read(path: &Path) -> Option<FixtureProcess> {
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let pid = value["pid"].as_str()?.to_owned();
        pid.parse::<u32>().ok()?;
        let token = value["process_token"].as_str()?.parse().ok()?;
        Some(FixtureProcess { pid, token })
    }
    let mut processes = Vec::new();
    if let Some(host) = read(&home.join(".trogonai-agent/terminal-host/host.json")) {
        processes.push(host);
    }
    if let Ok(sessions) = std::fs::read_dir(home.join(".trogonai-agent/sessions")) {
        for session in sessions.flatten() {
            if let Ok(records) = std::fs::read_dir(session.path().join("terminal/state")) {
                for record in records.flatten() {
                    if record
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.starts_with("record-") && name.ends_with(".json"))
                        && let Some(process) = read(&record.path())
                    {
                        processes.push(process);
                    }
                }
            }
        }
    }
    processes
}

struct FixtureRescue {
    home: Option<std::path::PathBuf>,
    tui: Option<FixtureProcess>,
    shepherd: Option<FixtureProcess>,
}

impl FixtureRescue {
    fn new(home: &Path) -> Self {
        Self {
            home: Some(home.to_owned()),
            tui: None,
            shepherd: None,
        }
    }

    fn observe(&mut self, terminal: &AcceptancePty) {
        self.tui = FixtureProcess::capture(terminal.pid);
        self.shepherd = FixtureProcess::capture(terminal.shepherd.child.id());
    }

    fn end(&mut self) {
        let Some(home) = self.home.take() else {
            return;
        };
        if let Some(tui) = self.tui.take() {
            tui.end();
        }
        for process in profile_processes(&home) {
            process.end();
        }
        if let Some(shepherd) = self.shepherd.take() {
            shepherd.end();
        }
    }
}

impl Drop for FixtureRescue {
    fn drop(&mut self) {
        self.end();
    }
}

struct UnavailableOwnerTerminal {
    terminal: Option<AcceptancePty>,
    cleanup: FixtureRescue,
}

impl UnavailableOwnerTerminal {
    fn new(terminal: AcceptancePty, home: &Path) -> Self {
        let mut cleanup = FixtureRescue::new(home);
        cleanup.observe(&terminal);
        Self {
            terminal: Some(terminal),
            cleanup,
        }
    }

    fn terminal(&self) -> &AcceptancePty {
        self.terminal.as_ref().expect("the fixture has not crashed its TUI")
    }

    fn terminal_mut(&mut self) -> &mut AcceptancePty {
        self.terminal.as_mut().expect("the fixture has not crashed its TUI")
    }

    fn crash(&mut self) {
        self.terminal.take().expect("the fixture crashes its TUI once").crash();
    }
}

impl Drop for UnavailableOwnerTerminal {
    fn drop(&mut self) {
        self.cleanup.end();
        if let Some(terminal) = &mut self.terminal {
            let child = &mut terminal.shepherd.child;
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while std::time::Instant::now() < deadline {
                    match child.try_wait() {
                        Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                        Ok(Some(_)) | Err(_) => break,
                    }
                }
            }
        }
    }
}

#[test]
fn fixture_cleanup_preserves_a_child_with_a_mismatched_birth_token() {
    let profile = terminal_acceptance::Profile::new("cleanup-stale-token", None, false);
    let original = FixtureProcess::capture(std::process::id()).expect("the original owner identity");
    // Native process identities on macOS have whole-second resolution.
    std::thread::sleep(Duration::from_millis(1100));
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .expect("an independently owned child");
    let unrelated = FixtureProcess {
        pid: child.id().to_string(),
        token: original.token,
    };
    assert_eq!(
        fixture_processes().match_token(&unrelated.pid, &unrelated.token),
        trogonai_harness_types::process_token::TokenMatch::Mismatched,
    );
    let mut cleanup = FixtureRescue::new(profile.home());
    cleanup.shepherd = Some(unrelated);
    cleanup.end();
    let outcome = child.wait();
    assert!(
        outcome.as_ref().is_ok_and(|status| status.success()),
        "cleanup must leave an unrelated child's wait authority with its owner: {outcome:?}"
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn unavailable_owner_fixture_reclaims_owned_processes_when_assertions_unwind() {
    const TEST: &str = "unavailable_owner_fixture_reclaims_owned_processes_when_assertions_unwind";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "unwind-run",
            name: "shell_session",
            arguments: serde_json::json!({
                "action": "run", "tty": true, "profile": "clean", "yield_time_ms": 1000,
                "command": pty_harness::OWNED_HEARTBEAT_COMMAND,
            }),
        },
        Reply::HeldText("TROGONAI_UNWIND_CONTINUATION"),
    ]);
    let profile = terminal_acceptance::Profile::new("owner-unavailable-unwind", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut rescue = FixtureRescue::new(profile.home());
    let mut admitted = Vec::new();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let pty = start_scenario(
            TEST,
            &profile,
            &[
                ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "30000"),
                ("TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE", "unavailable"),
            ],
        );
        let terminal = UnavailableOwnerTerminal::new(pty, profile.home());
        let pty = terminal.terminal();
        rescue.observe(pty);
        assert!(
            rescue.tui.is_some() && rescue.shepherd.is_some(),
            "actual fixture identities must be captured"
        );
        pty.submit("Start the heartbeat before unwinding.");
        pty.until("Would you like to run the following command?");
        pty_harness::write_master(&pty.master, b"1");
        let shell = pty_harness::wait_for_owned_pid(&profile.workspace().join("owned.pid"));
        let record_deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            admitted = profile_processes(profile.home());
            if admitted.len() == 2 && admitted.iter().all(FixtureProcess::is_live) {
                break;
            }
            assert!(
                std::time::Instant::now() < record_deadline,
                "actual host and shell identities must become durable"
            );
            pty_harness::read_master_for(&pty.master, Duration::from_millis(20));
        }
        assert_eq!(admitted.len(), 2, "actual host and shell records must exist");
        assert!(admitted.iter().any(|process| process.pid == shell.to_string()));
        assert!(admitted.iter().all(FixtureProcess::is_live));
        while provider.request_count() < 2 {
            assert!(
                std::time::Instant::now() < record_deadline,
                "the running job must reach its ordinary model continuation"
            );
            pty_harness::read_master_for(&pty.master, Duration::from_millis(20));
        }
        assert_eq!(provider.request_count(), 2);
        let continuation = provider.request(1);
        let running: serde_json::Value =
            serde_json::from_str(&pty_harness::tool_result(&continuation, "unwind-run")).unwrap();
        assert_eq!(running["state"], "running");
        let calls = continuation["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|message| message["tool_calls"].as_array())
            .flatten()
            .filter(|call| call["id"] == "unwind-run")
            .count();
        assert_eq!(calls, 1, "the original tool must be requested exactly once");
        assert!(admitted.iter().all(FixtureProcess::is_live));
        panic!("controlled unavailable-owner fixture unwind");
    }));
    let expected_panic = outcome
        .as_ref()
        .err()
        .and_then(|payload| payload.downcast_ref::<&str>())
        == Some(&"controlled unavailable-owner fixture unwind");
    let gone: Vec<_> = admitted.iter().map(FixtureProcess::is_gone).collect();
    rescue.end();
    assert!(
        expected_panic,
        "the test must reach its controlled public fixture unwind"
    );
    assert!(
        admitted.iter().all(FixtureProcess::is_gone),
        "the independent rescue must leave no admitted process live"
    );
    assert_eq!(
        gone,
        vec![true, true],
        "unwinding must reclaim the actual unavailable-owner host and shell"
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_tui_exit_is_bounded_against_a_provider_stream_held_open() {
    const TEST: &str = "a_tui_exit_is_bounded_against_a_provider_stream_held_open";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![Reply::PendingStream("TROGONAI_EXIT_BOUNDED_PENDING")]);
    let profile = terminal_acceptance::Profile::new("exit-stream-held", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let pty = start_scenario(TEST, &profile, &[]);
    pty.submit("Start a turn that never finishes.");
    pty.until("TROGONAI_EXIT_BOUNDED_PENDING");

    let elapsed = pty.exit_within(EXIT_BUDGET);
    eprintln!("exit-stream-held: native exit took {elapsed:?} against a held provider stream");

    assert!(
        provider.stream_disconnected(),
        "exit must actually hang up the held provider stream rather than outlive it"
    );
    assert_eq!(
        profile.committed_turn_count(),
        1,
        "the interrupted turn still gets a durable record"
    );
    assert!(
        interrupted_turn_was_cancelled(&profile),
        "a stream that never finished must be recorded as cancelled, not as an answer"
    );
    terminal_acceptance::persist_requests(&profile, &provider);
}

/// The one committed turn in `profile`'s session log must be the durable
/// "we gave up on this" record, not an actual assistant answer: proves exit
/// hung up the held stream rather than fabricating or waiting out a reply.
fn interrupted_turn_was_cancelled(profile: &terminal_acceptance::Profile) -> bool {
    profile.saved_turns().iter().any(|turn| {
        matches!(
            turn,
            HistoryTurn::Interrupted(turn)
                if turn.terminal_reason == trogonai_harness_types::InterruptedTerminalReason::Cancelled
        )
    })
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_tui_exit_is_bounded_against_a_held_http_mcp_delete() {
    const TEST: &str = "a_tui_exit_is_bounded_against_a_held_http_mcp_delete";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("exit-mcp-delete-held", Some(provider.url()), false);
    let fixture = mcp_acceptance::HttpFixture::start_named_with_environment(
        profile.home(),
        "http-mcp-wire",
        &[("TROGONAI_AGENT_MCP_FIXTURE_DELETE_HOLD_S", "2")],
    );
    let pty = start_scenario(TEST, &profile, &[]);
    assert_eq!(fixture.initializations(), 1);
    assert_eq!(fixture.deletes(), 0);

    let elapsed = pty.exit_within(EXIT_BUDGET);
    eprintln!("exit-mcp-delete-held: native exit took {elapsed:?} against a held session DELETE");

    assert_eq!(
        fixture.deletes(),
        1,
        "exit must actually attempt the session DELETE, not skip it, even though the \
         server never answers in time"
    );
    assert!(
        provider.requests().is_empty(),
        "lifecycle cleanup does not contact a model"
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The person running the suite picks the Python interpreter for the fixture MCP server through `PYTHON_BIN`, and a test has no injected environment to read it from."
    )
)]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_tui_exit_is_bounded_against_a_deaf_stdio_mcp_server() {
    const TEST: &str = "a_tui_exit_is_bounded_against_a_deaf_stdio_mcp_server";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("exit-stdio-deaf", Some(provider.url()), false);
    let log = profile.home().join("stdio-deaf.internal.trogonai.md");
    let python = std::env::var("PYTHON_BIN").unwrap_or_else(|_| "python3".to_owned());
    declare_local_mcp_server(
        profile.home(),
        &[
            &python,
            fixture_path().to_str().expect("fixture path is utf-8"),
            "stdio-deaf",
            log.to_str().expect("log path is utf-8"),
        ],
    );
    let pty = start_scenario(TEST, &profile, &[]);

    let fixture_pid: u32 = {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            if let Some(pid) = frames
                .iter()
                .find(|frame| frame["fixture"] == "start")
                .and_then(|frame| frame["pid"].as_u64())
            {
                break pid as u32;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the deaf stdio fixture never announced its own pid"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    let elapsed = pty.exit_within(EXIT_BUDGET);
    eprintln!("exit-stdio-deaf: native exit took {elapsed:?} against a deaf stdio MCP server");

    no_owned_survivors(&[fixture_pid]);
    assert!(
        provider.requests().is_empty(),
        "lifecycle cleanup does not contact a model"
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_tui_exit_is_bounded_with_a_running_tty_shell_left_owned() {
    const TEST: &str = "a_tui_exit_is_bounded_with_a_running_tty_shell_left_owned";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![Reply::Tool {
        id: "tty-run",
        name: "shell_session",
        arguments: serde_json::json!({
            "action": "run",
            "tty": true,
            "profile": "clean",
            "yield_time_ms": 1000,
            "command": pty_harness::OWNED_HEARTBEAT_COMMAND,
        }),
    }]);
    let profile = terminal_acceptance::Profile::new("exit-tty-owned", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let pty = start_scenario(TEST, &profile, pty_harness::HOST_IDLE_ENVIRONMENT);
    pty.submit("Start the heartbeat.");
    pty.until("Would you like to run the following command?");
    pty_harness::write_master(&pty.master, b"1");
    pty.until("TROGONAI_OWNED_OUTPUT");
    let workspace = profile.home().join("workspace");
    let shell_pid = pty_harness::wait_for_owned_pid(&workspace.join("owned.pid"));

    let elapsed = pty.exit_within(EXIT_BUDGET);
    eprintln!("exit-tty-owned: native exit took {elapsed:?} with an owned tty shell running");

    no_owned_survivors(&[shell_pid]);
    terminal_acceptance::persist_requests(&profile, &provider);
}

/// A crash (SIGKILL on the real `trogonai` process, never a cooperative exit)
/// still has to leave nothing behind: the owned tty shell's heartbeat stops,
/// the terminal host notices the owner is gone, and the durable record says
/// the shell was lost. Unlike every test above this is not "exit returns
/// within a budget" (nothing asked the crashed process to exit at all); the
/// bound here is how long it takes for everything downstream of the crash
/// to settle.
#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_crash_leaves_no_owned_survivors_with_a_tty_shell_and_an_mcp_server() {
    const TEST: &str = "a_crash_leaves_no_owned_survivors_with_a_tty_shell_and_an_mcp_server";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "tty-run",
            name: "shell_session",
            arguments: serde_json::json!({
                "action": "run",
                "tty": true,
                "profile": "clean",
                "yield_time_ms": 1000,
                "command": pty_harness::OWNED_HEARTBEAT_COMMAND,
            }),
        },
        Reply::Text("TROGONAI_CRASH_TTY_STARTED"),
    ]);
    let profile = terminal_acceptance::Profile::new("crash-tty-mcp", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let fixture = mcp_acceptance::HttpFixture::start(profile.home());
    let pty = start_scenario(TEST, &profile, pty_harness::HOST_IDLE_ENVIRONMENT);
    assert_eq!(fixture.initializations(), 1);
    pty.submit("Start the heartbeat.");
    pty.until("Would you like to run the following command?");
    pty_harness::write_master(&pty.master, b"1");
    pty.until("TROGONAI_CRASH_TTY_STARTED");
    let started: serde_json::Value = serde_json::from_str(&pty_harness::tool_result(&provider.request(1), "tty-run"))
        .expect("the tty run answers JSON");
    let session = started["session_id"]
        .as_str()
        .expect("a running tty shell is retained")
        .to_owned();
    let workspace = profile.home().join("workspace");
    let shell_pid = pty_harness::wait_for_owned_pid(&workspace.join("owned.pid"));
    let host_pid = pty_harness::terminal_host_pid(profile.home());

    let crash_started = std::time::Instant::now();
    pty.crash();
    let stopped_after =
        pty_harness::wait_for_heartbeat_to_stop(&workspace.join("owned.heartbeat")).duration_since(crash_started);
    eprintln!("crash-tty-mcp: heartbeat stopped {stopped_after:?} after the crash");
    assert!(
        stopped_after <= pty_harness::OWNER_END_BUDGET,
        "the owned heartbeat outlived the crashed TUI for {stopped_after:?}"
    );

    no_owned_survivors(&[shell_pid]);
    assert!(
        pty_harness::wait_for_process_exit(host_pid, pty_harness::HOST_IDLE_BUDGET),
        "the terminal host must not keep owner-less work alive after a crash"
    );
    assert_eq!(
        pty_harness::terminal_record_lifecycle(profile.home(), &session),
        "lost",
        "the durable record must say the owner went away"
    );
    terminal_acceptance::persist_requests(&profile, &provider);
}

/// The `TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE=missing` seam, driven end to end
/// through a real terminal host polling a real owned shell, rather than only
/// through `trogonai_harness_terminal::host`'s unit tests. The owning TUI process is never
/// touched: the terminal host is simply told its owner is gone, and the
/// terminal still has to end and be recorded lost, inside the same
/// `OWNER_POLL`-driven budget a real departed owner would use.
#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_forced_missing_owner_presence_ends_the_terminal_even_though_the_owner_is_alive() {
    const TEST: &str = "a_forced_missing_owner_presence_ends_the_terminal_even_though_the_owner_is_alive";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "tty-run",
            name: "shell_session",
            arguments: serde_json::json!({
                "action": "run",
                "tty": true,
                "profile": "clean",
                "yield_time_ms": 1000,
                "command": pty_harness::OWNED_HEARTBEAT_COMMAND,
            }),
        },
        Reply::Text("TROGONAI_OWNER_MISSING_TTY_STARTED"),
    ]);
    let profile = terminal_acceptance::Profile::new("owner-presence-missing", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut environment: Vec<(&str, &str)> = pty_harness::HOST_IDLE_ENVIRONMENT.to_vec();
    environment.push(("TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE", "missing"));
    let pty = start_scenario(TEST, &profile, &environment);
    pty.submit("Start the heartbeat.");
    pty.until("Would you like to run the following command?");
    pty_harness::write_master(&pty.master, b"1");
    pty.until("TROGONAI_OWNER_MISSING_TTY_STARTED");
    // The forced-missing reading applies to every lease as soon as it is
    // taken, so `OWNER_POLL` (100ms) can end this terminal before the tool
    // call that started it even returns -- its own result already reports
    // `session_id: null, state: "lost"`. The terminal's id is read back from
    // the one durable record this test drove, rather than from the (now
    // absent) tool result.
    let workspace = profile.home().join("workspace");
    let shell_pid = pty_harness::wait_for_owned_pid(&workspace.join("owned.pid"));

    let forced_at = std::time::Instant::now();
    let stopped_after =
        pty_harness::wait_for_heartbeat_to_stop(&workspace.join("owned.heartbeat")).duration_since(forced_at);
    let session = pty_harness::only_terminal_session_id(profile.home());
    eprintln!(
        "owner-presence-missing: heartbeat stopped {stopped_after:?} after the forced-missing \
         presence took effect, with the owning TUI still alive"
    );
    assert!(
        stopped_after <= pty_harness::OWNER_END_BUDGET,
        "a forced-missing owner must end the terminal within the same budget a real departed \
         owner would, took {stopped_after:?}"
    );

    no_owned_survivors(&[shell_pid]);
    assert_eq!(
        pty_harness::terminal_record_lifecycle(profile.home(), &session),
        "lost",
        "the durable record must say the owner went away, even though it is a forced reading"
    );

    let elapsed = pty.exit_within(EXIT_BUDGET);
    eprintln!("owner-presence-missing: native exit took {elapsed:?} after the forced ending");
    terminal_acceptance::persist_requests(&profile, &provider);
}

/// The counterpart seam: `TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE=unavailable` must
/// keep the lease rather than ending anything, even against a owner that
/// really has crashed. This is the one case in this file that is not itself
/// "exit returns within a budget": it proves an *absence* of the cleanup the
/// `missing` test above proves happens, so the owned shell is reaped by hand
/// once the assertion is made rather than by the terminal host.
#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_forced_unavailable_owner_presence_keeps_the_lease_even_after_a_real_crash() {
    const TEST: &str = "a_forced_unavailable_owner_presence_keeps_the_lease_even_after_a_real_crash";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    unavailable_owner_scenario(TEST, 1000, OwnerPermission::Ask);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_valid_native_terminal_yield_keeps_the_owner_presence_assertion_budget() {
    const TEST: &str = "a_valid_native_terminal_yield_keeps_the_owner_presence_assertion_budget";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    unavailable_owner_scenario(TEST, 6000, OwnerPermission::FullAccess);
}

enum OwnerPermission {
    Ask,
    FullAccess,
}

fn unavailable_owner_scenario(test: &str, yield_time_ms: u64, permission: OwnerPermission) {
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "tty-run",
            name: "shell_session",
            arguments: serde_json::json!({
                "action": "run",
                "tty": true,
                "profile": "clean",
                "yield_time_ms": yield_time_ms,
                "command": pty_harness::OWNED_HEARTBEAT_COMMAND,
            }),
        },
        Reply::Text("TROGONAI_OWNER_UNAVAILABLE_TTY_STARTED"),
    ]);
    let profile = terminal_acceptance::Profile::new("owner-presence-unavailable", Some(provider.url()), false);
    if matches!(permission, OwnerPermission::FullAccess) {
        let path = profile.home().join(".trogonai-agent/settings.json");
        let mut settings: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("the fixture settings exist"))
                .expect("fixture settings are JSON");
        settings["permission_mode"] = "full-access".into();
        std::fs::write(path, settings.to_string()).expect("the fixture can preauthorize its own shell");
    }
    provider.retain_requests(&profile);
    // A short idle grace would end the whole host (and every terminal it
    // owns) once the crashed TUI's connection drops, which would prove
    // nothing about the owner-presence seam itself. The idle grace here is
    // kept well past this test's own budget so the only thing that could end
    // the terminal is the departed-owner poll this test is exercising.
    let environment: Vec<(&str, &str)> = vec![
        ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "30000"),
        ("TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE", "unavailable"),
    ];
    // The tool yields for `yield_time_ms` before the turn can answer, so the
    // default 12 s watchdog left a 6 s yield about 6 s for startup and two
    // provider turns, which a loaded machine misses. The watchdog is only a
    // hang guard here; the claims are the owner-presence checks below.
    let pty = AcceptancePty::start_with_watchdog(test, &profile, &["tui"], &environment, SCENARIO_WATCHDOG);
    let mut terminal = UnavailableOwnerTerminal::new(pty, profile.home());
    let workflow = pty_harness::WorkflowWait::capture(terminal.terminal(), terminal.terminal().deadline());
    let pty = terminal.terminal_mut();
    pty.submit("Start the heartbeat.");
    if matches!(permission, OwnerPermission::Ask) {
        pty.until("Would you like to run the following command?");
        pty_harness::write_master(&pty.master, b"1");
    }
    pty.until_workflow("TROGONAI_OWNER_UNAVAILABLE_TTY_STARTED", &workflow);
    let started: serde_json::Value = serde_json::from_str(&pty_harness::tool_result(&provider.request(1), "tty-run"))
        .expect("the tty run answers JSON");
    let session = started["session_id"]
        .as_str()
        .expect("a running tty shell is retained")
        .to_owned();
    let workspace = profile.home().join("workspace");
    let shell_pid = pty_harness::wait_for_owned_pid(&workspace.join("owned.pid"));
    let host_pid = pty_harness::terminal_host_pid(profile.home());

    terminal.crash();

    // Give the host multiple `OWNER_POLL` cycles' worth of real time: the
    // forced reading must keep saying "cannot tell" even though the owner is
    // now, genuinely, gone.
    std::thread::sleep(pty_harness::OWNER_END_BUDGET);
    assert!(
        pty_harness::find_process_by_pid(shell_pid).is_some(),
        "a forced-unavailable reading must not end the terminal even after a real crash"
    );
    assert_ne!(
        pty_harness::terminal_record_lifecycle(profile.home(), &session),
        "lost",
        "a forced-unavailable reading must not record the terminal lost"
    );

    terminal.cleanup.end();
    no_owned_survivors(&[shell_pid, host_pid]);
    terminal_acceptance::persist_requests(&profile, &provider);
}

/// One tty run per call, each with its own call id so its result can be told
/// apart from every earlier one carried along in the same conversation.
/// `ordinal` is the provider request that carries the run's result back.
fn capacity_run(ordinal: usize) -> terminal_acceptance::Reply {
    terminal_acceptance::Reply::Tool {
        id: Box::leak(format!("capacity-run-{ordinal}").into_boxed_str()),
        name: "shell_session",
        arguments: serde_json::json!({
            "action": "run",
            "tty": true,
            "profile": "clean",
            "yield_time_ms": 100,
            "command": "printf '%s\\n' \"$$\" >> owned.pids; exec sleep 300",
        }),
    }
}

fn capacity_result(provider: &terminal_acceptance::Provider, ordinal: usize) -> serde_json::Value {
    let request = provider.request(ordinal);
    serde_json::from_str(&pty_harness::tool_result(&request, &format!("capacity-run-{ordinal}")))
        .expect("a tty run answers JSON")
}

/// Waits for `needle` on the TUI, for a scenario whose single turn
/// legitimately takes longer than [`AcceptancePty::until`]'s own budget.
fn until_within(pty: &AcceptancePty, needle: &str, within: Duration) {
    let bytes = pty_harness::read_master_until(&pty.master, within, |bytes| {
        pty_harness::contains(bytes, needle.as_bytes())
    });
    assert!(
        pty_harness::contains(&bytes, needle.as_bytes()),
        "the TUI did not show {needle:?} within {within:?}: {} stderr={}",
        String::from_utf8_lossy(&bytes),
        pty.shepherd.stderr_buffer.lock().expect("stderr")
    );
}

/// The terminal host's resident table, driven through the real start path
/// (model tool call, TUI, terminal host, native PTY) rather than a fixture:
/// it admits exactly `MAX_SESSIONS` (16) running tty shells, refuses the
/// seventeenth, and once one of the sixteen is stopped, admits a new one in
/// its place. Every shell it started is gone once the TUI exits.
#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn the_terminal_host_admits_sixteen_tty_shells_refuses_a_seventeenth_and_reuses_a_released_slot() {
    const TEST: &str = "the_terminal_host_admits_sixteen_tty_shells_refuses_a_seventeenth_and_reuses_a_released_slot";
    const MAX_SESSIONS: usize = 16;
    const SCENARIO_BUDGET: Duration = Duration::from_secs(90);
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let mut replies: Vec<Reply> = (1..=MAX_SESSIONS + 1).map(capacity_run).collect();
    replies.push(Reply::Text("TROGONAI_CAPACITY_FULL"));
    replies.push(Reply::ToolFor {
        id: "capacity-stop",
        name: "shell",
        arguments_for: |session| serde_json::json!({"action": "stop", "session_id": session}),
    });
    replies.push(capacity_run(MAX_SESSIONS + 4));
    replies.push(Reply::Text("TROGONAI_CAPACITY_REUSED"));
    let provider = terminal_acceptance::Provider::new(replies);
    let profile = terminal_acceptance::Profile::new("terminal-capacity", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_path).expect("the isolated settings are readable"))
            .expect("the isolated settings are JSON");
    settings["permission_mode"] = serde_json::json!("yolo");
    std::fs::write(&settings_path, settings.to_string()).expect("the isolated settings are writable");

    // The default watchdog would kill the whole dance before the table is
    // even full: each start is a full model round trip plus its own yield.
    let pty = AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["tui"],
        pty_harness::HOST_IDLE_ENVIRONMENT,
        SCENARIO_BUDGET,
    );
    pty.submit("Fill the terminal table.");
    until_within(&pty, "TROGONAI_CAPACITY_FULL", SCENARIO_BUDGET / 2);

    let mut admitted = std::collections::BTreeSet::new();
    for ordinal in 1..=MAX_SESSIONS {
        let result = capacity_result(&provider, ordinal);
        assert_eq!(
            result["state"], "running",
            "session {ordinal} must be admitted: {result}"
        );
        let session = result["session_id"]
            .as_str()
            .unwrap_or_else(|| panic!("session {ordinal} is retained: {result}"))
            .to_owned();
        assert!(
            admitted.insert(session),
            "session {ordinal} must be a new session: {result}"
        );
    }
    let refused = capacity_result(&provider, MAX_SESSIONS + 1);
    assert_eq!(
        refused["failure"]["code"], "capacity_exceeded",
        "a seventeenth session must be refused while sixteen are running: {refused}"
    );
    eprintln!("terminal-capacity: the seventeenth start answered {refused}");

    let released = admitted.first().expect("sixteen sessions were admitted").clone();
    provider.bind_session(&released);
    pty.submit("Release one and start another.");
    until_within(&pty, "TROGONAI_CAPACITY_REUSED", SCENARIO_BUDGET / 4);
    let stopped: serde_json::Value = serde_json::from_str(&pty_harness::tool_result(
        &provider.request(MAX_SESSIONS + 3),
        "capacity-stop",
    ))
    .expect("a stop answers JSON");
    assert_ne!(stopped["state"], "running", "the released session must end: {stopped}");
    let reused = capacity_result(&provider, MAX_SESSIONS + 4);
    assert_eq!(
        reused["state"], "running",
        "a released slot must admit a new session: {reused}"
    );
    let reused_session = reused["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the new session is retained: {reused}"));
    assert!(
        !admitted.contains(reused_session),
        "the reused slot must hold a new session, not a revived one: {reused}"
    );

    let workspace = profile.home().join("workspace");
    let owned: Vec<u32> = std::fs::read_to_string(workspace.join("owned.pids"))
        .expect("every admitted shell recorded its pid")
        .lines()
        .map(|line| line.trim().parse().expect("a recorded pid"))
        .collect();
    assert_eq!(
        owned.len(),
        MAX_SESSIONS + 1,
        "only admitted shells ever ran: {owned:?}"
    );

    let elapsed = pty.exit_within(EXIT_BUDGET);
    eprintln!("terminal-capacity: native exit took {elapsed:?} with sixteen tty shells owned");
    no_owned_survivors(&owned);
    terminal_acceptance::persist_requests(&profile, &provider);
}

fn allow_fixture_shells(profile: &terminal_acceptance::Profile) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("fixture settings")).expect("settings JSON");
    settings["permission_mode"] = serde_json::json!("yolo");
    std::fs::write(path, settings.to_string()).expect("fixture permission setting");
}

fn shell_result(provider: &terminal_acceptance::Provider, request: usize, id: &str) -> serde_json::Value {
    serde_json::from_str(&pty_harness::tool_result(&provider.request(request), id))
        .expect("registered shell result JSON")
}

struct RecordedShellProcess {
    pid: u32,
    token: Option<trogonai_harness_types::process_token::ProcessInstanceToken>,
}

struct RecordedShellPair([RecordedShellProcess; 2]);

impl RecordedShellPair {
    fn assert_running(&self) {
        let processes = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
            trogonai_harness_host::Tracer::disabled(),
        );
        for process in &self.0 {
            let token = process.token.as_ref().expect("a live owned process has an identity");
            assert_eq!(
                processes.match_token(&process.pid.to_string(), token),
                TokenMatch::Matched,
                "the actual shell and child instances must both be live: pid={}",
                process.pid
            );
        }
    }

    fn assert_gone(&self) {
        self.assert_gone_with(std::thread::sleep);
    }

    fn assert_gone_while_draining(&self, terminal: &AcceptancePty) {
        self.assert_gone_with(|within| {
            pty_harness::read_master_for(&terminal.master, within);
        });
    }

    fn assert_gone_with(&self, mut wait: impl FnMut(Duration)) {
        let processes = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
            trogonai_harness_host::Tracer::disabled(),
        );
        for process in &self.0 {
            let Some(token) = &process.token else {
                continue;
            };
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                let matched = processes.match_token(&process.pid.to_string(), token);
                if matches!(matched, TokenMatch::Missing | TokenMatch::Mismatched) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "owned process instance must not survive: pid={} identity={matched:?}",
                    process.pid
                );
                wait(Duration::from_millis(20));
            }
        }
    }
}

impl Drop for RecordedShellPair {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let processes = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
                trogonai_harness_host::Tracer::disabled(),
            );
            for process in &self.0 {
                if let Some(token) = &process.token {
                    let _ = processes.signal_process(&process.pid.to_string(), token);
                }
            }
        }
    }
}

fn wait_for_shell_pair_pids(workspace: &Path, label: &str, master: &rustix::fd::OwnedFd) {
    let pids_ready = || {
        ["shell", "child"].iter().all(|kind| {
            std::fs::read_to_string(workspace.join(format!("{label}-{kind}.pid")))
                .ok()
                .and_then(|pid| pid.trim().parse::<u32>().ok())
                .is_some()
        })
    };
    let startup = pty_harness::read_master_until(master, Duration::from_secs(5), |_| pids_ready());
    assert!(
        pids_ready(),
        "the {label} shell and child must publish their PIDs while terminal output drains: {}",
        String::from_utf8_lossy(&startup)
    );
}

#[test]
fn shell_pid_readiness_drains_a_terminal_that_is_already_backpressured() {
    let profile = terminal_acceptance::Profile::new("pid-readiness-backpressure", None, false);
    let workspace = profile.workspace();
    let trogonai_harness_host_native::pty::Pty { master, slave } =
        trogonai_harness_host_native::pty::open_pty().expect("a real PTY is available");
    let flags = rustix::fs::fcntl_getfl(&slave).expect("the slave flags are available");
    rustix::fs::fcntl_setfl(&slave, flags | rustix::fs::OFlags::NONBLOCK)
        .expect("the fixture can observe actual output backpressure");
    let bytes = [b'x'; 4096];
    let mut filled = 0;
    loop {
        match rustix::io::write(&slave, &bytes) {
            Ok(count) => {
                filled += count;
                assert!(filled < 8 * 1024 * 1024, "the terminal output must be bounded");
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(rustix::io::Errno::AGAIN) => break,
            Err(error) => panic!("filling the terminal output failed: {error}"),
        }
    }
    assert!(filled > 0, "actual terminal output precedes backpressure");
    rustix::fs::fcntl_setfl(&slave, flags).expect("the publisher uses blocking terminal writes");
    let publisher_workspace = workspace.clone();
    let publisher = std::thread::spawn(move || {
        let mut output = std::fs::File::from(slave);
        output
            .write_all(&vec![b'y'; 128 * 1024])
            .expect("terminal output drains before the PID is published");
        std::fs::write(publisher_workspace.join("gated-shell.pid"), "101\n").expect("the shell PID is published");
        std::fs::write(publisher_workspace.join("gated-child.pid"), "102\n").expect("the child PID is published");
    });
    let result = std::panic::catch_unwind(|| {
        wait_for_shell_pair_pids(&workspace, "gated", &master);
    });
    pty_harness::read_master_until(&master, Duration::from_secs(5), |_| {
        workspace.join("gated-child.pid").exists()
    });
    drop(master);
    publisher.join().expect("the bounded publisher finished");
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
    assert_eq!(
        std::fs::read_to_string(workspace.join("gated-shell.pid")).unwrap(),
        "101\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("gated-child.pid")).unwrap(),
        "102\n"
    );
}

fn recorded_shell_pair(workspace: &Path, label: &str) -> RecordedShellPair {
    let shell = pty_harness::wait_for_owned_pid(&workspace.join(format!("{label}-shell.pid")));
    let child = pty_harness::wait_for_owned_pid(&workspace.join(format!("{label}-child.pid")));
    assert_ne!(shell, child, "the shell and its child are distinct processes");
    let processes = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
        trogonai_harness_host::Tracer::disabled(),
    );
    RecordedShellPair([shell, child].map(|pid| {
        let token = match processes.capture_token(&pid.to_string()) {
            Ok(token) => Some(token),
            Err(BackgroundProcessError::ProcessNotFound) => None,
            Err(error) => {
                panic!("the recorded process identity is unavailable for pid={pid}: {error}")
            }
        };
        RecordedShellProcess { pid, token }
    }))
}

fn persisted_shell_process_outcome(
    profile: &terminal_acceptance::Profile,
    id: &str,
    master: &rustix::fd::OwnedFd,
) -> Option<trogonai_harness_types::CommandProcessOutcome> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        for turn in profile.saved_turns() {
            if let Some(execution) = turn.execution()
                && let Some(result) = execution
                    .tool_steps
                    .iter()
                    .flat_map(|step| &step.tool_results)
                    .find(|result| result.call.as_str() == id)
            {
                assert!(
                    trogonai_harness_types::command_tool::is_shell_tool(result.tool_name.as_str()),
                    "{}",
                    result.tool_name.as_str()
                );
                return result.memory.command_process();
            }
        }
        assert!(std::time::Instant::now() < deadline, "no committed shell result {id}");
        pty_harness::read_master_for(master, Duration::from_millis(20));
    }
}

#[test]
fn committed_shell_outcome_wait_drains_post_marker_terminal_pressure() {
    let profile = terminal_acceptance::Profile::new("stop-commit-backpressure", None, false);
    let directory = profile.home().join(".trogonai-agent/sessions/pressure-session");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("session.json"), "{}").unwrap();
    let events = directory.join("events.jsonl");
    std::fs::write(&events, "").unwrap();
    let call = ToolCall::local(
        ToolCallId::new("pressure-stop").unwrap(),
        ToolName::new("shell").unwrap(),
        r#"{"action":"stop","session_id":"owned"}"#.to_owned(),
    );
    let result = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Success,
        r#"{"state":"stopped","backend":"captured","persistence":"process","output_terminal_safe":true,"output_delta":""}"#,
    );
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("stop owned work"), "stopped");
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    let frame = encode_frame(&Envelope {
        log_generation: EventIdentifier::from_bytes([1; 16]),
        seq: NonZeroU64::new(1).unwrap(),
        event_id: EventIdentifier::from_bytes([2; 16]),
        timestamp: UnixMillis::new(1),
        event: Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: Default::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(turn)),
        }),
    })
    .unwrap();
    let ready = directory.join("events.ready");
    std::fs::write(&ready, &frame).unwrap();
    let published_events = events.clone();
    let trogonai_harness_host_native::pty::Pty { master, slave } =
        trogonai_harness_host_native::pty::open_pty().expect("a real PTY is available");
    rustix::io::write(&slave, b"STOP_RESULT_MARKER").unwrap();
    let seen = pty_harness::read_master_until(&master, Duration::from_secs(5), |bytes| {
        pty_harness::contains(bytes, b"STOP_RESULT_MARKER")
    });
    assert!(pty_harness::contains(&seen, b"STOP_RESULT_MARKER"));
    let flags = rustix::fs::fcntl_getfl(&slave).unwrap();
    rustix::fs::fcntl_setfl(&slave, flags | rustix::fs::OFlags::NONBLOCK).unwrap();
    let mut filled = 0;
    loop {
        match rustix::io::write(&slave, &[b'x'; 4096]) {
            Ok(count) => {
                filled += count;
                assert!(filled < 8 * 1024 * 1024, "terminal pressure must be bounded");
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(rustix::io::Errno::AGAIN) => break,
            Err(error) => panic!("filling actual terminal output: {error}"),
        }
    }
    assert!(filled > 0);
    rustix::fs::fcntl_setfl(&slave, flags).unwrap();
    let publisher = std::thread::spawn(move || -> std::io::Result<()> {
        let mut output = std::fs::File::from(slave);
        output.write_all(&vec![b'y'; 128 * 1024])?;
        std::fs::rename(ready, events)
    });
    let observed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        persisted_shell_process_outcome(&profile, "pressure-stop", &master)
    }));
    pty_harness::read_master_until(&master, Duration::from_secs(5), |_| publisher.is_finished());
    drop(master);
    let published = publisher.join().expect("the owned publisher must finish");
    published.expect("the output tail precedes the real encoded commit");
    assert_eq!(std::fs::read_to_string(published_events).unwrap(), frame);
    let outcome = match observed {
        Ok(outcome) => outcome,
        Err(panic) => std::panic::resume_unwind(panic),
    };
    assert_ne!(outcome, Some(trogonai_harness_types::CommandProcessOutcome::TimedOut));
}

fn interrupted_shell_call(
    profile: &terminal_acceptance::Profile,
    id: &str,
) -> trogonai_harness_types::InterruptedHistoryTurn {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        for turn in profile.saved_turns() {
            if let HistoryTurn::Interrupted(turn) = turn
                && let Some(call) = turn.tool_call.as_ref()
                && call.id.as_str() == id
            {
                assert!(
                    trogonai_harness_types::command_tool::is_shell_tool(call.name.as_str()),
                    "{}",
                    call.name.as_str()
                );
                assert_eq!(
                    turn.terminal_reason,
                    trogonai_harness_types::InterruptedTerminalReason::Cancelled
                );
                return *turn;
            }
        }
        assert!(std::time::Instant::now() < deadline, "no interrupted shell call {id}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn shell_run_reply(
    id: &'static str,
    command: &'static str,
    tty: bool,
    yield_time_ms: u32,
    timeout_ms: Option<u32>,
) -> terminal_acceptance::Reply {
    let mut arguments = serde_json::json!({
        "action": "run", "profile": "clean", "command": command,
        "yield_time_ms": yield_time_ms,
    });
    if tty {
        arguments["tty"] = serde_json::json!(true);
    }
    if let Some(timeout) = timeout_ms {
        arguments["timeout_ms"] = serde_json::json!(timeout);
    }
    terminal_acceptance::Reply::Tool {
        id,
        name: "shell_session",
        arguments,
    }
}

const NONZERO_PAIR: &str = "sleep 0.1 & child=$!; printf '%s\\n' \"$$\" > nonzero-shell.pid; printf '%s\\n' \"$child\" > nonzero-child.pid; wait \"$child\"; exit 37";
const TIMEOUT_PAIR: &str = "sleep 300 & child=$!; printf '%s\\n' \"$$\" > timeout-shell.pid; printf '%s\\n' \"$child\" > timeout-child.pid; wait \"$child\"; printf 'continued' > after-timeout";
const SILENT_PAIR: &str = "sleep 300 & child=$!; printf '%s\\n' \"$$\" > silent-shell.pid; printf '%s\\n' \"$child\" > silent-child.pid; wait \"$child\"; printf 'continued' > after-stop";
const CANCEL_PAIR: &str = "sleep 300 & child=$!; printf '%s\\n' \"$$\" > cancel-shell.pid; printf '%s\\n' \"$child\" > cancel-child.pid; wait \"$child\"; printf 'continued' > after-cancel";

/// How long a whole turn that runs a real shell may take to reach the screen.
/// These turns take up to four seconds on a slow disk, too close to the five
/// that `until` allows.
const SHELL_TURN_BUDGET: Duration = Duration::from_secs(20);

fn registered_exit_and_timeout_matrix(test: &str, tty: bool) {
    let provider = terminal_acceptance::Provider::new(vec![
        shell_run_reply("outcome-nonzero", NONZERO_PAIR, tty, 5000, None),
        Reply::Text("TROGONAI_REGISTERED_NONZERO_COMPLETE"),
        shell_run_reply("outcome-timeout", TIMEOUT_PAIR, tty, 5000, Some(2500)),
        Reply::Text("TROGONAI_REGISTERED_TIMEOUT_COMPLETE"),
    ]);
    let profile = terminal_acceptance::Profile::new(test, Some(provider.url()), false);
    provider.retain_requests(&profile);
    allow_fixture_shells(&profile);
    let pty = AcceptancePty::start_with_watchdog(
        test,
        &profile,
        &["tui"],
        pty_harness::HOST_IDLE_ENVIRONMENT,
        SCENARIO_WATCHDOG,
    );
    let workspace = profile.home().join("workspace");
    pty.submit("Run the command that exits with status 37.");
    until_within(&pty, "TROGONAI_REGISTERED_NONZERO_COMPLETE", SHELL_TURN_BUDGET);
    let exited = shell_result(&provider, 1, "outcome-nonzero");
    if tty {
        assert_eq!(exited["backend"], "tty");
        assert_eq!(exited["persistence"], "session", "{exited}");
    } else {
        assert!(exited.get("session_id").is_none(), "{exited}");
        assert!(exited.get("backend").is_none(), "{exited}");
        assert!(exited.get("persistence").is_none(), "{exited}");
    }
    assert_eq!(exited["state"], "completed", "{exited}");
    assert_eq!(exited["exit_code"], 37, "{exited}");
    assert!(exited["error"].is_null(), "{exited}");
    recorded_shell_pair(&workspace, "nonzero").assert_gone();
    let remembered_exit = persisted_shell_process_outcome(&profile, "outcome-nonzero", &pty.master);
    assert_eq!(
        remembered_exit,
        Some(trogonai_harness_types::CommandProcessOutcome::Exited { code: 37 })
    );

    pty.submit("Run the silent command with an explicit finite 2500 ms deadline.");
    wait_for_shell_pair_pids(&workspace, "timeout", &pty.master);
    let timeout_pair = recorded_shell_pair(&workspace, "timeout");
    timeout_pair.assert_running();
    until_within(&pty, "TROGONAI_REGISTERED_TIMEOUT_COMPLETE", SHELL_TURN_BUDGET);
    let timed_out = shell_result(&provider, 3, "outcome-timeout");
    assert_eq!(timed_out["backend"], exited["backend"]);
    assert_eq!(
        timed_out["state"],
        if tty { "completed" } else { "stopped" },
        "{timed_out}"
    );
    assert_ne!(timed_out["exit_code"], 37, "{timed_out}");
    let error = timed_out["error"].as_str().expect("a timeout has an explicit cause");
    assert!(error.to_ascii_lowercase().contains("time"), "{timed_out}");
    if tty {
        assert_eq!(error, "TimeoutExpired", "{timed_out}");
    }
    timeout_pair.assert_gone();
    assert!(!workspace.join("after-timeout").exists());
    let remembered_timeout = persisted_shell_process_outcome(&profile, "outcome-timeout", &pty.master);
    assert_eq!(
        remembered_timeout,
        Some(trogonai_harness_types::CommandProcessOutcome::TimedOut),
        "the actual deadline must remain distinct in durable tool metadata: {remembered_timeout:?}"
    );
    pty.exit_within(EXIT_BUDGET);
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_default_capture_distinguishes_nonzero_from_timeout_and_releases_jobs() {
    const TEST: &str = "registered_shell_default_capture_distinguishes_nonzero_from_timeout_and_releases_jobs";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_exit_and_timeout_matrix(TEST, false);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_tty_distinguishes_nonzero_from_timeout_and_releases_jobs() {
    const TEST: &str = "registered_shell_tty_distinguishes_nonzero_from_timeout_and_releases_jobs";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_exit_and_timeout_matrix(TEST, true);
}

fn registered_silent_and_stop_matrix(test: &str, tty: bool) {
    let provider = terminal_acceptance::Provider::new(vec![
        shell_run_reply("outcome-silent", SILENT_PAIR, tty, 100, None),
        Reply::Text("TROGONAI_REGISTERED_SILENT_RUNNING"),
        Reply::ToolFor {
            id: "outcome-observe",
            name: "shell",
            arguments_for: |session| serde_json::json!({"action":"interact", "session_id":session, "yield_time_ms":5000}),
        },
        Reply::Text("TROGONAI_REGISTERED_SILENT_OBSERVED"),
        Reply::ToolFor {
            id: "outcome-stop",
            name: "shell",
            arguments_for: |session| serde_json::json!({"action":"stop", "session_id":session}),
        },
        Reply::Text("TROGONAI_REGISTERED_SILENT_STOPPED"),
    ]);
    let profile = terminal_acceptance::Profile::new(test, Some(provider.url()), false);
    provider.retain_requests(&profile);
    allow_fixture_shells(&profile);
    let pty = AcceptancePty::start_with_watchdog(
        test,
        &profile,
        &["tui"],
        pty_harness::HOST_IDLE_ENVIRONMENT,
        SCENARIO_WATCHDOG,
    );
    let workspace = profile.home().join("workspace");
    pty.submit("Run the silent job with no command deadline; retain its owned handle.");
    pty.until("TROGONAI_REGISTERED_SILENT_RUNNING");
    let started = shell_result(&provider, 1, "outcome-silent");
    assert_eq!(started["backend"], if tty { "tty" } else { "captured" });
    assert_eq!(started["state"], "running", "{started}");
    assert_eq!(started["output_delta"], "", "{started}");
    assert!(started["error"].is_null(), "{started}");
    assert!(started["exit_code"].is_null(), "{started}");
    let session = started["session_id"].as_str().expect("owned running handle").to_owned();
    let pair = recorded_shell_pair(&workspace, "silent");
    pair.assert_running();
    provider.bind_session(&session);
    pty.submit("Observe the silent job without setting a command deadline or stopping it.");
    until_within(&pty, "TROGONAI_REGISTERED_SILENT_OBSERVED", Duration::from_secs(12));
    let observed = shell_result(&provider, 3, "outcome-observe");
    assert_eq!(observed["session_id"], session);
    assert_eq!(observed["state"], "running", "{observed}");
    assert_eq!(observed["output_delta"], "", "{observed}");
    assert!(observed["error"].is_null(), "{observed}");
    pair.assert_running();
    assert!(!workspace.join("after-stop").exists());
    assert_eq!(
        persisted_shell_process_outcome(&profile, "outcome-observe", &pty.master),
        None
    );
    pty.submit("Explicitly stop the owned job now.");
    pty.until("TROGONAI_REGISTERED_SILENT_STOPPED");
    let stopped = shell_result(&provider, 5, "outcome-stop");
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    assert_ne!(stopped["error"], serde_json::json!("TimeoutExpired"), "{stopped}");
    pair.assert_gone();
    assert!(!workspace.join("after-stop").exists());
    assert_ne!(
        persisted_shell_process_outcome(&profile, "outcome-stop", &pty.master),
        Some(trogonai_harness_types::CommandProcessOutcome::TimedOut)
    );
    pty.exit_within(EXIT_BUDGET);
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_default_capture_keeps_silent_observation_distinct_from_stop() {
    const TEST: &str = "registered_shell_default_capture_keeps_silent_observation_distinct_from_stop";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_silent_and_stop_matrix(TEST, false);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_tty_keeps_silent_observation_distinct_from_stop() {
    const TEST: &str = "registered_shell_tty_keeps_silent_observation_distinct_from_stop";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_silent_and_stop_matrix(TEST, true);
}

fn wait_for_active_shell_pair_pids(pty: &mut AcceptancePty, workspace: &Path, scenario_deadline: std::time::Instant) {
    loop {
        let status = pty
            .shepherd
            .child
            .try_wait()
            .expect("the native owner remains observable before active cancellation");
        assert!(
            status.is_none(),
            "the native owner exited before the cancel shell was ready: {status:?}"
        );
        let remaining = scenario_deadline.saturating_duration_since(std::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "the cancel shell and child must publish their PIDs within the existing scenario watchdog"
        );
        if ["shell", "child"].iter().all(|kind| {
            std::fs::read_to_string(workspace.join(format!("cancel-{kind}.pid")))
                .ok()
                .and_then(|pid| pid.trim().parse::<u32>().ok())
                .is_some()
        }) {
            return;
        }
        pty_harness::read_master_for(&pty.master, remaining.min(Duration::from_millis(20)));
    }
}

fn registered_active_cancellation_matrix(test: &str, tty: bool) {
    registered_active_cancellation_with_startup(test, tty, CANCEL_PAIR, false);
}

fn registered_active_cancellation_with_startup(test: &str, tty: bool, command: &'static str, delayed_startup: bool) {
    let provider = terminal_acceptance::Provider::new(vec![
        shell_run_reply("outcome-cancel", command, tty, 30000, None),
        Reply::Text("TROGONAI_REGISTERED_CANCEL_RECOVERED"),
    ]);
    let profile = terminal_acceptance::Profile::new(
        if tty {
            "registered-active-tty-cancel"
        } else {
            "registered-active-cancel"
        },
        Some(provider.url()),
        false,
    );
    provider.retain_requests(&profile);
    allow_fixture_shells(&profile);
    let mut pty = AcceptancePty::start_with_watchdog(test, &profile, &["tui"], &[], SCENARIO_WATCHDOG);
    let scenario_deadline = pty.deadline();
    let workspace = profile.home().join("workspace");
    pty.submit("Run the silent command without a deadline; I will cancel this active tool call.");
    if delayed_startup {
        while !workspace.join("cancel-startup-ready").is_file() {
            let status = pty
                .shepherd
                .child
                .try_wait()
                .expect("the native owner remains observable during shell startup");
            assert!(
                status.is_none(),
                "the native owner exited before shell startup: {status:?}"
            );
            let remaining = scenario_deadline.saturating_duration_since(std::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "the real shell must start within the existing scenario watchdog"
            );
            pty_harness::read_master_for(&pty.master, remaining.min(Duration::from_millis(20)));
        }
        assert!(!workspace.join("cancel-shell.pid").exists());
        assert!(!workspace.join("cancel-child.pid").exists());
        std::fs::write(workspace.join("cancel-startup-release"), b"release")
            .expect("the test releases the real shell's delayed PID publication");
    }
    wait_for_active_shell_pair_pids(&mut pty, &workspace, scenario_deadline);
    let pair = recorded_shell_pair(&workspace, "cancel");
    pair.assert_running();
    assert_eq!(
        provider.request_count(),
        1,
        "the actual registered tool is still in flight"
    );
    pty_harness::send_ctrl_c(&pty.master);
    pair.assert_gone_while_draining(&pty);
    assert!(!workspace.join("after-cancel").exists());
    pty_harness::read_master_for(&pty.master, Duration::from_millis(250));
    pty.submit("Complete the next turn and report the prior cancellation accurately.");
    pty.until("TROGONAI_REGISTERED_CANCEL_RECOVERED");
    let cancelled = pty_harness::tool_result(&provider.request(1), "outcome-cancel");
    assert_eq!(cancelled, trogonai_harness_session::turn::INTERRUPTED_TOOL_OUTPUT);
    assert!(!cancelled.contains("TimeoutExpired"), "{cancelled}");
    // The next turn may still be landing in the saved session.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !interrupted_turn_was_cancelled(&profile) {
        assert!(
            std::time::Instant::now() < deadline,
            "the native turn records cancellation"
        );
        pty_harness::read_master_for(&pty.master, Duration::from_millis(20));
    }
    assert_eq!(
        provider.request_count(),
        2,
        "cancellation must not silently retry the command"
    );
    pty.exit_within(EXIT_BUDGET);
    pair.assert_gone();
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_active_capture_cancellation_releases_jobs_before_the_next_turn() {
    const TEST: &str = "registered_shell_active_capture_cancellation_releases_jobs_before_the_next_turn";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_active_cancellation_matrix(TEST, false);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_active_tty_cancellation_releases_jobs_before_the_next_turn() {
    const TEST: &str = "registered_shell_active_tty_cancellation_releases_jobs_before_the_next_turn";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_active_cancellation_matrix(TEST, true);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_active_capture_cancellation_handles_delayed_pid_publication() {
    const TEST: &str = "registered_shell_active_capture_cancellation_handles_delayed_pid_publication";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    const DELAYED_CANCEL_PAIR: &str = "printf ready > cancel-startup-ready; while ! test -f cancel-startup-release; do sleep 0.02; done; sleep 6; sleep 300 & child=$!; printf '%s\\n' \"$$\" > cancel-shell.pid; printf '%s\\n' \"$child\" > cancel-child.pid; wait \"$child\"; printf 'continued' > after-cancel";
    registered_active_cancellation_with_startup(TEST, false, DELAYED_CANCEL_PAIR, true);
}

fn registered_published_wait_cancellation_matrix(test: &str, tty: bool) {
    let provider = terminal_acceptance::Provider::new(vec![
        shell_run_reply("outcome-published", SILENT_PAIR, tty, 100, None),
        Reply::Text("TROGONAI_REGISTERED_WAIT_OWNER_READY"),
        Reply::ToolFor {
            id: "outcome-wait-cancel",
            name: "shell",
            arguments_for: |session| {
                serde_json::json!({
                    "action": "interact", "session_id": session, "yield_time_ms": 30000,
                })
            },
        },
        Reply::ToolFor {
            id: "outcome-post-wait-stop",
            name: "shell",
            arguments_for: |session| {
                serde_json::json!({
                    "action": "stop", "session_id": session,
                })
            },
        },
        Reply::Text("TROGONAI_REGISTERED_WAIT_OWNER_STOPPED"),
    ]);
    let profile = terminal_acceptance::Profile::new(
        if tty {
            "registered-tty-wait-cancel"
        } else {
            "registered-captured-wait-cancel"
        },
        Some(provider.url()),
        false,
    );
    provider.retain_requests(&profile);
    allow_fixture_shells(&profile);
    let trace = profile.home().join("published-wait-trace.internal.trogonai.md");
    let environment = [
        ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "500"),
        ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().expect("native trace path")),
        ("TROGONAI_AGENT_TRACE_SCOPES", "tool"),
    ];
    let mut pty = AcceptancePty::start_with_watchdog(test, &profile, &["tui"], &environment, SCENARIO_WATCHDOG);
    let workspace = profile.home().join("workspace");
    pty.submit("Run the silent job without a deadline and return its owned handle.");
    pty.until("TROGONAI_REGISTERED_WAIT_OWNER_READY");
    let started = shell_result(&provider, 1, "outcome-published");
    assert_eq!(started["backend"], if tty { "tty" } else { "captured" });
    assert_eq!(started["state"], "running", "{started}");
    let session = started["session_id"]
        .as_str()
        .expect("published owned handle")
        .to_owned();
    let pair = recorded_shell_pair(&workspace, "silent");
    pair.assert_running();
    provider.bind_session(&session);

    const WAIT_PROMPT: &str = "Observe the published job; I will cancel this observation without stopping it.";
    pty.submit(WAIT_PROMPT);
    pty.wait_until(
        "the native tool executor must admit this exact observation before cancellation",
        || {
            std::fs::read_to_string(&trace).is_ok_and(|trace| {
                trace.lines().any(|line| {
                    line.contains("[tool]")
                        && line.contains("event=execution_start")
                        && line.contains("call_id=outcome-wait-cancel name=shell")
                })
            })
        },
    );
    assert_eq!(
        provider.request_count(),
        3,
        "the registered observation remains in flight"
    );
    pair.assert_running();
    pty_harness::send_ctrl_c(&pty.master);
    pty.wait_until("the cancelled observation must settle", || {
        interrupted_turn_was_cancelled(&profile)
    });
    pair.assert_running();
    assert!(!workspace.join("after-stop").exists());
    assert_eq!(
        provider.request_count(),
        3,
        "cancellation must not retry or finish the turn as an answer"
    );
    assert!(
        pty.shepherd
            .child
            .try_wait()
            .expect("native TUI remains observable")
            .is_none(),
        "cancelling an observation must retain its owning TUI"
    );

    pty.submit("Now explicitly stop that same owned job.");
    pty.until("TROGONAI_REGISTERED_WAIT_OWNER_STOPPED");
    let cancelled = pty_harness::tool_result(&provider.request(3), "outcome-wait-cancel");
    assert_eq!(cancelled, trogonai_harness_session::turn::INTERRUPTED_TOOL_OUTPUT);
    assert!(!cancelled.contains("TimeoutExpired"), "{cancelled}");
    let interrupted = interrupted_shell_call(&profile, "outcome-wait-cancel");
    let call = interrupted
        .tool_call
        .as_ref()
        .expect("the exact in-flight call is retained");
    let arguments: serde_json::Value =
        serde_json::from_str(&call.arguments_json).expect("retained native shell arguments");
    assert_eq!(arguments["action"], "interact");
    assert_eq!(arguments["session_id"], session);
    assert!(
        interrupted
            .execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .filter(|result| result.call.as_str() == "outcome-wait-cancel")
            .all(|result| result.memory.command_process()
                != Some(trogonai_harness_types::CommandProcessOutcome::TimedOut)),
        "cancelling an observation must not claim that the owned command timed out"
    );
    let stopped = shell_result(&provider, 4, "outcome-post-wait-stop");
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    assert_ne!(
        persisted_shell_process_outcome(&profile, "outcome-post-wait-stop", &pty.master),
        Some(trogonai_harness_types::CommandProcessOutcome::TimedOut)
    );
    pair.assert_gone();
    assert!(!workspace.join("after-stop").exists());
    assert_eq!(
        provider.request_count(),
        5,
        "only the requested stop proceeds after cancellation"
    );
    pty.exit_within(EXIT_BUDGET);
    pair.assert_gone();
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_captured_wait_cancellation_retains_the_published_job_until_stop() {
    const TEST: &str = "registered_shell_captured_wait_cancellation_retains_the_published_job_until_stop";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_published_wait_cancellation_matrix(TEST, false);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_tty_wait_cancellation_retains_the_published_job_until_stop() {
    const TEST: &str = "registered_shell_tty_wait_cancellation_retains_the_published_job_until_stop";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_published_wait_cancellation_matrix(TEST, true);
}

struct LeaseReadBarrier(std::path::PathBuf);

impl LeaseReadBarrier {
    fn release(&self) {
        std::fs::write(&self.0, b"read").expect("the fixture releases its owned reader");
    }
}

impl Drop for LeaseReadBarrier {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.0, b"read");
    }
}

fn lease_write_arguments(session: &str) -> serde_json::Value {
    serde_json::json!({
        "action": "interact", "session_id": session,
        "chars": "x".repeat(trogonai_harness_terminal::limits::MAX_WRITE_BYTES), "yield_time_ms": 0,
    })
}

fn actual_terminal_record(
    profile: &terminal_acceptance::Profile,
    session: &str,
) -> trogonai_harness_terminal::store::RecordWire {
    let owner = profile.only_session_id();
    let path = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(&owner)
        .join(format!("terminal/state/record-{session}.json"));
    let record: trogonai_harness_terminal::store::RecordWire =
        serde_json::from_slice(&std::fs::read(path).expect("the native terminal retains its record"))
            .expect("the actual native terminal record uses its public wire codec");
    assert_eq!(record.session_id.as_str(), session);
    assert_eq!(record.owner_session_id.as_str(), owner);
    record
}

fn wait_for_fixture_marker(pty: &AcceptancePty, marker: &Path) {
    pty.wait_until(
        &format!("native reader milestone missing: {}", marker.display()),
        || marker.is_file(),
    );
}

fn wait_for_agent_write_admission(
    pty: &mut AcceptancePty,
    profile: &terminal_acceptance::Profile,
    session: &str,
    scenario_deadline: std::time::Instant,
) {
    loop {
        let status = pty
            .shepherd
            .child
            .try_wait()
            .expect("the native owner remains observable");
        assert!(
            status.is_none(),
            "the native owner exited before write admission: {status:?}"
        );
        assert!(
            std::time::Instant::now() < scenario_deadline,
            "agent input must be admitted within the existing scenario watchdog"
        );
        if actual_terminal_record(profile, session).attention.write_lease()
            == trogonai_harness_terminal::attention::WriteLease::Agent
        {
            return;
        }
        pty_harness::read_master_for(&pty.master, Duration::from_millis(20));
    }
}

fn delayed_lease_write_arguments(session: &str) -> serde_json::Value {
    eprintln!("lease fixture: delaying the provider response before write admission");
    std::thread::sleep(Duration::from_secs(6));
    eprintln!("lease fixture: releasing the delayed provider response");
    lease_write_arguments(session)
}

fn registered_tty_write_lease_matrix(test: &str, cancel: bool) {
    registered_tty_write_lease_matrix_with_arguments(test, cancel, lease_write_arguments);
}

fn registered_tty_write_lease_matrix_with_arguments(
    test: &str,
    cancel: bool,
    write_arguments: fn(&str) -> serde_json::Value,
) {
    let preflight = lease_write_arguments("preflight-owned-session");
    let decoded = trogonai_harness_tools::shell::try_decode(&preflight)
        .expect("the actual shell decoder admits the bounded payload");
    trogonai_harness_tools::shell::validate(&decoded).expect("the payload satisfies the shipped shell field limits");
    assert_eq!(
        decoded.chars.as_deref().expect("payload").len(),
        trogonai_harness_terminal::limits::MAX_WRITE_BYTES
    );
    assert!(
        serde_json::to_vec(&preflight).expect("arguments JSON").len()
            < trogonai_harness_terminal::limits::MAX_HOST_FRAME_BYTES
    );

    const COMMAND: &str = r#"exec 3<&0; stty -icanon -echo min 1 time 0; (dd bs=1 count=1 2>/dev/null > lease.payload; printf ready > lease.write-started; while [ ! -f lease.allow-remaining ]; do sleep 0.02; done; head -c 65535 >> lease.payload; printf done > lease.write-drained; exec sleep 300) <&3 & child=$!; printf '%s\n' "$$" > lease-shell.pid; printf '%s\n' "$child" > lease-child.pid; printf 'TROGONAI_LEASE_READER_READY\n'; wait "$child"; printf continued > after-lease-stop"#;
    let mut replies = vec![
        shell_run_reply("lease-run", COMMAND, true, 100, None),
        Reply::Text("TROGONAI_LEASE_STARTED"),
        Reply::ToolFor {
            id: "lease-write",
            name: "shell_session",
            arguments_for: write_arguments,
        },
    ];
    if !cancel {
        replies.push(Reply::Text("TROGONAI_LEASE_WRITE_COMPLETE"));
    }
    replies.extend([
        Reply::ToolFor {
            id: "lease-stop",
            name: "shell",
            arguments_for: |session| serde_json::json!({"action":"stop", "session_id":session}),
        },
        Reply::Text("TROGONAI_LEASE_STOPPED"),
    ]);
    let provider = terminal_acceptance::Provider::new(replies);
    let profile = terminal_acceptance::Profile::new(test, Some(provider.url()), false);
    provider.retain_requests(&profile);
    allow_fixture_shells(&profile);
    let workspace = profile.home().join("workspace");
    let barrier = LeaseReadBarrier(workspace.join("lease.allow-remaining"));
    let trace = profile.home().join("lease-worker-trace.internal.trogonai.md");
    let mut pty = AcceptancePty::start_with_watchdog(
        test,
        &profile,
        &["tui"],
        &[
            ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().expect("fixture trace path")),
            ("TROGONAI_AGENT_TRACE_SCOPES", "worker"),
            ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "500"),
        ],
        SCENARIO_WATCHDOG,
    );
    let scenario_deadline = pty.deadline();
    pty.submit("Start the owned TTY reader without a command deadline.");
    pty.until("TROGONAI_LEASE_STARTED");
    let started = shell_result(&provider, 1, "lease-run");
    assert_eq!(started["state"], "running");
    assert_eq!(started["backend"], "tty");
    let session = started["session_id"].as_str().expect("retained TTY handle").to_owned();
    let pair = recorded_shell_pair(&workspace, "lease");
    pair.assert_running();
    provider.bind_session(&session);
    assert_eq!(
        actual_terminal_record(&profile, &session).attention.write_lease(),
        WriteLease::None
    );

    assert!(
        !workspace.join("lease.write-started").exists(),
        "the reader must wait for actual input before publishing its first-byte milestone"
    );
    assert!(!workspace.join("lease.write-drained").exists());
    pty.submit("Send the bounded payload to the existing TTY reader.");
    wait_for_agent_write_admission(&mut pty, &profile, &session, scenario_deadline);
    wait_for_fixture_marker(&pty, &workspace.join("lease.write-started"));
    assert_eq!(
        std::fs::read(workspace.join("lease.payload")).expect("actual first byte"),
        b"x"
    );
    assert_eq!(
        actual_terminal_record(&profile, &session).attention.write_lease(),
        WriteLease::Agent
    );
    assert_eq!(provider.request_count(), 3, "the actual write is still in flight");
    pair.assert_running();
    if cancel {
        pty_harness::send_ctrl_c(&pty.master);
        loop {
            if std::fs::read_to_string(&trace).is_ok_and(|trace| trace.contains("cancel requested processing=true")) {
                break;
            }
            assert!(
                std::time::Instant::now() < scenario_deadline,
                "the native owner must actually request cancellation"
            );
            pty_harness::read_master_for(&pty.master, Duration::from_millis(20));
        }
    }
    barrier.release();
    if cancel {
        while !interrupted_turn_was_cancelled(&profile) {
            assert!(
                std::time::Instant::now() < scenario_deadline,
                "the cancelled write must settle"
            );
            pty_harness::read_master_for(&pty.master, Duration::from_millis(20));
        }
        interrupted_shell_call(&profile, "lease-write");
        assert_eq!(provider.request_count(), 3);
    } else {
        wait_for_fixture_marker(&pty, &workspace.join("lease.write-drained"));
        assert_eq!(
            std::fs::read(workspace.join("lease.payload")).expect("actual bounded payload"),
            vec![b'x'; trogonai_harness_terminal::limits::MAX_WRITE_BYTES]
        );
        pty.until("TROGONAI_LEASE_WRITE_COMPLETE");
        assert_eq!(
            shell_result(&provider, 3, "lease-write")["accepted_bytes"],
            trogonai_harness_terminal::limits::MAX_WRITE_BYTES
        );
    }
    pair.assert_running();
    let released_lease = actual_terminal_record(&profile, &session).attention.write_lease();

    pty.submit("Explicitly stop the retained TTY job now.");
    pty.until("TROGONAI_LEASE_STOPPED");
    let stop_request = if cancel { 4 } else { 5 };
    assert_eq!(shell_result(&provider, stop_request, "lease-stop")["state"], "stopped");
    pair.assert_gone();
    assert!(!workspace.join("after-lease-stop").exists());
    if cancel {
        let accepted_prefix = std::fs::read(workspace.join("lease.payload"))
            .expect("the stopped reader retains its actual accepted prefix");
        assert!((1..=trogonai_harness_terminal::limits::MAX_WRITE_BYTES).contains(&accepted_prefix.len()));
        assert!(accepted_prefix.iter().all(|byte| *byte == b'x'));
        assert_eq!(
            pty_harness::tool_result(&provider.request(3), "lease-write"),
            trogonai_harness_session::turn::INTERRUPTED_TOOL_OUTPUT
        );
    }
    pty.exit_within(EXIT_BUDGET);
    pair.assert_gone();
    terminal_acceptance::persist_requests(&profile, &provider);
    assert_eq!(
        released_lease,
        WriteLease::None,
        "the input lease must be released before any later explicit stop or owner teardown"
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_tty_completed_input_releases_the_agent_write_lease() {
    const TEST: &str = "registered_shell_tty_completed_input_releases_the_agent_write_lease";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_tty_write_lease_matrix(TEST, false);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_tty_cancelled_input_releases_the_agent_write_lease() {
    const TEST: &str = "registered_shell_tty_cancelled_input_releases_the_agent_write_lease";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_tty_write_lease_matrix(TEST, true);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn registered_shell_tty_write_lease_handles_delayed_provider_admission() {
    const TEST: &str = "registered_shell_tty_write_lease_handles_delayed_provider_admission";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    registered_tty_write_lease_matrix_with_arguments(TEST, false, delayed_lease_write_arguments);
}
