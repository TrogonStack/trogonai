//! Release-binary process/PTY tests for the real `trogonai-tui` binary.
//!
//! Coverage for input, resize, terminal ownership, cancellation, and cleanup. Panic scenarios
//! invoke the actual CLI entry in a fresh test process with abort semantics, without shipping a
//! deliberate panic trigger.
//!
//! `CARGO_BIN_EXE_trogonai-tui` resolves to whichever profile *this test binary* was
//! built in, not necessarily a release build of `trogonai-tui` itself: a plain
//! `cargo test` spawns the debug `trogonai-tui`, and only `cargo test --release`
//! spawns the release one. The PTY-facing behavior under test (raw mode,
//! resize handling, the ctrl-c gesture, terminal handoff) does not depend on
//! optimization level, but the tier-B gate that runs this file should invoke
//! it with `--release` so "release-binary" is not just a name.
//!
//! Acquiring a controlling terminal (`setsid` + `TIOCSCTTY`) is process-wide,
//! not thread-local, so it cannot happen inside the shared `cargo test`
//! process without corrupting whichever other test runs concurrently. Each
//! test here re-execs this same test binary (`std::env::current_exe()`,
//! filtered back in by `--exact` on its own fully qualified name) with an
//! env var marking the re-exec, diverting the fresh process into a
//! "shepherd" body that becomes session leader, calls
//! `trogonai_harness_host_native::launcher_tail::run_launcher_tail` to hand the real `trogonai`
//! binary the pty exactly the way `trogonai-harness-cli`'s own native launcher will, and
//! then does whatever that test needs. This mirrors the pattern in
//! `trogonai_harness_host_native::launcher_tail`'s own test
//! (`a_launcher_tail_hands_a_real_command_the_terminal_it_prepared`).
//!
//! One ordering rule carries over from that test: the pty master has to be
//! drained while the shepherd runs, never only after it has been waited
//! on. On Darwin a session leader's exit blocks in `ttywait` until its
//! controlling terminal's output queue is empty, so a test that waits for
//! the shepherd before reading the master deadlocks against it, and a
//! watchdog cannot rescue a process that is already inside exit. That is
//! what an earlier probe here, and the `launcher_tail` test before it was
//! fixed, ran into. Whether the dance completes at all is still
//! environment-dependent, so [`SKIP_ENV`], set deliberately,
//! skips every test below instead of attempting it; otherwise every test
//! runs for real, bounded by a watchdog that kills the whole process group
//! and fails the test loudly rather than hanging the suite.
//!
//! A test function that returns early without panicking still counts as
//! **passed** to libtest, so a runtime-only skip would be indistinguishable
//! in a `test result:` summary line from five real pty runs -- a floor of 5
//! passed satisfied equally by 5 skips. `../build.rs` mirrors [`SKIP_ENV`]
//! into a `--cfg trogonai_skip_release_pty_tests` flag at build time, and each
//! test below is `#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "..")]`, so
//! a skip lands in libtest's own ignored column instead, honest in every
//! runner including a bare `cargo test` nobody wrapped. [`skip_if_unsupported`]
//! itself stays as a runtime fallback for the case where this binary was
//! built with the variable unset but is later run with it set (no rebuild in
//! between): that path still returns early and still counts as passed, but
//! it prints why, and is not the mechanism this suite's gate relies on.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_executor::block_on;
use rustix::fd::OwnedFd;
use rustix::fs::{self as rustix_fs, Mode as RustixMode, OFlags};
use rustix::pty::ptsname;
use rustix::termios::LocalModes;
use trogonai_harness_host::Entropy as _;
use trogonai_harness_host::foreground_child::{ForegroundChild, ForegroundRace, ForegroundTerm};
use trogonai_harness_host::process::Command;
use trogonai_harness_host::terminal_session::TerminalSize;
use trogonai_harness_host_native::launcher_tail::run_launcher_tail;
use trogonai_harness_host_native::pty::{self, Pty};
use trogonai_harness_terminal::attention::ActorRole;
use trogonai_harness_terminal::authority::{
    AllowedControls, AuthorityClaim, Principal, TerminalLifetime, TransportRole,
};
use trogonai_harness_terminal::operation::{AuthorityPreparation, ProofSource, mint_start_persistence};
use trogonai_harness_terminal::text::AuthorityText;
use trogonai_harness_types::SessionId;

#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

#[path = "../../trogonai-harness-cli/tests/support/mcp_acceptance.rs"]
mod mcp_acceptance_tests;
use mcp_acceptance_tests as mcp_acceptance;

#[path = "../../trogonai-harness-cli/tests/support/prompt_vt.rs"]
mod prompt_vt_tests;
use futures_util::FutureExt as _;
use prompt_vt_tests as prompt_vt;
use std::io::{BufRead, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt as _, PermissionsExt};
use std::os::unix::process::ExitStatusExt as _;
use terminal_acceptance::Reply;
use trogonai_harness_host::background_process::BackgroundProcesses as _;
use trogonai_harness_host::terminal_mode::TerminalMode as _;
use trogonai_harness_terminal::attention::WriteLease;
use trogonai_harness_terminal::request::{ActionRequest, CloseRequest, StartWait};
use trogonai_harness_terminal::result::{ActionOutcome, ActionResult};
use trogonai_harness_types::process_token::TokenMatch;

#[path = "../../trogonai-harness-cli/tests/support/stale_tool_scenarios.rs"]
mod stale_tool_scenarios;

#[path = "../../trogonai-harness-cli/tests/support/turn_guidance.rs"]
mod turn_guidance;

/// Set to `1` to turn a hang or failure acquiring a controlling terminal
/// into a printed skip instead of a loud failure.
const SKIP_ENV: &str = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS";

/// Marks a re-exec'd child: presence alone diverts that test's own body into
/// its shepherd half instead of the outer driver half. `--exact` already
/// scopes a re-exec down to the one test that spawned it, so this needs no
/// value beyond "set."
const CHILD_MARKER_VAR: &str = "TROGONAI_AGENT_RELEASE_PTY_TEST_CHILD";

/// A hang guard for one wait on something the child will produce: its first
/// frame, a prompt, a provider request, its exit. It is not a latency limit.
/// A fresh profile's startup makes durable (fsynced) writes, and on a shared
/// box with a busy copy-on-write disk those alone have stalled `trogonai ask`
/// for over 10 s before its first output. Waits that read the PTY end as soon
/// as the child closes its terminal, so a crash still fails fast. A test that
/// asserts a real time limit names its own budget.
const CHILD_TIMEOUT: Duration = Duration::from_secs(60);
/// A hang guard for a whole multi-turn workflow (several prompts, approvals
/// and provider turns), shorter than [`WATCHDOG`] so the test reports which
/// step stalled before the watchdog kills it.
const WORKFLOW_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the outer side gives a whole re-exec'd dance, shutdown included,
/// before it kills the shepherd's process group outright, so a hang fails the
/// test instead of blocking the suite forever. It outlasts several
/// [`CHILD_TIMEOUT`] waits, so a test's own assertion reports a stall first.
const WATCHDOG: Duration = Duration::from_secs(180);

const DIAGNOSTICS_ENV: &str = "TROGONAI_AGENT_RELEASE_PTY_DIAGNOSTIC_LOG";

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The opt-in diagnostic log is named through the process environment by the person running the suite, and a test has no injected environment to read it from."
    )
)]
fn diagnostic(event: &str, detail: impl std::fmt::Debug) {
    let Some(path) = std::env::var_os(DIAGNOSTICS_ENV) else {
        return;
    };
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let now = Instant::now();
    let elapsed = now.saturating_duration_since(*START.get_or_init(|| now));
    if let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
    {
        let line = format!(
            "monotonic={now:?} elapsed_us={} pid={} pgid={} thread={:?} event={event} detail={detail:?}\n",
            elapsed.as_micros(),
            std::process::id(),
            rustix::process::getpgrp().as_raw_pid(),
            std::thread::current().id(),
        );
        let _ = log.write_all(line.as_bytes());
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The opt-in diagnostic log is named through the process environment by the person running the suite, and a test has no injected environment to read it from."
    )
)]
fn diagnostic_process(event: &str, pid: u32) {
    if std::env::var_os(DIAGNOSTICS_ENV).is_none() {
        return;
    }
    let group =
        rustix::process::Pid::from_raw(i32::try_from(pid).unwrap_or(0)).map(|pid| rustix::process::getpgid(Some(pid)));
    diagnostic(event, (pid, group));
}

/// Printed to the shepherd's own standard error once `run_launcher_tail` has
/// handed the real `trogonai-tui` binary the terminal, with its pid appended. Reading
/// this back is what tells a shepherd that genuinely ran the dance apart
/// from a `--exact` filter that matched nothing and exited `0` regardless.
const SPAWNED_SENTINEL: &str = "trogonai-release-pty-test-spawned pid=";

/// Runtime fallback for a test that needs a real controlling terminal:
/// prints why and returns whether the caller should return early. The
/// primary skip mechanism is the build-time `#[cfg_attr(trogonai_skip_release_pty_tests,
/// ignore = "..")]` on each test below (see the module doc comment and
/// `../build.rs`), which keeps a skip out of libtest's passed count
/// entirely; this only fires if the binary was built with [`SKIP_ENV`]
/// unset but is later run with it set, without a rebuild in between.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The runtime skip follows `TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS` as the person running the suite set it, and a test has no injected environment to read it from."
    )
)]
fn skip_if_unsupported(test_name: &str) -> bool {
    if std::env::var(SKIP_ENV).is_ok_and(|value| value == "1") {
        eprintln!(
            "SKIPPED: {test_name} needs a real controlling terminal. Verified in this \
             sandbox before this suite was written: trogonai_harness_host_native::launcher_tail's own \
             ignored test (a_launcher_tail_hands_a_real_command_the_terminal_it_prepared) \
             hangs past its own watchdog acquiring one, and running the real trogonai-agent tui binary \
             directly under a from-scratch pty with setsid, outside cargo and \
             run_launcher_tail entirely, also hung indefinitely until killed by hand. \
             {SKIP_ENV}=1 was set, so this test did not attempt the dance. Run without it on \
             a machine with a real controlling terminal to verify this by hand."
        );
        true
    } else {
        false
    }
}

/// A disposable `$HOME`, removed when dropped.
///
/// Every shepherd gets its own `HOME` so `trogonai` never touches a real
/// developer's `~/.trogonai-agent`: `trogonai_harness_config::paths::ConfigPaths::discover` reads
/// `HOME`, and `trogonai_harness_types::Profile::in_home` puts the profile at exactly
/// `$HOME/.trogonai-agent`. No `tempfile` crate exists in this workspace, so this
/// mirrors `trogonai_harness_host_native::scratch::TempTree`'s own hand-rolled pattern.
struct TempHome {
    path: PathBuf,
}

static TEMP_HOME_ORDINAL: AtomicU64 = AtomicU64::new(0);

impl TempHome {
    fn create(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the system clock is after 1970")
            .as_nanos();
        let ordinal = TEMP_HOME_ORDINAL.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("trogonai-release-pty-{label}-{stamp}-{ordinal}"));
        std::fs::create_dir_all(&path).expect("a fresh temp directory can always be created");
        // Darwin's `/tmp` (and often `temp_dir()`) reaches through a symlink.
        // The durable-host path opens `$HOME` with `open_private_dir`, which
        // walks `O_NOFOLLOW`, so a HOME that still names the symlink never
        // binds a socket. Resolve after create, matching the
        // `trogonai_harness_host_native::private_state` scratch-tree tests.
        let path = path.canonicalize().expect("the scratch home was just created");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A re-exec'd shepherd process, plus what watches it.
struct Shepherd {
    child: std::process::Child,
    stderr_buffer: Arc<Mutex<String>>,
    _stderr_reader: std::thread::JoinHandle<()>,
    _watchdog: std::thread::JoinHandle<()>,
}

/// Re-execs this test binary, filtered back to `this_test_name` alone, with
/// [`CHILD_MARKER_VAR`] set so it diverts into its own shepherd body, its
/// standard output wired to `slave`, and `HOME` pointed at `home`.
fn spawn_shepherd(this_test_name: &str, home: &Path, slave: OwnedFd) -> Shepherd {
    spawn_shepherd_with_args(this_test_name, home, slave, None)
}

fn spawn_shepherd_with_args(this_test_name: &str, home: &Path, slave: OwnedFd, cli_args: Option<&[&str]>) -> Shepherd {
    spawn_shepherd_with_environment(this_test_name, home, slave, cli_args, &[])
}

fn spawn_shepherd_with_environment(
    this_test_name: &str,
    home: &Path,
    slave: OwnedFd,
    cli_args: Option<&[&str]>,
    environment: &[(&str, &str)],
) -> Shepherd {
    spawn_shepherd_with_fixture_socket(this_test_name, home, slave, cli_args, environment, None)
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The opt-in diagnostic log is named through the process environment by the person running the suite, and the re-executed shepherd must be handed the same path."
    )
)]
fn spawn_shepherd_with_fixture_socket(
    this_test_name: &str,
    home: &Path,
    slave: OwnedFd,
    cli_args: Option<&[&str]>,
    environment: &[(&str, &str)],
    fixture_socket: Option<&terminal_acceptance::FixtureUnixSocket>,
) -> Shepherd {
    let exe = std::env::current_exe().expect("a test binary always knows its own path");
    let mut command = std::process::Command::new(exe);
    if let Some(args) = cli_args {
        terminal_acceptance::require_tool_components();
        command.env_clear();
        command.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        command.env("SHELL", "/bin/bash");
        command.env("TERM", "xterm-256color");
        command.env("NO_PROXY", "127.0.0.1,localhost");
        command.env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1");
        command.env("TROGONAI_AGENT_AUTO_UPGRADE", "0");
        command.env(
            terminal_acceptance::ARGS_ENV,
            serde_json::to_string(args).expect("CLI arguments are JSON text"),
        );
        command.current_dir(home.join("workspace"));
        command.envs(environment.iter().copied());
    }
    terminal_acceptance::configure_fixture_socket_policy(&mut command, home, fixture_socket)
        .expect("the explicit fixture socket is still owned");
    if let Some(path) = std::env::var_os(DIAGNOSTICS_ENV) {
        command.env(DIAGNOSTICS_ENV, path);
    }
    diagnostic("spawn_entry", this_test_name);
    command.env(
        terminal_acceptance::AGENT_BINARY_ENV,
        terminal_acceptance::agent_binary(),
    );
    command.args([this_test_name, "--exact", "--nocapture"]);
    command.env(CHILD_MARKER_VAR, "1");
    command.env("HOME", home);
    command.stdin(Stdio::null());
    command.stdout(Stdio::from(slave));
    command.stderr(Stdio::piped());
    let mut child = command.spawn().expect("this test binary can always re-exec itself");
    let child_pid = child.id();
    diagnostic_process("shepherd_spawned", child_pid);
    let mut stderr = child.stderr.take().expect("standard error was requested piped above");

    let stderr_buffer = Arc::new(Mutex::new(String::new()));
    let reader_buffer = Arc::clone(&stderr_buffer);
    let stderr_reader = std::thread::spawn(move || {
        let mut chunk = [0_u8; 4096];
        loop {
            match stderr.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    let text = String::from_utf8_lossy(&chunk[..count]);
                    reader_buffer
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push_str(&text);
                }
            }
        }
    });

    // A watchdog outside the shepherd's own process group: if the dance
    // below ever hangs, this kills the whole group rather than leaving the
    // test blocked forever.
    diagnostic("watchdog_armed", (child_pid, WATCHDOG));
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(WATCHDOG);
        if let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(child_pid).expect("a pid fits in an i32")) {
            diagnostic("watchdog_fired_killpg_entry", (-pid.as_raw_pid(), "SIGKILL"));
            let result = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            diagnostic("watchdog_killpg_return", result);
        }
    });

    Shepherd {
        child,
        stderr_buffer,
        _stderr_reader: stderr_reader,
        _watchdog: watchdog,
    }
}

impl Shepherd {
    /// Forcibly ends this shepherd's whole process group, best effort.
    /// Idempotent: safe to call after the shepherd has already exited.
    fn force_kill(&self) {
        if let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(self.child.id()).unwrap_or(0)) {
            diagnostic("force_killpg_entry", (-pid.as_raw_pid(), "SIGKILL"));
            let result = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            diagnostic("force_killpg_return", result);
        }
    }

    /// Polls for this shepherd to end, without blocking past `deadline`.
    fn wait_for_exit(&mut self, deadline: Duration) -> Option<std::process::ExitStatus> {
        let until = Instant::now() + deadline;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Some(status);
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Polls for this shepherd to end the same way [`Self::wait_for_exit`]
    /// does, but also drains `master` on every iteration. trogonai's own shutdown
    /// writes a real, if small, burst of terminal-restore escape codes to
    /// its standard output (confirmed against the built binary directly:
    /// typed into a from-scratch pty with no `run_launcher_tail` involved,
    /// two Ctrl-C presses produce a `\x1b[?2031l...\x1b]2;\x07`-shaped
    /// teardown sequence, then the process exits within a second). A test
    /// that sends the second Ctrl-C and then blocks on process exit without
    /// reading the pty master in the meantime leaves nothing draining that
    /// output; if it does not fit in the pty's small kernel buffer, trogonai's own
    /// write blocks and the wait times out even though trogonai is exiting
    /// correctly. Draining here is what [`Self::wait_for_exit`] cannot do on
    /// its own.
    fn wait_for_exit_while_draining(
        &mut self,
        master: &OwnedFd,
        deadline: Duration,
    ) -> Option<std::process::ExitStatus> {
        let until = Instant::now() + deadline;
        let mut buffer = [0_u8; 4096];
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Some(status);
            }
            match rustix::io::read(master, &mut buffer) {
                Ok(0) | Err(_) => {}
                Ok(_) => continue,
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Waits for `needle` to appear in `buffer`, without blocking past `within`.
fn wait_for_sentinel(buffer: &Arc<Mutex<String>>, needle: &str, within: Duration) -> Option<String> {
    let deadline = Instant::now() + within;
    loop {
        {
            let text = buffer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(start) = text.find(needle) {
                let rest = &text[start + needle.len()..];
                if let Some(end) = rest.find('\n') {
                    return Some(rest[..end].trim().to_owned());
                }
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Writes `bytes` to the pty master, i.e. what a person would type.
fn write_master(master: &OwnedFd, bytes: &[u8]) {
    let mut offset = 0;
    while offset < bytes.len() {
        match rustix::io::write(master, &bytes[offset..]) {
            Ok(count) => offset += count,
            Err(rustix::io::Errno::INTR) => continue,
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("writing to the pty master failed: {error}"),
        }
    }
}

/// Reads whatever arrives on the pty master for `within`, without requiring
/// any particular content. Used to drain a startup frame before typing.
fn read_master_for(master: &OwnedFd, within: Duration) -> Vec<u8> {
    read_master_until(master, within, |_| false)
}

fn pty_read_is_terminal_end(result: Result<usize, rustix::io::Errno>) -> bool {
    match result {
        Ok(0) => true,
        #[cfg(target_os = "linux")]
        Err(rustix::io::Errno::IO) => true,
        _ => false,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_test_owned_slave_reference_prevents_pty_hangup_until_it_is_closed() {
    let Pty { master, slave } = pty::open_pty().expect("a pty is available on this host");
    let probe = rustix::io::fcntl_dupfd_cloexec(&slave, 0).expect("the test can retain its own slave reference");
    drop(slave);
    let mut buffer = [0_u8; 1];
    let held = rustix::io::read(&master, &mut buffer);
    assert_eq!(held, Err(rustix::io::Errno::AGAIN));
    assert!(!pty_read_is_terminal_end(held));
    drop(probe);
    let closed = rustix::io::read(&master, &mut buffer);
    assert_eq!(closed, Err(rustix::io::Errno::IO));
    assert!(pty_read_is_terminal_end(closed));
    assert!(!pty_read_is_terminal_end(Err(rustix::io::Errno::BADF)));
}

/// Reads from the pty master until `done` says the accumulated bytes are
/// enough, or `within` elapses, whichever comes first.
fn read_master_until(master: &OwnedFd, within: Duration, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    read_master_until_with_prefix(master, within, Vec::new(), done)
}

fn read_master_until_with_prefix(
    master: &OwnedFd,
    within: Duration,
    mut collected: Vec<u8>,
    done: impl Fn(&[u8]) -> bool,
) -> Vec<u8> {
    let mut buffer = [0_u8; 4096];
    let deadline = Instant::now() + within;
    while !done(&collected) && Instant::now() < deadline {
        match rustix::io::read(master, &mut buffer) {
            Ok(0) => break,
            Ok(count) => collected.extend_from_slice(&buffer[..count]),
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    collected
}

/// Waits for the event a test asserts about. The "MCP reloaded." notice cannot stand in for it: the TUI
/// repaints earlier notices, so the text can match output from a previous reload while the next one is
/// still connecting.
fn wait_for_count(what: &str, expected: usize, read: impl Fn() -> usize) {
    let deadline = Instant::now() + CHILD_TIMEOUT;
    while read() < expected && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(read(), expected, "{what}");
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len().max(1)).any(|window| window == needle)
}

#[cfg(target_os = "linux")]
#[test]
fn a_test_owned_slave_probe_prevents_linux_terminal_end_until_the_probe_is_closed() {
    let Pty { master, slave } = pty::open_pty().expect("a PTY is available");
    let probe = rustix::io::fcntl_dupfd_cloexec(&slave, 0).expect("the test owns a slave probe");
    drop(slave);
    let mut bytes = [0_u8; 16];
    let held = rustix::io::read(&master, &mut bytes);
    assert_eq!(held, Err(rustix::io::Errno::AGAIN));
    assert!(!pty_read_is_terminal_end(held));
    drop(probe);
    let closed = rustix::io::read(&master, &mut bytes);
    assert_eq!(closed, Err(rustix::io::Errno::IO));
    assert!(pty_read_is_terminal_end(closed));
    assert!(!pty_read_is_terminal_end(Err(rustix::io::Errno::BADF)));
}

#[cfg(target_os = "linux")]
#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_parallel_shepherd_does_not_inherit_another_tests_slave_probe() {
    const TEST: &str = "a_parallel_shepherd_does_not_inherit_another_tests_slave_probe";
    if skip_if_unsupported(TEST) {
        return;
    }
    let Pty {
        master: foreign_master,
        slave: foreign_slave,
    } = pty::open_pty().unwrap();
    let foreign_path = PathBuf::from(ptsname(&foreign_master, Vec::new()).unwrap().to_str().unwrap());
    let foreign_probe = rustix::io::fcntl_dupfd_cloexec(&foreign_slave, 0).unwrap();
    drop(foreign_slave);
    let foreign_inspection = rustix_fs::open(
        &foreign_path,
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        RustixMode::empty(),
    )
    .unwrap();
    let home = TempHome::create("parallel-slave-owner");
    let Pty { master, slave } = pty::open_pty().unwrap();
    let probe = rustix::io::fcntl_dupfd_cloexec(&slave, 0).unwrap();
    let mut shepherd = spawn_shepherd(
        "ending_the_real_trogonai_process_leaves_no_stray_process_no_leaked_pty_and_a_restored_terminal",
        home.path(),
        slave,
    );
    let trogonai_pid = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT)
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert!(wait_for_raw_mode(&probe, CHILD_TIMEOUT));
    let owners: Vec<_> = [shepherd.child.id(), trogonai_pid]
        .into_iter()
        .flat_map(|pid| {
            std::fs::read_dir(format!("/proc/{pid}/fd"))
                .unwrap()
                .filter_map(move |entry| {
                    let entry = entry.unwrap();
                    std::fs::read_link(entry.path())
                        .ok()
                        .map(|target| (pid, entry.path(), target))
                })
        })
        .filter(|(_, _, target)| target == &foreign_path)
        .collect();
    eprintln!("foreign PTY {foreign_path:?} actual inherited owners {owners:?}");
    drop(foreign_probe);
    drop(foreign_inspection);
    let held = rustix::io::read(&foreign_master, &mut [0_u8; 1]);
    assert!(shepherd.child.try_wait().unwrap().is_none());
    send_ctrl_c(&master);
    read_master_for(&master, Duration::from_millis(200));
    if shepherd.child.try_wait().unwrap().is_none() {
        send_ctrl_c(&master);
    }
    let status = shepherd.wait_for_exit_while_draining(&master, Duration::from_secs(5));
    if status.is_none() {
        shepherd.force_kill();
    }
    assert!(status.is_some_and(|status| status.success()));
    assert_eq!(
        held,
        Err(rustix::io::Errno::IO),
        "another actual shepherd must not retain a test-only slave after its parent closes it; owners={owners:?}"
    );
    assert!(owners.is_empty());
}

/// Polls `probe`'s termios until canonical mode (`ICANON`) is off, meaning
/// the real trogonai process has put the pty into raw mode and is reading input
/// byte-by-byte itself rather than the kernel's own line discipline holding
/// typed bytes back until a newline arrives. Typing before this point would
/// only exercise the terminal driver's own cooked-mode echo: the bytes would
/// come back on the master without trogonai ever having read them, which would
/// make an "echoed back" assertion pass for the wrong reason.
fn wait_for_raw_mode(probe: &OwnedFd, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if let Ok(attrs) = rustix::termios::tcgetattr(probe)
            && !attrs.local_modes.contains(LocalModes::ICANON)
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Sends one Ctrl-C byte (`0x03`) to the pty master, the same gesture a
/// person's keyboard sends.
fn send_ctrl_c(master: &OwnedFd) {
    write_master(master, &[0x03]);
}

/// What a re-exec'd shepherd runs before any test-specific behavior: makes
/// itself session leader, hands the real `trogonai-agent tui` binary this process's own
/// (pty-slave) standard output, resumes it, and reports its pid.
///
/// # Panics
///
/// Exits the process (rather than panicking) on failure, since a panic here
/// would be reported as this re-exec'd child's own test failure rather than
/// surfacing through the outer test's own assertions the way a distinct exit
/// code and stderr sentinel do.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The re-executed shepherd receives its CLI arguments, fixture socket policy and terminal size from the parent test through its process environment, and there is no other channel to read them from."
    )
)]
fn become_shepherd_and_hand_off() -> Box<dyn ForegroundChild> {
    let command = if let Ok(args) = std::env::var(terminal_acceptance::ARGS_ENV) {
        let policy = std::env::var(terminal_acceptance::FIXTURE_SOCKET_POLICY_ENV).ok();
        terminal_acceptance::isolated_command_with_fixture_policy(&args, policy.as_deref())
    } else {
        Command::new(terminal_acceptance::agent_binary()).arg("tui")
    };
    let size = std::env::var("TROGONAI_AGENT_RELEASE_PTY_ACCEPTANCE_SIZE")
        .map(|size| serde_json::from_str::<(u16, u16)>(&size).expect("fixture dimensions"))
        .map_or(TerminalSize::new(24, 80), |(rows, cols)| TerminalSize::new(rows, cols));
    let outcome = run_launcher_tail(size, command);
    let child = match outcome {
        Ok(child) => child,
        Err(error) => {
            eprintln!("trogonai-release-pty-test-launcher-tail-failed {error:?}");
            std::process::exit(5);
        }
    };
    if block_on(child.hand_terminal()).is_err() {
        eprintln!("trogonai-release-pty-test-hand-terminal-failed");
        std::process::exit(6);
    }
    let _ = block_on(child.resume());
    diagnostic_process(
        "product_handed_off",
        u32::try_from(child.pid().get()).expect("positive process id"),
    );
    eprintln!("{SPAWNED_SENTINEL}{}", child.pid());
    child
}

/// Waits for `child` to end and exits this process with a code that
/// distinguishes a clean exit from a signal or a wait failure, so the outer
/// test can tell those apart from its own side.
fn exit_after_wait(mut child: Box<dyn ForegroundChild>) -> ! {
    diagnostic_process(
        "product_wait_entry",
        u32::try_from(child.pid().get()).expect("positive process id"),
    );
    let result = block_on(child.wait(ForegroundRace::ReadOrWrite));
    diagnostic("product_wait_return", &result);
    std::process::exit(match result {
        Ok(ForegroundTerm::Exited(code)) => code.clamp(0, 120),
        Ok(ForegroundTerm::Signaled(_) | ForegroundTerm::Unknown(_)) => 201,
        Err(_) => 202,
    });
}

struct AcceptancePty {
    master: OwnedFd,
    probe: Option<OwnedFd>,
    slave_path: std::ffi::CString,
    original: rustix::termios::Termios,
    shepherd: Shepherd,
    pid: u32,
    startup: Vec<u8>,
}

impl AcceptancePty {
    fn start(test_name: &str, profile: &terminal_acceptance::Profile, args: &[&str]) -> Self {
        Self::start_with_environment(test_name, profile, args, &[])
    }

    fn start_with_environment(
        test_name: &str,
        profile: &terminal_acceptance::Profile,
        args: &[&str],
        environment: &[(&str, &str)],
    ) -> Self {
        Self::start_with_fixture_socket(test_name, profile, args, environment, None)
    }

    fn start_with_fixture_socket(
        test_name: &str,
        profile: &terminal_acceptance::Profile,
        args: &[&str],
        environment: &[(&str, &str)],
        fixture_socket: Option<&terminal_acceptance::FixtureUnixSocket>,
    ) -> Self {
        let Pty { master, slave } = pty::open_pty().expect("a PTY is available");
        let probe = rustix::io::fcntl_dupfd_cloexec(&slave, 0).expect("the slave can be inspected");
        let original = rustix::termios::tcgetattr(&probe).expect("the slave has attributes");
        let slave_path = ptsname(&master, Vec::new()).expect("the master names its slave");
        let shepherd = spawn_shepherd_with_fixture_socket(
            test_name,
            profile.home(),
            slave,
            Some(args),
            environment,
            fixture_socket,
        );
        let pid = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT)
            .unwrap_or_else(|| {
                shepherd.force_kill();
                panic!(
                    "the release TUI was not handed the terminal: {}",
                    shepherd.stderr_buffer.lock().expect("stderr")
                );
            })
            .parse()
            .expect("the sentinel carries the native child PID");
        if !wait_for_raw_mode(&probe, CHILD_TIMEOUT) {
            let output = read_master_for(&master, Duration::from_millis(100));
            panic!(
                "the native TUI must own raw input: stderr={} terminal={}",
                shepherd.stderr_buffer.lock().expect("stderr"),
                String::from_utf8_lossy(&output)
            );
        }
        let startup = read_master_for(&master, Duration::from_millis(500));
        Self {
            master,
            probe: Some(probe),
            slave_path,
            original,
            shepherd,
            pid,
            startup,
        }
    }

    fn submit(&self, text: &str) {
        write_master(&self.master, text.as_bytes());
        write_master(&self.master, b"\r");
    }

    fn until(&self, needle: &str) -> Vec<u8> {
        self.until_with_prefix(needle, Vec::new())
    }

    fn until_with_prefix(&self, needle: &str, prefix: Vec<u8>) -> Vec<u8> {
        self.until_all_with_prefix(&[needle], prefix)
    }

    fn until_all_with_prefix(&self, needles: &[&str], prefix: Vec<u8>) -> Vec<u8> {
        diagnostic("marker_wait_entry", needles.len());
        // The test's own slave probe keeps the PTY open after the TUI exits,
        // so the read cannot end on a hangup: a TUI that is gone ends it.
        let bytes = read_master_until_with_prefix(&self.master, CHILD_TIMEOUT, prefix, |bytes| {
            needles.iter().all(|needle| contains(bytes, needle.as_bytes())) || find_process_by_pid(self.pid).is_none()
        });
        // The TUI can write its last output and exit between a read and the
        // check above, so what it left in the terminal is still unread.
        let bytes = read_master_until_with_prefix(&self.master, Duration::from_secs(1), bytes, |bytes| {
            needles.iter().all(|needle| contains(bytes, needle.as_bytes()))
        });
        diagnostic(
            "marker_wait_return",
            needles.iter().all(|needle| contains(&bytes, needle.as_bytes())),
        );
        assert!(
            needles.iter().all(|needle| contains(&bytes, needle.as_bytes())),
            "the release TUI did not show {needles:?}: {} stderr={}\n{}",
            // Escaped, because the control bytes tell an idle TUI from a stuck
            // one, and test runners strip them from a captured panic.
            String::from_utf8_lossy(&bytes).escape_debug(),
            self.shepherd.stderr_buffer.lock().expect("stderr"),
            thread_states(self.pid)
        );
        bytes
    }

    fn finish(mut self) {
        diagnostic_process("finish_entry", self.shepherd.child.id());
        assert!(
            self.shepherd
                .child
                .try_wait()
                .expect("the native child can be inspected")
                .is_none(),
            "the native TUI exited before the shutdown gesture: {}",
            self.shepherd.stderr_buffer.lock().expect("stderr")
        );
        diagnostic("finish_ctrl_c_first", ());
        send_ctrl_c(&self.master);
        let mut restoration = read_master_for(&self.master, Duration::from_millis(200));
        if self
            .shepherd
            .child
            .try_wait()
            .expect("the native child can be inspected")
            .is_none()
        {
            diagnostic("finish_ctrl_c_second", ());
            send_ctrl_c(&self.master);
        }
        diagnostic("restoration_read_entry", ());
        restoration.extend(read_master_until(&self.master, CHILD_TIMEOUT, |bytes| {
            contains(bytes, b"\x1b]7501;state=clear:id=trogonai\x1b\\")
        }));
        diagnostic(
            "restoration_read_return",
            contains(&restoration, b"\x1b]7501;state=clear:id=trogonai\x1b\\"),
        );
        assert!(contains(&restoration, b"\x1b]7501;state=clear:id=trogonai\x1b\\"));
        assert!(!contains(&restoration, b"\x1b]7501;state=clear\x1b\\"));
        diagnostic("finish_wait_entry", ());
        let status = self.shepherd.wait_for_exit_while_draining(&self.master, CHILD_TIMEOUT);
        diagnostic("finish_wait_return", status);
        if status.is_none() {
            self.shepherd.force_kill();
        }
        assert!(
            status.is_some_and(|status| status.success()),
            "the release TUI must exit normally: status={status:?}; {}",
            self.shepherd.stderr_buffer.lock().expect("stderr")
        );
        assert!(
            find_process_by_pid(self.pid).is_none(),
            "the native TUI child must be reaped"
        );
        drop(self.probe.take());
        let slave = rustix_fs::open(
            &self.slave_path,
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            RustixMode::empty(),
        )
        .expect("the finished terminal can be inspected");
        let restored = rustix::termios::tcgetattr(&slave).expect("the slave has attributes");
        assert_eq!(restored.local_modes, self.original.local_modes);
        assert_eq!(restored.input_modes, self.original.input_modes);
        assert_eq!(restored.output_modes, self.original.output_modes);
        assert_eq!(restored.control_modes, self.original.control_modes);
    }
}

impl AcceptancePty {
    fn crash(mut self) {
        let pid = rustix::process::Pid::from_raw(i32::try_from(self.pid).expect("a process id fits a pid"))
            .expect("a live process id");
        rustix::process::kill_process(pid, rustix::process::Signal::KILL).expect("the native TUI can be killed");
        let status = self.shepherd.wait_for_exit_while_draining(&self.master, CHILD_TIMEOUT);
        if status.is_none() {
            self.shepherd.force_kill();
        }
        assert!(
            wait_for_process_exit(self.pid, CHILD_TIMEOUT),
            "the killed native TUI must be gone"
        );
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A test re-executes its own binary to run the shepherd half, and the parent marks that child through its process environment, so the marker can only be read from the real environment."
    )
)]
fn acceptance_child_or_skip(test_name: &str) -> bool {
    if std::env::var_os(CHILD_MARKER_VAR).is_some() {
        exit_after_wait(become_shepherd_and_hand_off());
    }
    skip_if_unsupported(test_name)
}

#[derive(Clone, Copy)]
enum PriorStreamCompletion {
    Immediate,
    Delayed(Duration),
}

impl PriorStreamCompletion {
    fn reply(self, text: &'static str) -> terminal_acceptance::Reply {
        match self {
            Self::Immediate => terminal_acceptance::Reply::HeldText(text),
            Self::Delayed(delay) => terminal_acceptance::Reply::HeldTextWithDelayedCompletion { text, delay },
        }
    }

    fn assert_completed(self, provider: &terminal_acceptance::Provider) {
        if let Self::Delayed(delay) = self {
            let elapsed = provider
                .held_completion_elapsed(1)
                .expect("the prior stream sent its terminal completion frame");
            assert!(
                elapsed >= delay,
                "the fixture must exercise the delayed completion: {elapsed:?} < {delay:?}"
            );
        }
    }
}

fn wait_for_provider_request(
    terminal: &AcceptancePty,
    provider: &terminal_acceptance::Provider,
    number: usize,
    mut consume: impl FnMut(&[u8]),
) {
    let started = Instant::now();
    // The last output read, so a stalled turn shows what the terminal was asking.
    let mut recent = Vec::new();
    while provider.request_count() < number && started.elapsed() < CHILD_TIMEOUT {
        let bytes = read_master_for(&terminal.master, Duration::from_millis(20));
        recent.extend_from_slice(&bytes);
        recent.drain(..recent.len().saturating_sub(8192));
        consume(&bytes);
    }
    assert!(
        provider.request_count() >= number,
        "provider request {number} was not admitted after {:?}: requests={} screen={} stderr={}",
        started.elapsed(),
        provider.request_count(),
        String::from_utf8_lossy(&recent),
        terminal.shepherd.stderr_buffer.lock().expect("stderr")
    );
}

fn prompt_terminal(test: &str, profile: &terminal_acceptance::Profile) -> AcceptancePty {
    let trace = profile.home().join("prompt-trace.internal.trogonai.md");
    AcceptancePty::start_with_environment(
        test,
        profile,
        &["tui"],
        &[
            ("TROGONAI_AGENT_RELEASE_PTY_ACCEPTANCE_SIZE", "[14,64]"),
            (
                "TROGONAI_AGENT_TRACE_LOG",
                trace.to_str().expect("fixture path is UTF-8"),
            ),
            ("TROGONAI_AGENT_TRACE_SCOPES", "input,worker"),
        ],
    )
}

fn drain_prompt_terminal(terminal: &AcceptancePty, vt: &mut prompt_vt::TerminalHistory) {
    vt.feed(&read_master_for(&terminal.master, Duration::from_millis(100)));
}

fn wait_for_prompt_screen(
    terminal: &AcceptancePty,
    vt: &mut prompt_vt::TerminalHistory,
    description: &str,
    ready: impl Fn(&str) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        drain_prompt_terminal(terminal, vt);
        if ready(&vt.screen()) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{description} never appeared\n{}\nstderr={}",
            vt.rows().join("\n"),
            terminal.shepherd.stderr_buffer.lock().expect("stderr")
        );
    }
}

fn wait_for_prompt_rows(
    terminal: &AcceptancePty,
    vt: &mut prompt_vt::TerminalHistory,
    description: &str,
    ready: impl Fn(&[String]) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        drain_prompt_terminal(terminal, vt);
        if ready(&vt.rows()) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{description} never appeared\n{}\nstderr={}",
            vt.rows().join("\n"),
            terminal.shepherd.stderr_buffer.lock().expect("stderr")
        );
    }
}

/// Waits until the terminal history holds `expected` "MCP reloaded." notices, one per finished reload.
///
/// Matching the notice text in the raw output cannot tell reloads apart: the TUI repaints earlier notices, so
/// the text can come from a previous reload while the next one is still running. The terminal model counts
/// rows, and a repaint rewrites rows it already has instead of adding new ones, so the count only grows when a
/// reload prints its own notice. Feed it every byte read since the terminal started.
fn wait_for_reload_notices(terminal: &AcceptancePty, vt: &mut prompt_vt::TerminalHistory, expected: usize) {
    wait_for_prompt_rows(terminal, vt, &format!("{expected} MCP reload notices"), |rows| {
        rows.iter().filter(|row| row.contains("MCP reloaded.")).count() >= expected
    });
}

fn paste_prompt(terminal: &AcceptancePty, text: &str) {
    write_master(&terminal.master, format!("\x1b[200~{text}\x1b[201~").as_bytes());
}

fn tall_prompt_lines(prefix: &str) -> Vec<String> {
    (0..40).map(|index| format!("{prefix}_{index:02}")).collect()
}

fn cancel_prompt_and_submit_again(
    terminal: &AcceptancePty,
    vt: &mut prompt_vt::TerminalHistory,
    provider: &terminal_acceptance::Provider,
) {
    send_ctrl_c(&terminal.master);
    wait_for_prompt_screen(terminal, vt, "the cancelled composer", |screen| {
        provider.stream_disconnected() && !screen.contains("Thinking") && screen.lines().any(|line| line.trim() == "┃")
    });
    assert!(provider.stream_disconnected(), "the held stream was cancelled");
    vt.feed(&read_master_for(&terminal.master, Duration::from_millis(250)));
    terminal.submit("TROGONAI_PROMPT_RECOVERY_INPUT");
    wait_for_prompt_screen(terminal, vt, "the next reply", |screen| {
        screen.contains("TROGONAI_PROMPT_RECOVERED")
    });
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_prompt_tall_idle_paste_preserves_scrollback() {
    const TEST: &str = "native_prompt_tall_idle_paste_preserves_scrollback";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::PendingStream("TROGONAI_PROMPT_HELD"),
        Reply::Text("TROGONAI_PROMPT_RECOVERED"),
    ]);
    let profile = terminal_acceptance::Profile::new("tall-idle", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = prompt_terminal(TEST, &profile);
    let mut vt = prompt_vt::TerminalHistory::new(14, 64);
    let startup = terminal.until_with_prefix("/help", terminal.startup.clone());
    vt.feed(&startup);
    let banner = vt
        .screen_rows()
        .into_iter()
        .find(|row| row.contains("/help"))
        .expect("the startup banner includes the help hint");
    let lines = tall_prompt_lines("TROGONAI_IDLE_LINE");
    let prompt = lines.join("\n");
    paste_prompt(&terminal, &prompt);
    drain_prompt_terminal(&terminal, &mut vt);
    write_master(&terminal.master, b"\r");
    wait_for_prompt_screen(&terminal, &mut vt, "the held reply", |screen| {
        screen.contains("TROGONAI_PROMPT_HELD")
    });
    let markers: Vec<_> = std::iter::once(banner.trim())
        .chain(lines.iter().map(String::as_str))
        .chain(["TROGONAI_PROMPT_HELD"])
        .collect();
    vt.retain(profile.home());
    vt.assert_once_in_order(&markers);
    assert!(
        provider.request(0)["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| { message["role"] == "user" && message["content"] == turn_guidance::guided(&prompt) })
    );
    cancel_prompt_and_submit_again(&terminal, &mut vt, &provider);
    vt.retain(profile.home());
    vt.assert_once_in_order(&markers);
    assert_eq!(provider.requests().len(), 2);
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_prompt_tall_steering_preserves_scrollback_after_resize() {
    run_tall_steering_scenario(
        "native_prompt_tall_steering_preserves_scrollback_after_resize",
        PriorStreamCompletion::Immediate,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_prompt_tall_steering_preserves_scrollback_after_delayed_prior_completion() {
    run_tall_steering_scenario(
        "native_prompt_tall_steering_preserves_scrollback_after_delayed_prior_completion",
        PriorStreamCompletion::Delayed(Duration::from_secs(6)),
    );
}

fn run_tall_steering_scenario(test: &str, prior_completion: PriorStreamCompletion) {
    if acceptance_child_or_skip(test) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        prior_completion.reply("TROGONAI_STEERING_PRIOR_REPLY"),
        Reply::PendingStream("TROGONAI_STEERING_ADOPTED_REPLY"),
        Reply::Text("TROGONAI_PROMPT_RECOVERED"),
    ]);
    let profile = terminal_acceptance::Profile::new("tall-steering", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = prompt_terminal(test, &profile);
    let mut vt = prompt_vt::TerminalHistory::new(14, 64);
    let startup = terminal.until_with_prefix("/help", terminal.startup.clone());
    vt.feed(&startup);
    let banner = vt
        .screen_rows()
        .into_iter()
        .find(|row| row.contains("/help"))
        .expect("the startup banner includes the help hint");
    terminal.submit("TROGONAI_STEERING_INITIAL_INPUT");
    wait_for_prompt_screen(&terminal, &mut vt, "the prior held reply", |screen| {
        screen.contains("TROGONAI_STEERING_PRIOR_REPLY")
    });
    let lines = tall_prompt_lines("TROGONAI_STEERING_LINE");
    paste_prompt(&terminal, &lines.join("\n"));
    drain_prompt_terminal(&terminal, &mut vt);
    pty::resize_fd(&terminal.master, TerminalSize::new(14, 52)).expect("short terminal resizes");
    vt.resize(14, 52);
    drain_prompt_terminal(&terminal, &mut vt);
    wait_for_prompt_screen(&terminal, &mut vt, "the pasted steering prompt", |screen| {
        screen.contains("TROGONAI_STEERING_LINE_39")
    });
    write_master(&terminal.master, b"\r");
    drain_prompt_terminal(&terminal, &mut vt);
    provider.finish_held_request(1);
    wait_for_provider_request(&terminal, &provider, 2, |bytes| vt.feed(bytes));
    prior_completion.assert_completed(&provider);
    wait_for_prompt_rows(&terminal, &mut vt, "the steering exchange", |rows| {
        let text = rows.join("\n");
        text.contains("TROGONAI_STEERING_ADOPTED_REPLY") && text.contains("TROGONAI_STEERING_LINE_39")
    });
    let conversation_markers = [
        banner.trim(),
        "TROGONAI_STEERING_INITIAL_INPUT",
        "TROGONAI_STEERING_PRIOR_REPLY",
    ];
    let line_markers: Vec<_> = lines.iter().map(String::as_str).collect();
    vt.retain(profile.home());
    vt.assert_once_in_order(&conversation_markers);
    vt.assert_once_in_order(&line_markers);
    vt.assert_once_in_order(&["TROGONAI_STEERING_ADOPTED_REPLY"]);
    assert!(
        provider.request(1)["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "user" && message["content"] == turn_guidance::guided(&lines.join("\n"))
            })
    );
    cancel_prompt_and_submit_again(&terminal, &mut vt, &provider);
    vt.assert_once_in_order(&conversation_markers);
    vt.assert_once_in_order(&line_markers);
    vt.assert_once_in_order(&["TROGONAI_STEERING_ADOPTED_REPLY"]);
    assert_eq!(provider.requests().len(), 3);
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_prompt_full_viewport_echo_precedes_worker_setup_and_keeps_its_row() {
    const TEST: &str = "native_prompt_full_viewport_echo_precedes_worker_setup_and_keeps_its_row";
    const SEED: &str = "TROGONAI_ECHO_REPLY_00\nTROGONAI_ECHO_REPLY_01\nTROGONAI_ECHO_REPLY_02\nTROGONAI_ECHO_REPLY_03\nTROGONAI_ECHO_REPLY_04\nTROGONAI_ECHO_REPLY_05\nTROGONAI_ECHO_REPLY_06\nTROGONAI_ECHO_REPLY_07\nTROGONAI_ECHO_REPLY_08\nTROGONAI_ECHO_REPLY_09\nTROGONAI_ECHO_REPLY_10\nTROGONAI_ECHO_REPLY_11\nTROGONAI_ECHO_REPLY_12\nTROGONAI_ECHO_REPLY_13\nTROGONAI_ECHO_REPLY_14\nTROGONAI_ECHO_REPLY_TAIL";
    const PROMPT: &str = "TROGONAI_ECHO_FULL_VIEWPORT_PROMPT";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::TextWithUsage(SEED),
        Reply::PendingStream(""),
        Reply::Text("TROGONAI_PROMPT_RECOVERED"),
    ]);
    let profile = terminal_acceptance::Profile::new("prompt-echo", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = prompt_terminal(TEST, &profile);
    let mut vt = prompt_vt::TerminalHistory::new(14, 64);
    vt.feed(&terminal.startup);
    terminal.submit("TROGONAI_ECHO_SEED_INPUT");
    wait_for_prompt_screen(&terminal, &mut vt, "the completed seed turn", |screen| {
        screen.contains("TROGONAI_ECHO_REPLY_TAIL") && screen.contains('↓') && !screen.contains("Thinking")
    });
    write_master(&terminal.master, PROMPT.as_bytes());
    wait_for_prompt_screen(&terminal, &mut vt, "the draft", |screen| screen.contains(PROMPT));
    let frame_start = vt.frames.len();
    let submitted_at = Instant::now();
    write_master(&terminal.master, b"\r");
    wait_for_prompt_screen(&terminal, &mut vt, "the held prompt", |screen| {
        screen.contains("Thinking")
    });
    let latency = submitted_at.elapsed();
    provider.request(1);
    drain_prompt_terminal(&terminal, &mut vt);
    vt.retain(profile.home());
    let frames = &vt.frames[frame_start..];
    assert!(!frames.is_empty(), "submission emitted a synchronized frame");
    let positions: Vec<_> = frames
        .iter()
        .map(|rows| {
            let matches: Vec<_> = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.contains(PROMPT))
                .map(|(row, _)| row)
                .collect();
            assert_eq!(
                matches.len(),
                1,
                "the submitted prompt is visible once in every frame\n{}",
                rows.join("\n")
            );
            matches[0]
        })
        .collect();
    assert!(
        positions.iter().all(|row| *row == positions[0]),
        "adoption moves the prompt: {positions:?}"
    );
    let summary = vt
        .rows()
        .into_iter()
        .find(|row| row.contains('↑') && row.contains('↓'))
        .expect("the completed turn summary is retained");
    let positions = vt.assert_once_in_order(&["TROGONAI_ECHO_REPLY_TAIL", summary.trim(), PROMPT]);
    vt.assert_once_in_order(&SEED.lines().chain([PROMPT]).collect::<Vec<_>>());
    assert!(
        positions[2] > positions[1] + 1,
        "canonical prompt separation is retained"
    );
    eprintln!("prompt echo and held-stream observation: {latency:?}");
    let trace = std::fs::read_to_string(profile.home().join("prompt-trace.internal.trogonai.md"))
        .expect("native prompt tracing is retained");
    let queued = trace
        .rfind(&format!("queued prompt bytes={}", PROMPT.len()))
        .expect("prompt was queued");
    let begun = trace
        .rfind(&format!("begin prompt bytes={}", PROMPT.len()))
        .expect("worker began prompt setup");
    let committed = trace[..queued]
        .rfind("pending_prompt_frame_committed")
        .expect("a frame committed before admission");
    assert!(committed < queued && queued < begun, "{trace}");
    cancel_prompt_and_submit_again(&terminal, &mut vt, &provider);
    wait_for_prompt_screen(&terminal, &mut vt, "the completed recovery turn", |screen| {
        screen
            .split_once("TROGONAI_PROMPT_RECOVERED")
            .is_some_and(|(_, after_reply)| after_reply.contains('↓'))
            && !screen.contains("Thinking")
    });
    drain_prompt_terminal(&terminal, &mut vt);
    let settled = vt.rows();
    let frames = vt.frames.len();
    drain_prompt_terminal(&terminal, &mut vt);
    assert_eq!(vt.rows(), settled);
    assert_eq!(vt.frames.len(), frames, "the settled frame is quiet");
    vt.assert_once_in_order(&SEED.lines().chain([PROMPT]).collect::<Vec<_>>());
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_prompt_steering_withdrawal_after_resize_leaves_no_fragment() {
    const TEST: &str = "native_prompt_steering_withdrawal_after_resize_leaves_no_fragment";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    const PRIOR: &str = "TROGONAI_WITHDRAW_REPLY_00\nTROGONAI_WITHDRAW_REPLY_01\nTROGONAI_WITHDRAW_REPLY_02\nTROGONAI_WITHDRAW_REPLY_03\nTROGONAI_WITHDRAW_REPLY_04\nTROGONAI_WITHDRAW_REPLY_05\nTROGONAI_WITHDRAW_REPLY_06\nTROGONAI_WITHDRAW_REPLY_07\nTROGONAI_WITHDRAW_REPLY_08\nTROGONAI_WITHDRAW_REPLY_09\nTROGONAI_WITHDRAW_REPLY_10\nTROGONAI_WITHDRAW_REPLY_11\nTROGONAI_WITHDRAW_REPLY_12\nTROGONAI_WITHDRAW_REPLY_13\nTROGONAI_WITHDRAW_REPLY_14\nTROGONAI_WITHDRAW_PRIOR_REPLY";
    let provider =
        terminal_acceptance::Provider::new(vec![Reply::HeldText(PRIOR), Reply::Text("TROGONAI_PROMPT_RECOVERED")]);
    let profile = terminal_acceptance::Profile::new("steering-withdrawal", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = prompt_terminal(TEST, &profile);
    let mut vt = prompt_vt::TerminalHistory::new(14, 64);
    vt.feed(&terminal.startup);
    terminal.submit("TROGONAI_WITHDRAW_INITIAL_INPUT");
    wait_for_prompt_screen(&terminal, &mut vt, "the held prior reply", |screen| {
        screen.contains("TROGONAI_WITHDRAW_PRIOR_REPLY")
    });
    paste_prompt(&terminal, &tall_prompt_lines("TROGONAI_WITHDRAW_DRAFT").join("\n"));
    drain_prompt_terminal(&terminal, &mut vt);
    pty::resize_fd(&terminal.master, TerminalSize::new(14, 52)).expect("terminal resizes");
    vt.resize(14, 52);
    drain_prompt_terminal(&terminal, &mut vt);
    send_ctrl_c(&terminal.master);
    wait_for_prompt_screen(&terminal, &mut vt, "the withdrawn steering composer", |screen| {
        !screen.contains("TROGONAI_WITHDRAW_DRAFT") && screen.lines().any(|line| line.trim() == "┃")
    });
    vt.retain(profile.home());
    assert!(
        !vt.rows().join("\n").contains("TROGONAI_WITHDRAW_DRAFT"),
        "a withdrawn draft never reaches history"
    );
    vt.assert_once_in_order(
        &std::iter::once("TROGONAI_WITHDRAW_INITIAL_INPUT")
            .chain(PRIOR.lines())
            .collect::<Vec<_>>(),
    );
    assert!(
        !provider.stream_disconnected(),
        "draft withdrawal leaves the active turn running"
    );
    assert_eq!(provider.requests().len(), 1);
    provider.finish_held_request(1);
    wait_for_prompt_screen(&terminal, &mut vt, "the idle composer", |screen| {
        !screen.contains("Thinking")
    });
    terminal.submit("TROGONAI_PROMPT_RECOVERY_INPUT");
    wait_for_prompt_screen(&terminal, &mut vt, "the recovered reply", |screen| {
        screen.contains("TROGONAI_PROMPT_RECOVERED")
    });
    vt.assert_once_in_order(&[
        "TROGONAI_WITHDRAW_INITIAL_INPUT",
        "TROGONAI_WITHDRAW_PRIOR_REPLY",
        "TROGONAI_PROMPT_RECOVERY_INPUT",
        "TROGONAI_PROMPT_RECOVERED",
    ]);
    terminal.finish();
}

#[cfg(target_os = "macos")]
#[test]
fn native_acceptance_sandbox_allows_identity_inspection_but_denies_external_connections() {
    let profile = terminal_acceptance::Profile::new("sandbox-policy", None, false);
    let policy = terminal_acceptance::sandbox_policy(profile.home());
    let identity = std::process::Command::new("/usr/bin/sandbox-exec")
        .args([
            "-p",
            &policy,
            "/bin/ps",
            "-p",
            &std::process::id().to_string(),
            "-o",
            "pid=",
        ])
        .output()
        .expect("the actual identity probe runs");
    assert!(
        identity.status.success(),
        "{}",
        String::from_utf8_lossy(&identity.stderr)
    );
    assert_eq!(
        String::from_utf8(identity.stdout).expect("the PID is text").trim(),
        std::process::id().to_string()
    );
    let external = std::process::Command::new("/usr/bin/sandbox-exec")
        .args([
            "-p",
            &policy,
            "/usr/bin/nc",
            "-v",
            "-z",
            "-G",
            "1",
            "198.51.100.1",
            "443",
        ])
        .output()
        .expect("the restricted connection probe runs");
    assert!(!external.status.success());
    assert!(
        String::from_utf8_lossy(&external.stderr).contains("Operation not permitted"),
        "{}",
        String::from_utf8_lossy(&external.stderr)
    );
}

fn tool_result(request: &serde_json::Value, id: &str) -> String {
    request["messages"]
        .as_array()
        .expect("native provider messages")
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("the native tool result {id:?} is missing: {request}"))["content"]
        .as_str()
        .expect("the native tool result is text")
        .to_owned()
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_direct_terminal_command_runs_through_the_release_tui_without_a_model_request() {
    const TEST: &str = "a_direct_terminal_command_runs_through_the_release_tui_without_a_model_request";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("direct", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("!printf 'TROGONAI_%s\\n' 'PTY_DIRECT_OK'");
    terminal.until("TROGONAI_PTY_DIRECT_OK");
    assert!(
        provider.requests().is_empty(),
        "a literal ! command must bypass the provider"
    );
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn ctrl_c_reaps_a_direct_human_command_and_its_child_before_the_next_model_turn() {
    const TEST: &str = "ctrl_c_reaps_a_direct_human_command_and_its_child_before_the_next_model_turn";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    direct_command_cancellation_case(TEST, DirectCommandSetup::Immediate);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn direct_command_cancellation_waits_for_valid_shell_setup() {
    const TEST: &str = "direct_command_cancellation_waits_for_valid_shell_setup";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    direct_command_cancellation_case(TEST, DirectCommandSetup::GatedDelay);
}

enum DirectCommandSetup {
    Immediate,
    GatedDelay,
}

fn direct_command_cancellation_case(test: &str, setup: DirectCommandSetup) {
    let provider = terminal_acceptance::Provider::new(vec![Reply::Text("TROGONAI_PTY_AFTER_DIRECT_CANCEL")]);
    let profile = terminal_acceptance::Profile::new(test, Some(provider.url()), false);
    provider.retain_requests(&profile);
    let workflow_deadline = Instant::now() + WORKFLOW_TIMEOUT;
    let terminal = AcceptancePty::start(test, &profile, &["tui"]);
    let tui = ApprovalOwnedProcess::capture(terminal.pid);
    let workspace = profile.home().join("workspace");
    let startup_ready = workspace.join("direct-setup-ready");
    let setup = match setup {
        DirectCommandSetup::Immediate => "",
        DirectCommandSetup::GatedDelay => {
            "printf ready > direct-setup-ready; while [ ! -f direct-setup-release ]; do sleep 0.01; done; sleep 6; "
        }
    };
    terminal.submit(&format!("!{setup}sleep 30 & child=$!; printf '%s\\n' \"$$\" \"$child\" > direct-command.pids; printf 'TROGONAI_%s\\n' 'PTY_DIRECT_RUNNING'; wait \"$child\"; printf 'TROGONAI_%s\\n' 'PTY_MUST_NOT_CONTINUE'"));
    if !setup.is_empty() {
        while !startup_ready.exists() {
            assert!(Instant::now() < workflow_deadline, "real direct shell setup must start");
            tui.assert_running();
            let _ = read_master_for(&terminal.master, Duration::from_millis(20));
        }
        std::fs::write(
            profile.home().join("direct-setup-phase.internal.trogonai.md"),
            serde_json::to_vec(&serde_json::json!({"phase":"actual_shell_setup_observed_before_release","provider_requests":provider.request_count()})).unwrap(),
        ).unwrap();
        std::fs::write(workspace.join("direct-setup-release"), "release").unwrap();
        eprintln!("direct setup phase: actual shell gate observed and released before running-marker predicate");
    }
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_PTY_DIRECT_RUNNING");
    assert!(
        provider.requests().is_empty(),
        "a direct human command must not ask a model"
    );
    let pids: Vec<u32> = std::fs::read_to_string(profile.home().join("workspace/direct-command.pids"))
        .expect("the actual command wrote its owned process IDs")
        .lines()
        .map(|line| line.parse().expect("the actual shell PID is numeric"))
        .collect();
    assert_eq!(pids.len(), 2);
    assert!(
        pids.iter().all(|pid| find_process_by_pid(*pid).is_some()),
        "both actual processes must be running before cancellation"
    );
    send_ctrl_c(&terminal.master);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut output = Vec::new();
    while Instant::now() < deadline && pids.iter().any(|pid| find_process_by_pid(*pid).is_some()) {
        output.extend(read_master_for(&terminal.master, Duration::from_millis(20)));
    }
    assert!(
        pids.iter().all(|pid| find_process_by_pid(*pid).is_none()),
        "Ctrl-C must reap the owned shell and child"
    );
    assert!(!contains(&output, b"TROGONAI_PTY_MUST_NOT_CONTINUE"));
    assert!(provider.requests().is_empty());
    terminal.submit("Complete the model turn after the cancelled direct command.");
    terminal.until("TROGONAI_PTY_AFTER_DIRECT_CANCEL");
    assert_eq!(provider.requests().len(), 1);
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_lost_direct_start_reply_cannot_orphan_its_real_shell_and_child() {
    const TEST: &str = "a_lost_direct_start_reply_cannot_orphan_its_real_shell_and_child";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![Reply::Text("TROGONAI_PTY_AFTER_LOST_START")]);
    let profile = terminal_acceptance::Profile::new("lost-start", Some(provider.url()), false);
    provider.retain_requests(&profile);
    // The host ends the terminal as soon as its reply is lost, which can be
    // before the shell records its PIDs. The reply is therefore held back
    // until this test has read them and creates the release file.
    let release_path = profile.home().join("lose-start-reply");
    let terminal = AcceptancePty::start_with_environment(
        TEST,
        &profile,
        &["tui"],
        &[
            ("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_POINT", "response_write"),
            ("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_CORRELATION", "1"),
            (
                "TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_RELEASE_PATH",
                release_path.to_str().expect("the isolated home is UTF-8"),
            ),
        ],
    );
    terminal.submit("!sleep 30 & child=$!; printf '%s\\n' \"$$\" \"$child\" > lost-start.pids; wait \"$child\"");
    let pid_path = profile.home().join("workspace/lost-start.pids");
    // The shell's `>` redirection creates (or truncates) `lost-start.pids`
    // before `printf` ever runs, so the file can exist, empty, for a window
    // between that redirection and the write it is waiting on. Treating mere
    // existence as "the PIDs are recorded" raced that window under
    // contention; polling the parsed line count instead waits for the write
    // itself, not just the file handle that precedes it.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    let pids: Vec<u32> = loop {
        if let Ok(contents) = std::fs::read_to_string(&pid_path)
            && let Some(parsed) = contents
                .lines()
                .map(str::parse)
                .collect::<Result<Vec<u32>, _>>()
                .ok()
                .filter(|parsed| parsed.len() == 2)
        {
            break parsed;
        }
        if Instant::now() >= deadline {
            panic!(
                "the real launched command must record both of its PIDs: {}",
                String::from_utf8_lossy(&output)
            );
        }
        output.extend(read_master_for(&terminal.master, Duration::from_millis(20)));
    };
    assert!(
        pids.iter().all(|pid| find_process_by_pid(*pid).is_some()),
        "the shell and its child must run until the Start reply is lost: {pids:?}"
    );
    std::fs::write(&release_path, b"").expect("the held Start reply is released");
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && pids.iter().any(|pid| find_process_by_pid(*pid).is_some()) {
        output.extend(read_master_for(&terminal.master, Duration::from_millis(20)));
    }
    assert!(
        pids.iter().all(|pid| find_process_by_pid(*pid).is_none()),
        "a lost Start reply must not orphan actual PIDs {pids:?}: {}",
        String::from_utf8_lossy(&output)
    );
    assert!(provider.requests().is_empty());
    terminal.submit("Continue after the direct Start response was lost.");
    terminal.until("TROGONAI_PTY_AFTER_LOST_START");
    assert_eq!(provider.requests().len(), 1);
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn the_release_tui_approves_only_one_exact_shell_call_then_denies_a_separate_call() {
    const TEST: &str = "the_release_tui_approves_only_one_exact_shell_call_then_denies_a_separate_call";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Shell {
            id: "pty-allow",
            command: "pwd -P; printf '%s\\n' \"$HOME\"; printf '%s\\n' 'TROGONAI_PTY_APPROVED_EFFECT' > trogonai-pty-approved-workspace.internal.trogonai.md; printf 'TROGONAI_%s\\n' 'PTY_ALLOWED'",
        },
        Reply::Text("TROGONAI_PTY_ALLOW_TURN_DONE"),
        Reply::Shell {
            id: "pty-deny",
            command: "printf '%s\\n' 'TROGONAI_PTY_DENIED_EFFECT' > \"$HOME/trogonai-pty-denied-start.internal.trogonai.md\"; printf 'TROGONAI_%s\\n' 'PTY_MUST_NOT_RUN'",
        },
        Reply::Text("TROGONAI_PTY_DENY_TURN_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new("permission", Some(provider.url()), false);
    let workspace = profile
        .home()
        .join("workspace")
        .canonicalize()
        .expect("the intended command workspace exists");
    let approved_marker = workspace.join("trogonai-pty-approved-workspace.internal.trogonai.md");
    let denied_marker = profile.home().join("trogonai-pty-denied-start.internal.trogonai.md");
    let ambient = std::env::current_dir().expect("the test has a working directory");
    let ambient_approved_marker = ambient.join("trogonai-pty-approved-workspace.internal.trogonai.md");
    let ambient_denied_marker = ambient.join("trogonai-pty-denied-start.internal.trogonai.md");
    assert!(!approved_marker.exists());
    assert!(!denied_marker.exists());
    assert!(!ambient_approved_marker.exists());
    assert!(!ambient_denied_marker.exists());
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Offer the exact workspace command probe for approval.");
    let mut pending = terminal.until("Would you like to run the following command?");
    pending.extend(read_master_for(&terminal.master, Duration::from_millis(250)));
    assert!(
        !contains(&pending, b"TROGONAI_PTY_ALLOWED"),
        "the command must not execute before approval"
    );
    assert!(!approved_marker.exists(), "approval must precede the effect");
    assert!(!denied_marker.exists());
    assert!(!ambient_approved_marker.exists());
    assert!(!ambient_denied_marker.exists());
    assert_eq!(
        provider.requests().len(),
        1,
        "the pending permission must not deliver a tool result"
    );
    write_master(&terminal.master, b"1");
    terminal.until("TROGONAI_PTY_ALLOW_TURN_DONE");
    let result = tool_result(&provider.request(1), "pty-allow");
    assert!(
        result.contains("TROGONAI_PTY_ALLOWED"),
        "the approved native tool must return its actual output: {result}"
    );
    let completed: serde_json::Value = serde_json::from_str(&result).expect("the native shell result is JSON");
    assert_eq!(completed["state"], "completed");
    assert_eq!(completed["exit_code"], 0);
    assert_eq!(
        completed["output_delta"],
        format!(
            "{}\n{}\nTROGONAI_PTY_ALLOWED\n",
            workspace.display(),
            profile.home().display()
        )
    );
    assert_eq!(
        std::fs::read(&approved_marker).expect("the approved effect is in the intended workspace"),
        b"TROGONAI_PTY_APPROVED_EFFECT\n"
    );
    assert!(!denied_marker.exists());
    assert!(!ambient_approved_marker.exists());
    assert!(!ambient_denied_marker.exists());

    terminal.submit("Offer the separate command probe so it can be denied.");
    let mut pending = terminal.until("Would you like to run the following command?");
    pending.extend(read_master_for(&terminal.master, Duration::from_millis(250)));
    assert!(!contains(&pending, b"TROGONAI_PTY_MUST_NOT_RUN"));
    assert!(!denied_marker.exists(), "the pending call must not start");
    assert!(!ambient_denied_marker.exists());
    assert_eq!(provider.requests().len(), 3, "allow-once must not grant the next call");
    write_master(&terminal.master, b"3");
    terminal.until("TROGONAI_PTY_DENY_TURN_DONE");
    let denied = tool_result(&provider.request(3), "pty-deny");
    assert!(trogonai_harness_contracts::is_permission_denied(&denied));
    assert_eq!(
        trogonai_harness_contracts::permission_denial_reason(&denied),
        Some(trogonai_harness_contracts::ToolPermissionDenialReason::UserDenied)
    );
    assert!(
        !denied.contains("TROGONAI_PTY_MUST_NOT_RUN"),
        "denied commands must not produce execution output"
    );
    assert_eq!(provider.requests().len(), 4);
    assert!(!denied_marker.exists(), "the denied call must never start");
    assert!(!ambient_approved_marker.exists());
    assert!(!ambient_denied_marker.exists());
    terminal_acceptance::persist_requests(&profile, &provider);
    terminal.finish();
    assert!(!denied_marker.exists(), "shutdown must not execute a denied call");
    assert!(!ambient_approved_marker.exists());
    assert!(!ambient_denied_marker.exists());
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_captured_shell_run_does_not_leak_cwd_environment_or_alias_state_into_the_next_call() {
    const TEST: &str = "a_captured_shell_run_does_not_leak_cwd_environment_or_alias_state_into_the_next_call";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "captured-state-set",
            name: "shell",
            arguments: serde_json::json!({
                "action": "run",
                "yield_time_ms": 1000,
                "command": "cd /; export TROGONAI_SHELL_LIFETIME_LEAK=changed; alias trogonai_lifetime_probe=':'; pwd -P; printf 'env:%s\\n' \"$TROGONAI_SHELL_LIFETIME_LEAK\"; alias trogonai_lifetime_probe >/dev/null 2>&1 && printf 'alias:present\\n'",
            }),
        },
        Reply::Text("TROGONAI_CAPTURED_STATE_SET"),
        Reply::Tool {
            id: "captured-state-check",
            name: "shell",
            arguments: serde_json::json!({
                "action": "run",
                "yield_time_ms": 1000,
                "command": "pwd -P; printf 'env:%s\\n' \"${TROGONAI_SHELL_LIFETIME_LEAK-unset}\"; if alias trogonai_lifetime_probe >/dev/null 2>&1; then printf 'alias:present\\n'; else printf 'alias:absent\\n'; fi",
            }),
        },
        Reply::Text("TROGONAI_CAPTURED_STATE_CHECKED"),
    ]);
    let profile = terminal_acceptance::Profile::new("captured-state", Some(provider.url()), false);
    let startup_counter = profile.home().join("captured-state-startup-runs");
    let startup =
        "export TROGONAI_SHELL_LIFETIME_LEAK=seed\nprintf 'startup\\n' >> \"$HOME/captured-state-startup-runs\"\n";
    for name in [".bash_profile", ".zshrc"] {
        std::fs::write(profile.home().join(name), startup).expect("the isolated user startup fixture is writable");
    }
    assert!(!startup_counter.exists());
    let trace = profile.home().join("captured-state-trace.internal.trogonai.md");
    let workspace = profile
        .home()
        .join("workspace")
        .canonicalize()
        .expect("the captured command workspace exists");
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start_with_environment(
        TEST,
        &profile,
        &["tui"],
        &[
            (
                "TROGONAI_AGENT_TRACE_LOG",
                trace.to_str().expect("the trace path is text"),
            ),
            ("TROGONAI_AGENT_TRACE_SCOPES", "core"),
        ],
    );
    terminal.submit("Run the command that changes only its own captured shell state.");
    terminal.until("Would you like to run the following command?");
    assert_eq!(provider.requests().len(), 1);
    write_master(&terminal.master, b"1");
    terminal.until("TROGONAI_CAPTURED_STATE_SET");
    let first: serde_json::Value = serde_json::from_str(&tool_result(&provider.request(1), "captured-state-set"))
        .expect("the first registered captured shell result is JSON");
    assert_eq!(first["state"], "completed", "{first}");
    assert_eq!(first["exit_code"], 0, "{first}");
    assert_eq!(first["output_delta"], "/\nenv:changed\nalias:present\n");
    assert_eq!(provider.requests().len(), 2);

    terminal.submit("Run the separate command that inspects its fresh captured shell state.");
    terminal.until("Would you like to run the following command?");
    assert_eq!(
        provider.requests().len(),
        3,
        "the first allow-once decision must not approve the next shell"
    );
    write_master(&terminal.master, b"1");
    terminal.until("TROGONAI_CAPTURED_STATE_CHECKED");
    let second: serde_json::Value = serde_json::from_str(&tool_result(&provider.request(3), "captured-state-check"))
        .expect("the next registered captured shell result is JSON");
    assert_eq!(second["state"], "completed", "{second}");
    assert_eq!(second["exit_code"], 0, "{second}");
    assert_eq!(
        second["output_delta"],
        format!("{}\nenv:seed\nalias:absent\n", workspace.display())
    );
    assert_eq!(provider.requests().len(), 4);
    terminal.finish();
    assert_eq!(
        std::fs::read_to_string(&startup_counter).expect("the actual user startup file ran"),
        "startup\n",
        "captured user startup must run once and its baseline must be replayed for both calls"
    );
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn the_release_tui_resumes_the_saved_conversation_in_a_fresh_native_process() {
    const TEST: &str = "the_release_tui_resumes_the_saved_conversation_in_a_fresh_native_process";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Text("TROGONAI_PTY_SAVED_ANSWER"),
        Reply::Text("TROGONAI_PTY_RESUMED_ANSWER"),
    ]);
    let profile = terminal_acceptance::Profile::new("resume", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first = AcceptancePty::start(TEST, &profile, &["tui"]);
    first.submit("Remember the PTY saved-session prompt.");
    first.until("TROGONAI_PTY_SAVED_ANSWER");
    let committed_deadline = Instant::now() + Duration::from_secs(5);
    let mut settlement = Vec::new();
    while Instant::now() < committed_deadline && !profile.has_committed_turn() {
        settlement.extend(read_master_for(&first.master, Duration::from_millis(20)));
    }
    assert!(
        profile.has_committed_turn(),
        "the first native turn must commit before the resume process starts: {}",
        String::from_utf8_lossy(&settlement)
    );
    first.finish();
    assert_eq!(profile.committed_turn_count(), 1);
    let id = profile.only_session_id();
    let resumed = AcceptancePty::start(TEST, &profile, &["resume", "--id", &id]);
    let mut restored = resumed.startup.clone();
    if !contains(&restored, b"TROGONAI_PTY_SAVED_ANSWER") {
        restored.extend(read_master_until(&resumed.master, Duration::from_secs(5), |bytes| {
            contains(bytes, b"TROGONAI_PTY_SAVED_ANSWER")
        }));
    }
    assert!(
        contains(&restored, b"TROGONAI_PTY_SAVED_ANSWER"),
        "the fresh native TUI must reconstruct the saved answer before another provider turn: {}",
        String::from_utf8_lossy(&restored)
    );
    assert_eq!(
        provider.requests().len(),
        1,
        "restoring the saved conversation must not make a provider request"
    );
    resumed.submit("Continue the PTY resumed-session prompt.");
    resumed.until("TROGONAI_PTY_RESUMED_ANSWER");
    let request = provider.request(1);
    let messages = request["messages"].as_array().expect("resumed conversation messages");
    assert!(messages.iter().any(|message| message["role"] == "user"
        && message["content"] == turn_guidance::guided("Remember the PTY saved-session prompt.")));
    assert!(
        messages
            .iter()
            .any(|message| message["role"] == "assistant" && message["content"] == "TROGONAI_PTY_SAVED_ANSWER")
    );
    assert!(messages.iter().any(|message| message["role"] == "user"
        && message["content"] == turn_guidance::guided("Continue the PTY resumed-session prompt.")));
    resumed.finish();
    assert_eq!(
        profile.only_session_id(),
        id,
        "resume must append to the same durable session"
    );
    assert_eq!(provider.requests().len(), 2);
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_fresh_native_resume_replays_the_actual_approved_command_output_without_reexecution() {
    const TEST: &str = "a_fresh_native_resume_replays_the_actual_approved_command_output_without_reexecution";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    assert_fresh_native_resume_command(TEST, ResumeStartup::Immediate);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_fresh_native_resume_waits_for_actual_command_replay_after_cold_mcp_startup() {
    const TEST: &str = "a_fresh_native_resume_waits_for_actual_command_replay_after_cold_mcp_startup";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    assert_fresh_native_resume_command(TEST, ResumeStartup::ColdMcp);
}

#[derive(Clone, Copy)]
enum ResumeStartup {
    Immediate,
    ColdMcp,
}

fn configure_echo_startup_delay(profile: &terminal_acceptance::Profile) -> PathBuf {
    let wire = profile.home().join("startup-delay-wire.internal.trogonai.md");
    let fixture = stale_tool_scenarios::fixture();
    let mcp = serde_json::json!({"mcp":{"startup":{"command":"/usr/bin/python3","args":["-I","-S",fixture,"stdio-echo-startup-delay",wire],"required":true}}});
    std::fs::write(profile.home().join(".trogonai-agent/mcp.json"), mcp.to_string()).unwrap();
    wire
}

fn assert_echo_startup_delay(wire: &Path) {
    let frames: Vec<serde_json::Value> = std::fs::read_to_string(wire)
        .expect("the actual startup fixture retained its wire")
        .lines()
        .map(|line| serde_json::from_str(line).expect("the actual wire frame is JSON"))
        .collect();
    let phase_time = |phase: &str| {
        frames
            .iter()
            .find(|frame| frame["fixture"] == phase)
            .and_then(|frame| frame["monotonic"].as_f64())
            .expect("the actual echo fixture must retain its initialization phase")
    };
    let initialized_after = phase_time("echo-startup-delay-ready") - phase_time("echo-startup-delay-start");
    assert!(
        initialized_after >= 2.0,
        "the actual startup hold took only {initialized_after} seconds"
    );
    assert!(frames.iter().all(|frame| frame["method"] != "tools/call"));
    eprintln!("actual echo startup delay={initialized_after:.3}s");
}

fn assert_fresh_native_resume_command(test_name: &str, startup: ResumeStartup) {
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Shell {
            id: "pty-resume-shell",
            command: "printf 'TROGONAI_%s\\n' 'PTY_REPLAYED_COMMAND'; printf 'once\\n' >> resume-command.executions",
        },
        Reply::Text("TROGONAI_PTY_COMMAND_SAVED"),
        Reply::Text("TROGONAI_PTY_COMMAND_RESUMED"),
    ]);
    let profile = terminal_acceptance::Profile::new("resume-command", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first = AcceptancePty::start(test_name, &profile, &["tui"]);
    first.submit("Run the exact command so its real output can be resumed.");
    first.until("Would you like to run the following command?");
    write_master(&first.master, b"1");
    first.until("TROGONAI_PTY_COMMAND_SAVED");
    let result = tool_result(&provider.request(1), "pty-resume-shell");
    let result: serde_json::Value = serde_json::from_str(&result).expect("the actual result is JSON");
    assert_eq!(result["output_delta"], "TROGONAI_PTY_REPLAYED_COMMAND\n");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !profile.has_committed_turn() {
        read_master_for(&first.master, Duration::from_millis(20));
    }
    assert!(profile.has_committed_turn());
    first.finish();
    assert_eq!(profile.committed_turn_count(), 1);
    let id = profile.only_session_id();
    let startup_wire = match startup {
        ResumeStartup::Immediate => None,
        ResumeStartup::ColdMcp => Some(configure_echo_startup_delay(&profile)),
    };
    let resumed = AcceptancePty::start(test_name, &profile, &["resume", "--id", &id]);
    let restored = resumed.until_all_with_prefix(
        &["TROGONAI_PTY_REPLAYED_COMMAND", "TROGONAI_PTY_COMMAND_SAVED"],
        resumed.startup.clone(),
    );
    assert!(contains(&restored, b"TROGONAI_PTY_REPLAYED_COMMAND"));
    assert!(contains(&restored, b"TROGONAI_PTY_COMMAND_SAVED"));
    if let Some(wire) = startup_wire {
        assert_echo_startup_delay(&wire);
    }
    assert_eq!(
        std::fs::read_to_string(profile.home().join("workspace/resume-command.executions"))
            .expect("the actual execution record exists"),
        "once\n"
    );
    assert_eq!(
        provider.requests().len(),
        2,
        "resume replay must not call a model or rerun its tool"
    );
    resumed.submit("Continue from the resumed command result.");
    resumed.until("TROGONAI_PTY_COMMAND_RESUMED");
    assert!(tool_result(&provider.request(2), "pty-resume-shell").contains("TROGONAI_PTY_REPLAYED_COMMAND"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && profile.committed_turn_count() < 2 {
        read_master_for(&resumed.master, Duration::from_millis(20));
    }
    assert_eq!(profile.committed_turn_count(), 2);
    resumed.finish();
    assert_eq!(profile.only_session_id(), id);
    assert_eq!(profile.committed_turn_count(), 2);
    assert_eq!(
        std::fs::read_to_string(profile.home().join("workspace/resume-command.executions"))
            .expect("the execution record remains"),
        "once\n"
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_mcp_menu_remove_requires_yes_and_retires_the_removed_server() {
    const TEST: &str = "native_mcp_menu_remove_requires_yes_and_retires_the_removed_server";
    // Only the changed cells are painted. The open question starts with another mark.
    const REMOVE_NOT_ASKED: &str = "  Remove\x1b[0m";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-menu-remove", Some(provider.url()), false);
    let fixture = mcp_acceptance::HttpFixture::start(profile.home());
    let other = mcp_acceptance::HttpFixture::start_named(profile.home(), "menu-unrelated-control");
    let path = profile.home().join(".trogonai-agent/mcp.json");
    std::fs::write(
        &path,
        serde_json::json!({"mcp":{
            "wire": fixture.configuration(), "zz-other": other.configuration()
        }})
        .to_string(),
    )
    .unwrap();
    let original = std::fs::read(&path).unwrap();
    let pty = AcceptancePty::start(TEST, &profile, &["tui"]);
    pty.submit("/mcp");
    pty.until("wire");
    write_master(&pty.master, b"\rd");
    pty.until("Remove wire from");
    // Each answer has to be on screen before the next key: an Esc still being
    // told apart from an escape sequence makes the next `d` Alt-D, and a question
    // closed and asked again between two paints prints nothing.
    write_master(&pty.master, b"\x1b[C\r");
    pty.until(REMOVE_NOT_ASKED);
    assert_eq!(std::fs::read(&path).unwrap(), original, "No preserves configuration");
    assert_eq!(fixture.deletes(), 0, "No preserves live authority");
    write_master(&pty.master, b"d");
    pty.until("Remove wire from");
    write_master(&pty.master, b"\x1b");
    pty.until(REMOVE_NOT_ASKED);
    assert_eq!(std::fs::read(&path).unwrap(), original, "Esc preserves configuration");
    assert_eq!(fixture.deletes(), 0, "Esc preserves live authority");
    write_master(&pty.master, b"d");
    pty.until("Remove wire from");
    std::fs::write(&path, b"invalid json").unwrap();
    write_master(&pty.master, b"\r");
    pty.until("MCP operation failed:");
    assert_eq!(fixture.deletes(), 0, "a failed write preserves live authority");
    assert_eq!(std::fs::read(&path).unwrap(), b"invalid json");
    std::fs::write(&path, &original).unwrap();
    write_master(&pty.master, b"d");
    pty.until("Remove wire from");
    write_master(&pty.master, b"\r");
    let output = read_master_until(&pty.master, CHILD_TIMEOUT, |_| fixture.deletes() > 0);
    let output = read_master_until_with_prefix(&pty.master, Duration::from_millis(700), output, |_| false);
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(
        saved["mcp"].get("wire").is_none(),
        "Yes removes the actual profile entry: {saved}"
    );
    assert_eq!(fixture.deletes(), 1, "Yes closes the original live session");
    assert_eq!(
        other.initializations(),
        1,
        "removing a different server preserves the original unrelated session"
    );
    assert_eq!(
        other.deletes(),
        0,
        "removing a different server does not close unrelated authority"
    );
    for unexpected in [
        b"MCP reloaded.".as_slice(),
        b"Removed MCP server",
        b"MCP operation failed:",
    ] {
        assert!(!contains(&output, unexpected), "successful menu mutations stay quiet");
    }
    write_master(&pty.master, b"\x1b[27u");
    read_master_for(&pty.master, Duration::from_millis(200));
    pty.finish();
    assert_eq!(other.deletes(), 1, "exit closes the preserved unrelated session");
    assert!(provider.requests().is_empty());
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_http_mcp_unchanged_reload_preserves_the_original_session_until_exit() {
    const TEST: &str = "native_http_mcp_unchanged_reload_preserves_the_original_session_until_exit";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-cleanup", Some(provider.url()), false);
    let fixture = mcp_acceptance::HttpFixture::start(profile.home());
    let pty = AcceptancePty::start(TEST, &profile, &["tui"]);
    assert_eq!(fixture.initializations(), 1, "the actual initial MCP session exists");
    assert_eq!(fixture.deletes(), 0);
    pty.submit("/mcp reload");
    pty.until("MCP reloaded.");
    assert_eq!(
        fixture.initializations(),
        1,
        "unchanged reload keeps the actual original session"
    );
    assert_eq!(
        fixture.deletes(),
        0,
        "unchanged reload does not delete the live session"
    );
    pty.finish();
    assert_eq!(fixture.deletes(), 1, "native exit awaits the original session DELETE");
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
fn native_mcp_reload_keeps_an_unchanged_server_when_another_endpoint_changes() {
    const TEST: &str = "native_mcp_reload_keeps_an_unchanged_server_when_another_endpoint_changes";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-partial-reload", Some(provider.url()), false);
    let alpha = mcp_acceptance::HttpFixture::start_named(profile.home(), "alpha-http-mcp-wire");
    let beta = mcp_acceptance::HttpFixture::start_named(profile.home(), "beta-http-mcp-wire");
    let settings = serde_json::json!({"mcp":{"alpha":alpha.configuration(),"beta":beta.configuration()}});
    std::fs::write(profile.home().join(".trogonai-agent/mcp.json"), settings.to_string()).unwrap();
    let pty = AcceptancePty::start(TEST, &profile, &["tui"]);
    assert_eq!(alpha.initializations(), 1);
    assert_eq!(beta.initializations(), 1);
    let replacement = mcp_acceptance::HttpFixture::start_named(profile.home(), "beta-replacement-http-mcp-wire");
    let settings = serde_json::json!({"mcp":{"alpha":alpha.configuration(),"beta":replacement.configuration()}});
    std::fs::write(profile.home().join(".trogonai-agent/mcp.json"), settings.to_string()).unwrap();
    pty.submit("/mcp reload");
    pty.until("MCP reloaded.");
    assert_eq!(
        alpha.initializations(),
        1,
        "an unrelated edit preserves the live alpha session"
    );
    assert_eq!(alpha.deletes(), 0, "alpha remains live until exit");
    assert_eq!(beta.deletes(), 1);
    assert_eq!(replacement.initializations(), 1);
    pty.finish();
    assert_eq!(alpha.deletes(), 1);
    assert_eq!(replacement.deletes(), 1);
    assert!(provider.requests().is_empty());
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_unchanged_reload_preserves_a_real_call_while_its_reply_is_gated() {
    exercise_gated_call_reload(
        "native_unchanged_reload_preserves_a_real_call_while_its_reply_is_gated",
        false,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_mcp_reload_preserves_a_gated_call_when_another_server_changes() {
    exercise_gated_call_reload(
        "native_mcp_reload_preserves_a_gated_call_when_another_server_changes",
        true,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_workspace_mcp_reload_preserves_profile_sessions_and_saved_trust() {
    const TEST: &str = "native_workspace_mcp_reload_preserves_profile_sessions_and_saved_trust";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![]);
    let profile = terminal_acceptance::Profile::new("mcp-workspace-reload", Some(provider.url()), false);
    let primary = mcp_acceptance::HttpFixture::start_named(profile.home(), "profile-workspace-control");
    let workspace = mcp_acceptance::HttpFixture::start_named(profile.home(), "workspace-reload-control");
    let primary_configuration = serde_json::json!({"mcp":{"profile":primary.configuration()}});
    let profile_path = profile.home().join(".trogonai-agent/mcp.json");
    std::fs::write(&profile_path, primary_configuration.to_string()).unwrap();
    let workspace_path = profile.workspace().join(".mcp.json");
    let mut workspace_configuration = serde_json::json!({"mcpServers":{
        "workspace":workspace.configuration(), "pending":workspace.configuration(),
        "rejected":workspace.configuration(), "profile":workspace.configuration()
    }});
    std::fs::write(&workspace_path, workspace_configuration.to_string()).unwrap();
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    let workspace_key = profile.workspace().to_str().unwrap().to_owned();
    settings["workspaces"][&workspace_key] =
        serde_json::json!({"enabledMcpjsonServers":["workspace"], "disabledMcpjsonServers":["rejected"]});
    std::fs::write(&settings_path, settings.to_string()).unwrap();
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    let mut vt = prompt_vt::TerminalHistory::new(24, 80);
    vt.feed(&terminal.startup);
    wait_for_count("startup connects the profile server", 1, || primary.initializations());
    wait_for_count(
        "only the explicitly approved workspace entry may connect; profile collisions, pending and rejected siblings do not connect",
        1,
        || workspace.initializations(),
    );
    let replacement = mcp_acceptance::HttpFixture::start_named(profile.home(), "workspace-reload-replacement");
    std::fs::write(&profile_path, primary_configuration.to_string()).unwrap();
    workspace_configuration["mcpServers"]["workspace"] = replacement.configuration();
    std::fs::write(&workspace_path, workspace_configuration.to_string()).unwrap();
    terminal.submit("/mcp reload");
    wait_for_reload_notices(&terminal, &mut vt, 1);
    wait_for_count("the reload retires the replaced workspace connection", 1, || {
        workspace.deletes()
    });
    wait_for_count("the reload connects the replacement", 1, || {
        replacement.initializations()
    });
    assert_eq!(primary.initializations(), 1);
    assert_eq!(primary.deletes(), 0);
    settings["workspaces"][&workspace_key]["enabledMcpjsonServers"] = serde_json::json!([]);
    std::fs::write(&settings_path, settings.to_string()).unwrap();
    terminal.submit("/mcp reload");
    wait_for_reload_notices(&terminal, &mut vt, 2);
    wait_for_count("saved trust withdrawal retires the approved connection", 1, || {
        replacement.deletes()
    });
    assert_eq!(replacement.initializations(), 1, "pending authority cannot reconnect");
    assert_eq!(primary.initializations(), 1);
    settings["workspaces"][&workspace_key]["enabledMcpjsonServers"] = serde_json::json!(["workspace"]);
    std::fs::write(&settings_path, settings.to_string()).unwrap();
    terminal.submit("/mcp reload");
    wait_for_reload_notices(&terminal, &mut vt, 3);
    wait_for_count("explicit reapproval grants a fresh connection", 2, || {
        replacement.initializations()
    });
    assert_eq!(primary.initializations(), 1);
    assert_eq!(workspace.initializations(), 1, "unapproved siblings never initialized");
    terminal.finish();
    assert_eq!(primary.deletes(), 1);
    assert_eq!(replacement.deletes(), 2);
    assert!(provider.requests().is_empty());
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_exit_closes_an_established_session_still_owned_by_reload_startup() {
    const TEST: &str = "native_exit_closes_an_established_session_still_owned_by_reload_startup";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![]);
    let profile = terminal_acceptance::Profile::new("mcp-exit-startup", Some(provider.url()), false);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    let gate = profile.home().join("exit-startup-catalog-gate");
    let starting = mcp_acceptance::HttpFixture::start_named_with_environment(
        profile.home(),
        "exit-startup-held",
        &[("TROGONAI_AGENT_MCP_FIXTURE_CATALOG_GATE", gate.to_str().unwrap())],
    );
    std::fs::write(
        profile.home().join(".trogonai-agent/mcp.json"),
        serde_json::json!({"mcp":{"starting":starting.configuration()}}).to_string(),
    )
    .unwrap();
    terminal.submit("/mcp reload");
    read_master_until(&terminal.master, CHILD_TIMEOUT, |_| {
        starting
            .frames()
            .iter()
            .any(|frame| frame["fixture"] == "catalog-gate-entered")
    });
    assert!(
        starting
            .frames()
            .iter()
            .any(|frame| frame["fixture"] == "catalog-gate-entered"),
        "startup must own an established session before exit"
    );
    assert_eq!(starting.initializations(), 1);
    assert_eq!(starting.deletes(), 0);
    terminal.finish();
    assert_eq!(
        starting.deletes(),
        1,
        "exit must await concrete startup ownership, not just the connecting placeholder"
    );
    assert!(provider.requests().is_empty());
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_superseding_reload_starts_an_independent_server_before_a_gated_predecessor_finishes() {
    const TEST: &str = "native_superseding_reload_starts_an_independent_server_before_a_gated_predecessor_finishes";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![]);
    let profile = terminal_acceptance::Profile::new("mcp-superseding-reload", Some(provider.url()), false);
    let kept = mcp_acceptance::HttpFixture::start_named(profile.home(), "superseding-kept");
    let path = profile.home().join(".trogonai-agent/mcp.json");
    let configuration = serde_json::json!({"mcp":{"kept":kept.configuration()}});
    std::fs::write(&path, configuration.to_string()).unwrap();
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    let gate = profile.home().join("superseded-catalog-gate");
    let order_log = profile.home().join("session-order.internal.trogonai.md");
    let superseded = mcp_acceptance::HttpFixture::start_named_with_environment(
        profile.home(),
        "superseding-held",
        &[
            ("TROGONAI_AGENT_MCP_FIXTURE_CATALOG_GATE", gate.to_str().unwrap()),
            ("TROGONAI_AGENT_MCP_FIXTURE_ORDER_LOG", order_log.to_str().unwrap()),
        ],
    );
    std::fs::write(
        &path,
        serde_json::json!({"mcp":{"kept":kept.configuration(), "changing":superseded.configuration()}}).to_string(),
    )
    .unwrap();
    terminal.submit("/mcp reload");
    read_master_until(&terminal.master, CHILD_TIMEOUT, |_| {
        superseded
            .frames()
            .iter()
            .any(|frame| frame["fixture"] == "catalog-gate-entered")
    });
    assert!(
        superseded
            .frames()
            .iter()
            .any(|frame| frame["fixture"] == "catalog-gate-entered"),
        "the first startup must be held after the session was established"
    );
    let replacement = mcp_acceptance::HttpFixture::start_named_with_environment(
        profile.home(),
        "superseding-replacement",
        &[("TROGONAI_AGENT_MCP_FIXTURE_ORDER_LOG", order_log.to_str().unwrap())],
    );
    let independent = mcp_acceptance::HttpFixture::start_named(profile.home(), "superseding-independent");
    std::fs::write(&path, serde_json::json!({"mcp":{"kept":kept.configuration(), "changing":replacement.configuration(), "independent":independent.configuration()}}).to_string()).unwrap();
    terminal.submit("/mcp reload");
    read_master_until(&terminal.master, CHILD_TIMEOUT, |_| independent.initializations() == 1);
    assert_eq!(
        independent.initializations(),
        1,
        "an unrelated startup progresses before the old response is released"
    );
    read_master_until(&terminal.master, CHILD_TIMEOUT, |_| {
        replacement.initializations() == 1
            && std::fs::read_to_string(&order_log).ok().is_some_and(|contents| {
                contents
                    .lines()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .any(|frame| {
                        frame["fixture"] == "session-initialize"
                            && frame["origin"]
                                .as_str()
                                .is_some_and(|origin| origin.contains("superseding-replacement"))
                    })
            })
    });
    assert_eq!(
        replacement.initializations(),
        1,
        "cancelling the old catalog wait allows its successor to start"
    );
    assert_eq!(
        superseded.deletes(),
        1,
        "the established obsolete session is closed before the successor starts"
    );
    let order: Vec<serde_json::Value> = std::fs::read_to_string(order_log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let retired_at = order
        .iter()
        .position(|frame| {
            frame["fixture"] == "session-delete" && frame["origin"].as_str().unwrap().contains("superseding-held")
        })
        .unwrap();
    let started_at = order
        .iter()
        .position(|frame| {
            frame["fixture"] == "session-initialize"
                && frame["origin"].as_str().unwrap().contains("superseding-replacement")
        })
        .unwrap();
    assert!(
        retired_at < started_at,
        "the ordered wire log proves DELETE precedes the same-name successor's initialize: {order:?}"
    );
    assert_eq!(kept.initializations(), 1);
    assert_eq!(kept.deletes(), 0);
    std::fs::OpenOptions::new()
        .write(true)
        .open(gate)
        .unwrap()
        .write_all(b"release")
        .unwrap();
    terminal.until("MCP reloaded.");
    assert_eq!(replacement.initializations(), 1);
    assert_eq!(
        superseded.deletes(),
        1,
        "an obsolete initialized session is closed before replacement publication"
    );
    assert_eq!(replacement.deletes(), 0);
    assert_eq!(kept.initializations(), 1);
    terminal.finish();
    assert_eq!(kept.deletes(), 1);
    assert_eq!(replacement.deletes(), 1);
    assert_eq!(independent.deletes(), 1);
    assert!(provider.requests().is_empty());
}

fn exercise_gated_call_reload(test: &'static str, change_other: bool) {
    if acceptance_child_or_skip(test) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "gated-search",
            name: "capability_search",
            arguments: serde_json::json!({"query":"mcp_wire_slow","server":"wire"}),
        },
        Reply::Tool {
            id: "gated-select",
            name: "mcp_select_tool",
            arguments: serde_json::json!({"name":"mcp_wire_slow"}),
        },
        Reply::Tool {
            id: "gated-call",
            name: "mcp_wire_slow",
            arguments: serde_json::json!({}),
        },
        Reply::Text("TROGONAI_RELOAD_GATED_CALL_FINISHED"),
    ]);
    let profile = terminal_acceptance::Profile::new("mcp-gated-reload", Some(provider.url()), false);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["permission"] =
        serde_json::json!({"*":"deny","capability_search":"allow","mcp_select_tool":"allow","mcp_wire_slow":"allow"});
    std::fs::write(settings_path, settings.to_string()).unwrap();
    let gate = profile.home().join("tool-reply-gate");
    let fixture = mcp_acceptance::HttpFixture::start_named_with_environment(
        profile.home(),
        "gated-http-mcp-wire",
        &[("TROGONAI_AGENT_MCP_FIXTURE_TOOL_GATE", gate.to_str().unwrap())],
    );
    let other = change_other.then(|| mcp_acceptance::HttpFixture::start_named(profile.home(), "other-gated-reload"));
    let mut configuration = serde_json::json!({"mcp":{"wire":fixture.configuration()}});
    if let Some(other) = &other {
        configuration["mcp"]["other"] = other.configuration();
    }
    std::fs::write(
        profile.home().join(".trogonai-agent/mcp.json"),
        configuration.to_string(),
    )
    .unwrap();
    let terminal = AcceptancePty::start(test, &profile, &["tui"]);
    terminal.submit("Run the controlled gated MCP request.");
    let output = read_master_until(&terminal.master, CHILD_TIMEOUT, |_| {
        fixture
            .frames()
            .iter()
            .any(|frame| frame["fixture"] == "tool-gate-entered")
    });
    assert!(
        fixture
            .frames()
            .iter()
            .any(|frame| frame["fixture"] == "tool-gate-entered"),
        "the real tool call never reached its gate: {}",
        String::from_utf8_lossy(&output)
    );
    assert_eq!(
        fixture.initializations(),
        1,
        "the gated call uses the original session before reload"
    );
    let replacement = other
        .as_ref()
        .map(|_| mcp_acceptance::HttpFixture::start_named(profile.home(), "other-gated-replacement"));
    if let Some(replacement) = &replacement {
        configuration["mcp"]["other"] = replacement.configuration();
        std::fs::write(
            profile.home().join(".trogonai-agent/mcp.json"),
            configuration.to_string(),
        )
        .unwrap();
    }
    terminal.submit("/mcp reload");
    terminal.until("MCP reloaded.");
    assert_eq!(
        fixture.initializations(),
        1,
        "reload must retain the session borrowed by the gated call"
    );
    if let Some(other) = &other {
        assert_eq!(
            other.deletes(),
            1,
            "the changed endpoint retires while the unrelated call remains held"
        );
        assert_eq!(replacement.as_ref().unwrap().initializations(), 1);
    }
    assert_eq!(
        provider.request_count(),
        3,
        "the model cannot continue before the tool gate opens"
    );
    std::fs::OpenOptions::new()
        .write(true)
        .open(gate)
        .unwrap()
        .write_all(b"release")
        .unwrap();
    terminal.until("TROGONAI_RELOAD_GATED_CALL_FINISHED");
    assert!(tool_result(&provider.request(3), "gated-call").contains("wire-gated-call-confirmed"));
    terminal.finish();
    assert_eq!(fixture.deletes(), 1);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_failed_required_reload_withdraws_changed_authority_and_preserves_unaffected_servers() {
    const TEST: &str = "native_failed_required_reload_withdraws_changed_authority_and_preserves_unaffected_servers";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("mcp-required-reload", Some(provider.url()), false);
    let original = mcp_acceptance::HttpFixture::start(profile.home());
    let kept = mcp_acceptance::HttpFixture::start_named(profile.home(), "required-reload-kept");
    let path = profile.home().join(".trogonai-agent/mcp.json");
    std::fs::write(
        &path,
        serde_json::json!({"mcp":{
            "wire":original.configuration(), "kept":kept.configuration()
        }})
        .to_string(),
    )
    .unwrap();
    let pty = AcceptancePty::start(TEST, &profile, &["tui"]);
    assert_eq!(original.initializations(), 1);
    assert_eq!(kept.initializations(), 1);
    let candidate = mcp_acceptance::HttpFixture::start_named(profile.home(), "required-reload-replacement");
    std::fs::write(
        &path,
        serde_json::json!({"mcp":{
            "wire":candidate.configuration(), "kept":kept.configuration(),
            "zz-required-failure":{"command":"/bin/sh","args":["-c","exit 1"],"required":true}
        }})
        .to_string(),
    )
    .unwrap();
    pty.submit("/mcp reload");
    pty.until("MCP reloaded, but some servers are unavailable.");
    assert_eq!(
        original.deletes(),
        1,
        "changed authority is withdrawn even when another required server fails"
    );
    assert_eq!(
        candidate.initializations(),
        1,
        "the healthy replacement remains available"
    );
    assert_eq!(candidate.deletes(), 0);
    assert_eq!(kept.initializations(), 1);
    assert_eq!(
        kept.deletes(),
        0,
        "the failed required sibling cannot retire an unchanged session"
    );
    std::fs::write(
        &path,
        serde_json::json!({"mcp":{
            "wire":original.configuration(), "kept":kept.configuration()
        }})
        .to_string(),
    )
    .unwrap();
    pty.submit("/mcp reload");
    pty.until("MCP reloaded.");
    assert_eq!(original.initializations(), 2);
    assert_eq!(original.deletes(), 1);
    assert_eq!(candidate.deletes(), 1);
    assert_eq!(kept.initializations(), 1);
    assert_eq!(kept.deletes(), 0);
    pty.finish();
    assert_eq!(original.deletes(), 2);
    assert_eq!(candidate.deletes(), 1);
    assert_eq!(kept.deletes(), 1);
    assert!(provider.requests().is_empty());
}

#[test]
fn standalone_ask_http_mcp_exit_awaits_its_session_delete() {
    assert_standalone_http_mcp_cleanup(Duration::ZERO);
}

#[test]
fn standalone_ask_http_mcp_exit_awaits_its_session_delete_after_delayed_completion() {
    assert_standalone_http_mcp_cleanup(Duration::from_secs(6));
}

struct AskPipeCapture {
    bytes: Arc<Mutex<Vec<u8>>>,
    reader: std::thread::JoinHandle<std::io::Result<()>>,
}

impl AskPipeCapture {
    fn start(mut input: impl std::io::Read + Send + 'static) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&bytes);
        let reader = std::thread::spawn(move || {
            let mut chunk = [0_u8; 4096];
            loop {
                match input.read(&mut chunk) {
                    Ok(0) => return Ok(()),
                    Ok(count) => captured
                        .lock()
                        .expect("captured ask pipe")
                        .extend_from_slice(&chunk[..count]),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
        });
        Self { bytes, reader }
    }

    fn finish(self) -> Vec<u8> {
        self.reader
            .join()
            .expect("ask pipe reader remains available")
            .expect("the actual ask output is readable");
        self.bytes.lock().expect("captured ask pipe").clone()
    }
}

fn assert_standalone_http_mcp_cleanup(completion_delay: Duration) {
    let provider = terminal_acceptance::Provider::new(vec![
        terminal_acceptance::Reply::Tool {
            id: "ask-mcp-find",
            name: "capability_search",
            arguments: serde_json::json!({"query":"wire echo","server":"wire"}),
        },
        terminal_acceptance::Reply::HeldTextWithDelayedCompletion {
            text: "TROGONAI_ASK_HTTP_CLEANUP_OK",
            delay: completion_delay,
        },
    ]);
    let profile = terminal_acceptance::Profile::new("ask-mcp-cleanup", Some(provider.url()), false);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&settings_path).expect("isolated fixture settings exist"))
            .expect("isolated settings are JSON");
    settings["permission"] = serde_json::json!({"*":"deny","capability_search":"allow"});
    std::fs::write(settings_path, settings.to_string()).expect("isolated settings own the read-only search grant");
    let fixture = mcp_acceptance::HttpFixture::start(profile.home());
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
        command.args(["-p", &terminal_acceptance::sandbox_policy(profile.home())]);
        command.arg(terminal_acceptance::agent_binary());
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = std::process::Command::new(terminal_acceptance::agent_binary());
    let mut child = command
        .args(["ask", "Return the controlled cleanup answer without executing tools."])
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
        .expect("the actual isolated ask process starts");
    let stdout = AskPipeCapture::start(child.stdout.take().expect("captured ask stdout"));
    let stderr = AskPipeCapture::start(child.stderr.take().expect("captured ask stderr"));
    let result = (|| -> Result<std::process::ExitStatus, String> {
        let startup = Instant::now();
        while provider.request_count() == 0 {
            if startup.elapsed() >= CHILD_TIMEOUT {
                return Err("standalone ask never reached its first provider request".into());
            }
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                return Err(format!(
                    "standalone ask exited before its first provider request: {status:?}"
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let response = Instant::now();
        let mut released = false;
        loop {
            if provider.request_count() == 2 && !released {
                provider.finish_held_request(2);
                released = true;
            }
            if let Some(elapsed) = provider.held_completion_elapsed(2) {
                if elapsed < completion_delay {
                    return Err(format!(
                        "the final response delay was not exercised: {elapsed:?} < {completion_delay:?}"
                    ));
                }
                break;
            }
            if response.elapsed() >= CHILD_TIMEOUT {
                return Err("standalone ask never completed its actual final provider response".into());
            }
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                return Err(format!(
                    "standalone ask exited before its final provider response completed: {status:?}"
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let shutdown = Instant::now();
        loop {
            if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
                return Ok(status);
            }
            if shutdown.elapsed() >= Duration::from_secs(5) {
                return Err(
                    "standalone ask did not settle within five seconds after its actual final response completed"
                        .into(),
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            let status_before_cleanup = child.try_wait();
            let _ = child.kill();
            let _ = child.wait();
            let output = stdout.finish();
            let diagnostics = stderr.finish();
            panic!(
                "{error}; child_before_cleanup={status_before_cleanup:?}; requests={}; completion={:?}; stdout={}; stderr={}; wire={:?}",
                provider.request_count(),
                provider.held_completion_elapsed(2),
                String::from_utf8_lossy(&output),
                String::from_utf8_lossy(&diagnostics),
                fixture.frames()
            );
        }
    };
    let output = stdout.finish();
    let diagnostics = stderr.finish();
    assert!(status.success(), "{}", String::from_utf8_lossy(&diagnostics));
    assert!(contains(&output, b"TROGONAI_ASK_HTTP_CLEANUP_OK"));
    assert_eq!(provider.request_count(), 2);
    assert_eq!(
        fixture.initializations(),
        1,
        "ask connected the actual configured MCP transport"
    );
    assert_eq!(fixture.deletes(), 1, "ask shutdown awaits its actual session DELETE");
}

fn read_terminal_ask_prompt(
    master: &OwnedFd,
    shepherd: &Shepherd,
    provider: &terminal_acceptance::Provider,
    wire: &Path,
    done: impl Fn(&[u8]) -> bool,
) -> Vec<u8> {
    let startup_started = Instant::now();
    let mut output = read_master_until(master, CHILD_TIMEOUT, |_| !provider.requests().is_empty());
    let startup_elapsed = startup_started.elapsed();
    let startup_ready = !provider.requests().is_empty();
    let question_started = Instant::now();
    if startup_ready {
        output = read_master_until_with_prefix(master, CHILD_TIMEOUT, output, &done);
    }
    let question_elapsed = question_started.elapsed();
    if !startup_ready || !done(&output) {
        eprintln!(
            "initial terminal ask prompt absent: startup_ready={startup_ready} startup_elapsed={startup_elapsed:?} question_elapsed={question_elapsed:?} output={} stderr={} provider={:?} wire={}",
            String::from_utf8_lossy(&output),
            shepherd.stderr_buffer.lock().expect("shepherd stderr"),
            provider.requests(),
            std::fs::read_to_string(wire).unwrap_or_default()
        );
    }
    assert!(startup_ready, "the actual ask must reach its first provider request");
    output
}

fn start_terminal_ask(test: &str, profile: &terminal_acceptance::Profile) -> (OwnedFd, Shepherd) {
    start_terminal_ask_with_environment(test, profile, &[])
}

fn start_terminal_ask_with_environment(
    test: &str,
    profile: &terminal_acceptance::Profile,
    environment: &[(&str, &str)],
) -> (OwnedFd, Shepherd) {
    let Pty { master, slave } = pty::open_pty().expect("a PTY is available");
    let shepherd = spawn_shepherd_with_environment(
        test,
        profile.home(),
        slave,
        Some(&["ask", "Run the controlled terminal acceptance request."]),
        environment,
    );
    assert!(
        wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT).is_some(),
        "the actual ask process receives its controlling terminal"
    );
    (master, shepherd)
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn standalone_terminal_ask_displays_the_actual_assistant_answer() {
    const TEST: &str = "standalone_terminal_ask_displays_the_actual_assistant_answer";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider =
        terminal_acceptance::Provider::new(vec![terminal_acceptance::Reply::Text("TROGONAI_ASK_TERMINAL_ANSWER")]);
    let profile = terminal_acceptance::Profile::new("ask-terminal-answer", Some(provider.url()), false);
    let (master, mut shepherd) = start_terminal_ask(TEST, &profile);
    let output = read_master_until(&master, CHILD_TIMEOUT, |bytes| {
        contains(bytes, b"TROGONAI_ASK_TERMINAL_ANSWER")
    });
    let exit = shepherd.wait_for_exit_while_draining(&master, CHILD_TIMEOUT);
    if exit.is_none() {
        shepherd.force_kill();
    }
    assert!(exit.is_some_and(|exit| exit.success()));
    assert!(
        contains(&output, b"TROGONAI_ASK_TERMINAL_ANSWER"),
        "TTY stdout must show the real assistant answer: {}",
        String::from_utf8_lossy(&output)
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn standalone_terminal_ask_answers_a_real_mcp_form_before_the_model_continues() {
    const TEST: &str = "standalone_terminal_ask_answers_a_real_mcp_form_before_the_model_continues";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = mcp_form_provider();
    let profile = terminal_acceptance::Profile::new("ask-terminal-form", Some(provider.url()), false);
    let wire = configure_mcp_form_fixture(&profile);
    let (master, mut shepherd) = start_terminal_ask(TEST, &profile);
    let form = read_terminal_ask_prompt(&master, &shepherd, &provider, &wire, |bytes| {
        contains(bytes, b"Pick the wire acceptance colour")
    });
    if !contains(&form, b"Pick the wire acceptance colour") {
        shepherd.force_kill();
        panic!(
            "the negotiated real MCP form must reach the ask terminal: {} wire={}",
            String::from_utf8_lossy(&form),
            std::fs::read_to_string(&wire).unwrap_or_default()
        );
    }
    write_master(&master, b"1\r");
    let review = read_master_until(&master, CHILD_TIMEOUT, |bytes| contains(bytes, b"Submit"));
    assert!(contains(&review, b"Submit"), "{}", String::from_utf8_lossy(&review));
    write_master(&master, b"1\r");
    let output = read_master_until(&master, CHILD_TIMEOUT, |bytes| {
        contains(bytes, b"TROGONAI_ASK_FORM_ANSWERED")
    });
    let exit = shepherd.wait_for_exit_while_draining(&master, CHILD_TIMEOUT);
    if exit.is_none() {
        shepherd.force_kill();
    }
    assert!(exit.is_some_and(|exit| exit.success()));
    assert!(contains(&output, b"TROGONAI_ASK_FORM_ANSWERED"));
    assert!(tool_result(&provider.request(3), "form-call").contains("wire-form-confirmed"));
    let frames = std::fs::read_to_string(wire).unwrap();
    assert!(frames.contains("\"action\": \"accept\""));
    assert!(!frames.contains("Method not found"));
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_shows_mcp_progress_while_the_tool_is_still_running() {
    const TEST: &str = "native_tui_shows_mcp_progress_while_the_tool_is_still_running";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    run_native_mcp_progress(TEST, false);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_cancels_mcp_progress_and_accepts_the_next_turn() {
    const TEST: &str = "native_tui_cancels_mcp_progress_and_accepts_the_next_turn";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    run_native_mcp_progress(TEST, true);
}

fn run_native_mcp_progress(test: &str, cancel: bool) {
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "progress-search",
            name: "capability_search",
            arguments: serde_json::json!({"query":"mcp_wire_ask_progress","server":"wire"}),
        },
        Reply::Tool {
            id: "progress-select",
            name: "mcp_select_tool",
            arguments: serde_json::json!({"name":"mcp_wire_ask_progress"}),
        },
        Reply::Tool {
            id: "progress-call",
            name: "mcp_wire_ask_progress",
            arguments: serde_json::json!({}),
        },
        Reply::Text("TROGONAI_PROGRESS_FINISHED"),
    ]);
    let profile = terminal_acceptance::Profile::new("tui-progress", Some(provider.url()), false);
    let wire = configure_mcp_question_fixture(&profile, "progress");
    provider.retain_requests(&profile);
    let workflow_deadline = Instant::now() + WORKFLOW_TIMEOUT;
    let terminal = AcceptancePty::start(test, &profile, &["tui"]);
    let tui = ApprovalOwnedProcess::capture(terminal.pid);
    terminal.submit("Run the controlled terminal acceptance request.");
    let output = read_master_until(&terminal.master, Duration::from_secs(8), |bytes| {
        contains(bytes, b"Wire indexing in flight")
    });
    assert!(
        contains(&output, b"Wire indexing in flight"),
        "running MCP progress missing: {} wire={}",
        String::from_utf8_lossy(&output),
        std::fs::read_to_string(&wire).unwrap_or_default()
    );
    assert_eq!(provider.request_count(), 3, "progress must precede completion");
    assert!(!Path::new(&format!("{}.release", wire.display())).exists());
    if cancel {
        send_ctrl_c(&terminal.master);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&wire)
            .unwrap_or_default()
            .contains("notifications/cancelled")
        {
            assert!(Instant::now() < deadline, "the actual MCP request must be cancelled");
            read_master_for(&terminal.master, Duration::from_millis(20));
        }
        read_master_for(&terminal.master, Duration::from_millis(100));
        assert_eq!(
            provider.request_count(),
            3,
            "cancellation must not resume this tool turn"
        );
        terminal.submit("Complete the next turn after cancellation.");
        wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_PROGRESS_FINISHED");
        assert_eq!(provider.request_count(), 4);
    } else {
        std::fs::write(format!("{}.release", wire.display()), "release").unwrap();
        wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_PROGRESS_FINISHED");
        assert!(tool_result(&provider.request(3), "progress-call").contains("wire-progress-complete"));
    }
    let calls = std::fs::read_to_string(&wire)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|frame| frame["method"] == "tools/call")
        .count();
    assert_eq!(calls, 1);
    terminal.finish();
}

fn mcp_form_provider() -> terminal_acceptance::Provider {
    terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "form-search",
            name: "capability_search",
            arguments: serde_json::json!({"query":"mcp_wire_ask_form","server":"wire"}),
        },
        Reply::Tool {
            id: "form-select",
            name: "mcp_select_tool",
            arguments: serde_json::json!({"name":"mcp_wire_ask_form"}),
        },
        Reply::Tool {
            id: "form-call",
            name: "mcp_wire_ask_form",
            arguments: serde_json::json!({}),
        },
        Reply::Text("TROGONAI_ASK_FORM_ANSWERED"),
    ])
}

fn configure_mcp_form_fixture(profile: &terminal_acceptance::Profile) -> PathBuf {
    configure_mcp_question_fixture(profile, "form")
}

fn configure_mcp_question_fixture(profile: &terminal_acceptance::Profile, kind: &str) -> PathBuf {
    configure_mcp_question_fixture_with_mode(profile, kind, &format!("stdio-{kind}"))
}

fn configure_mcp_question_fixture_with_mode(
    profile: &terminal_acceptance::Profile,
    kind: &str,
    fixture_mode: &str,
) -> PathBuf {
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["permission"] = serde_json::json!({"*":"deny","capability_search":"allow","mcp_select_tool":"allow"});
    settings["permission"][format!("mcp_wire_ask_{kind}")] = serde_json::json!("allow");
    std::fs::write(settings_path, settings.to_string()).unwrap();
    let wire = profile.home().join(format!("{kind}-wire.internal.trogonai.md"));
    let fixture = stale_tool_scenarios::fixture();
    let mcp = serde_json::json!({"mcp":{"wire":{"command":"/usr/bin/python3","args":["-I","-S",fixture,fixture_mode,wire],"required":true}}});
    std::fs::write(profile.home().join(".trogonai-agent/mcp.json"), mcp.to_string()).unwrap();
    wire
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn standalone_terminal_ask_withdraws_a_server_abandoned_question_without_input() {
    const TEST: &str = "standalone_terminal_ask_withdraws_a_server_abandoned_question_without_input";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    assert_standalone_terminal_ask_abandonment(TEST, "stdio-abandon");
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn standalone_terminal_ask_withdraws_a_question_after_cold_mcp_startup() {
    const TEST: &str = "standalone_terminal_ask_withdraws_a_question_after_cold_mcp_startup";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    assert_standalone_terminal_ask_abandonment(TEST, "stdio-abandon-cold-initialize");
}

fn assert_standalone_terminal_ask_abandonment(test: &str, fixture_mode: &str) {
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "abandon-search",
            name: "capability_search",
            arguments: serde_json::json!({"query":"mcp_wire_ask_abandon","server":"wire"}),
        },
        Reply::Tool {
            id: "abandon-select",
            name: "mcp_select_tool",
            arguments: serde_json::json!({"name":"mcp_wire_ask_abandon"}),
        },
        Reply::Tool {
            id: "abandon-call",
            name: "mcp_wire_ask_abandon",
            arguments: serde_json::json!({}),
        },
        Reply::Text("TROGONAI_ASK_ABANDON_CLEAR"),
    ]);
    let profile = terminal_acceptance::Profile::new("ask-abandon", Some(provider.url()), false);
    let wire = configure_mcp_question_fixture_with_mode(&profile, "abandon", fixture_mode);
    let (master, mut shepherd) = start_terminal_ask(test, &profile);
    let question = read_terminal_ask_prompt(&master, &shepherd, &provider, &wire, |bytes| {
        contains(bytes, b"Pick the wire acceptance colour")
    });
    assert!(contains(&question, b"Pick the wire acceptance colour"));
    let output = read_master_until_with_prefix(&master, CHILD_TIMEOUT, question, |bytes| {
        contains(bytes, b"TROGONAI_ASK_ABANDON_CLEAR")
    });
    if !contains(&output, b"TROGONAI_ASK_ABANDON_CLEAR") {
        shepherd.force_kill();
        panic!(
            "the actual server cancellation must unblock terminal ask without input: {} wire={}",
            String::from_utf8_lossy(&output),
            std::fs::read_to_string(wire).unwrap_or_default()
        );
    }
    let exit = shepherd.wait_for_exit_while_draining(&master, CHILD_TIMEOUT);
    if exit.is_none() {
        shepherd.force_kill();
    }
    assert!(exit.is_some_and(|exit| exit.success()), "exit={exit:?}");
    assert!(tool_result(&provider.request(3), "abandon-call").contains("wire-question-abandoned"));
    let frames = std::fs::read_to_string(wire).unwrap();
    assert!(
        !frames
            .lines()
            .any(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["id"] == 1000)
    );
    if fixture_mode == "stdio-abandon-cold-initialize" {
        let frames: Vec<serde_json::Value> = frames.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let phase_time = |phase: &str| {
            frames
                .iter()
                .find(|frame| frame["fixture"] == phase)
                .and_then(|frame| frame["monotonic"].as_f64())
                .expect("the actual fixture must retain its cold initialization phase")
        };
        let initialized_after = phase_time("cold-initialize-ready") - phase_time("cold-initialize-start");
        assert!(
            initialized_after >= 6.0,
            "the actual cold initialization took only {initialized_after} seconds"
        );
    }
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn standalone_terminal_ask_shares_permission_and_form_input_without_stealing() {
    const TEST: &str = "standalone_terminal_ask_shares_permission_and_form_input_without_stealing";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = mcp_form_provider();
    let profile = terminal_acceptance::Profile::new("ask-permission-form", Some(provider.url()), false);
    let wire = configure_mcp_form_fixture(&profile);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["permission_mode"] = serde_json::json!("ask");
    settings["permission"]["mcp_wire_ask_form"] = serde_json::json!("ask");
    std::fs::write(settings_path, settings.to_string()).unwrap();
    let (master, mut shepherd) = start_terminal_ask(TEST, &profile);
    let permission = read_terminal_ask_prompt(&master, &shepherd, &provider, &wire, |bytes| {
        contains(bytes, b"Approve? [y/N]")
    });
    assert!(
        contains(&permission, b"Approve? [y/N]"),
        "{}",
        String::from_utf8_lossy(&permission)
    );
    write_master(&master, b"y\r1\r1\r");
    let output = read_master_until(&master, CHILD_TIMEOUT, |bytes| {
        contains(bytes, b"TROGONAI_ASK_FORM_ANSWERED")
    });
    let exit = shepherd.wait_for_exit_while_draining(&master, CHILD_TIMEOUT);
    if exit.is_none() {
        shepherd.force_kill();
    }
    assert!(exit.is_some_and(|exit| exit.success()));
    assert!(contains(&output, b"TROGONAI_ASK_FORM_ANSWERED"));
    assert!(contains(&output, b"Pick the wire acceptance colour"));
    assert!(contains(&output, b"Submit"));
    assert!(tool_result(&provider.request(3), "form-call").contains("wire-form-confirmed"));
    assert!(
        std::fs::read_to_string(wire)
            .unwrap()
            .contains("\"action\": \"accept\"")
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn standalone_terminal_ask_opens_only_the_explicitly_approved_mcp_url() {
    const TEST: &str = "standalone_terminal_ask_opens_only_the_explicitly_approved_mcp_url";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "url-search",
            name: "capability_search",
            arguments: serde_json::json!({"query":"mcp_wire_ask_url","server":"wire"}),
        },
        Reply::Tool {
            id: "url-select",
            name: "mcp_select_tool",
            arguments: serde_json::json!({"name":"mcp_wire_ask_url"}),
        },
        Reply::Tool {
            id: "url-call",
            name: "mcp_wire_ask_url",
            arguments: serde_json::json!({}),
        },
        Reply::Text("TROGONAI_ASK_URL_ANSWERED"),
    ]);
    let profile = terminal_acceptance::Profile::new("ask-terminal-url", Some(provider.url()), false);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["permission"] = serde_json::json!({"*":"deny","capability_search":"allow","mcp_select_tool":"allow","mcp_wire_ask_url":"allow"});
    std::fs::write(settings_path, settings.to_string()).unwrap();
    let wire = profile.home().join("url-wire.internal.trogonai.md");
    let fixture = stale_tool_scenarios::fixture();
    std::fs::write(profile.home().join(".trogonai-agent/mcp.json"), serde_json::json!({"mcp":{"wire":{"command":"/usr/bin/python3","args":["-I","-S",fixture,"stdio-url",wire],"required":true}}}).to_string()).unwrap();
    let launchers = profile.home().join("browser-bin");
    std::fs::create_dir(&launchers).unwrap();
    let launched = profile.home().join("browser-launches.internal.trogonai.md");
    let quoted_log = format!("'{}'", launched.display().to_string().replace('\'', "'\\''"));
    for name in ["open", "xdg-open"] {
        let path = launchers.join(name);
        std::fs::write(&path, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> {quoted_log}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", launchers.display());
    let (master, mut shepherd) = start_terminal_ask_with_environment(TEST, &profile, &[("PATH", &path)]);
    let consent = read_terminal_ask_prompt(&master, &shepherd, &provider, &wire, |bytes| {
        contains(bytes, b"Open URL")
    });
    assert!(contains(
        &consent,
        b"https://example.test/trogonai-pty-consent?state=opaque"
    ));
    assert!(!launched.exists(), "the launcher must not run before consent");
    write_master(&master, b"1\r");
    let output = read_master_until(&master, CHILD_TIMEOUT, |bytes| {
        contains(bytes, b"TROGONAI_ASK_URL_ANSWERED") || contains(bytes, b"trogonai-agent could not open the browser")
    });
    if contains(&output, b"trogonai-agent could not open the browser") {
        shepherd.force_kill();
        panic!(
            "the actual admitted launcher must receive explicit URL consent: {}",
            String::from_utf8_lossy(&output)
        );
    }
    let exit = shepherd.wait_for_exit_while_draining(&master, CHILD_TIMEOUT);
    if exit.is_none() {
        shepherd.force_kill();
    }
    assert!(exit.is_some_and(|exit| exit.success()));
    assert!(contains(&output, b"TROGONAI_ASK_URL_ANSWERED"));
    assert_eq!(
        std::fs::read_to_string(launched).unwrap(),
        "https://example.test/trogonai-pty-consent?state=opaque\n"
    );
    assert!(tool_result(&provider.request(3), "url-call").contains("wire-url-confirmed"));
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_answers_a_real_mcp_form_before_the_model_continues() {
    assert_native_tui_mcp_form(
        "native_tui_answers_a_real_mcp_form_before_the_model_continues",
        "stdio-form",
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_answers_a_real_mcp_form_after_cold_mcp_startup() {
    assert_native_tui_mcp_form(
        "native_tui_answers_a_real_mcp_form_after_cold_mcp_startup",
        "stdio-form-cold-initialize",
    );
}

fn assert_native_tui_mcp_form(test: &str, fixture_mode: &str) {
    if acceptance_child_or_skip(test) {
        return;
    }
    let provider = mcp_form_provider();
    let profile = terminal_acceptance::Profile::new("tui-form", Some(provider.url()), false);
    let wire = configure_mcp_question_fixture_with_mode(&profile, "form", fixture_mode);
    let terminal = AcceptancePty::start(test, &profile, &["tui"]);
    terminal.submit("Run the controlled terminal acceptance request.");
    let question = read_terminal_ask_prompt(&terminal.master, &terminal.shepherd, &provider, &wire, |bytes| {
        contains(bytes, b"Pick the wire acceptance colour")
    });
    assert!(contains(&question, b"Pick the wire acceptance colour"));
    write_master(&terminal.master, b"1");
    terminal.until("Review the completed form");
    write_master(&terminal.master, b"1");
    terminal.until("TROGONAI_ASK_FORM_ANSWERED");
    assert!(tool_result(&provider.request(3), "form-call").contains("wire-form-confirmed"));
    terminal.finish();
    let frames = std::fs::read_to_string(wire).unwrap();
    assert!(frames.contains("\"action\": \"accept\""));
    assert!(!frames.contains("Method not found"));
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_withdraws_only_the_server_abandoned_mcp_question() {
    assert_native_tui_mcp_abandonment(
        "native_tui_withdraws_only_the_server_abandoned_mcp_question",
        "stdio-abandon",
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_withdraws_only_the_server_abandoned_mcp_question_after_cold_mcp_startup() {
    assert_native_tui_mcp_abandonment(
        "native_tui_withdraws_only_the_server_abandoned_mcp_question_after_cold_mcp_startup",
        "stdio-abandon-cold-initialize",
    );
}

fn assert_native_tui_mcp_abandonment(test: &str, fixture_mode: &str) {
    if acceptance_child_or_skip(test) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "abandon-search",
            name: "capability_search",
            arguments: serde_json::json!({"query":"mcp_wire_ask_abandon","server":"wire"}),
        },
        Reply::Tool {
            id: "abandon-select",
            name: "mcp_select_tool",
            arguments: serde_json::json!({"name":"mcp_wire_ask_abandon"}),
        },
        Reply::Tool {
            id: "abandon-call",
            name: "mcp_wire_ask_abandon",
            arguments: serde_json::json!({}),
        },
        Reply::Text("TROGONAI_MCP_ABANDONED_CLEAR"),
        Reply::Text("TROGONAI_MCP_AFTER_ABANDON_CLEAR"),
    ]);
    let profile = terminal_acceptance::Profile::new("tui-abandon", Some(provider.url()), false);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["permission"] = serde_json::json!({"*":"deny","capability_search":"allow","mcp_select_tool":"allow","mcp_wire_ask_abandon":"allow"});
    std::fs::write(settings_path, settings.to_string()).unwrap();
    let wire = profile.home().join("abandon-wire.internal.trogonai.md");
    let fixture = stale_tool_scenarios::fixture();
    std::fs::write(profile.home().join(".trogonai-agent/mcp.json"), serde_json::json!({"mcp":{"wire":{"command":"/usr/bin/python3","args":["-I","-S",fixture,fixture_mode,wire],"required":true}}}).to_string()).unwrap();
    let terminal = AcceptancePty::start(test, &profile, &["tui"]);
    terminal.submit("Run the controlled terminal acceptance request.");
    let question = read_terminal_ask_prompt(&terminal.master, &terminal.shepherd, &provider, &wire, |bytes| {
        contains(bytes, b"Pick the wire acceptance colour")
    });
    assert!(contains(&question, b"Pick the wire acceptance colour"));
    let unrelated = read_master_for(&terminal.master, Duration::from_millis(1250));
    assert!(
        !contains(&unrelated, b"TROGONAI_MCP_ABANDONED_CLEAR"),
        "an unrelated cancellation must not complete the pending question"
    );
    terminal.until("TROGONAI_MCP_ABANDONED_CLEAR");
    assert!(tool_result(&provider.request(3), "abandon-call").contains("wire-question-abandoned"));
    terminal.submit("Reply with the next controlled marker.");
    terminal.until("TROGONAI_MCP_AFTER_ABANDON_CLEAR");
    terminal.finish();
    let frames = std::fs::read_to_string(wire).unwrap();
    let messages = frames
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(
        messages
            .iter()
            .any(|frame| frame["message"]["params"]["requestId"] == 1001)
    );
    assert!(
        messages
            .iter()
            .any(|frame| frame["message"]["params"]["requestId"] == 1000)
    );
    assert!(
        !messages.iter().any(|frame| frame["id"] == 1000),
        "an abandoned question must not receive a late answer: {messages:?}"
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_advertises_permitted_mcp_discovery_with_default_deny() {
    const TEST: &str = "native_tui_advertises_permitted_mcp_discovery_with_default_deny";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![terminal_acceptance::Reply::Text(
        "TROGONAI_MCP_DISCOVERY_ADVERTISEMENT",
    )]);
    let profile = terminal_acceptance::Profile::new("mcp-advertisement", Some(provider.url()), false);
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["permission"] =
        serde_json::json!({"*":"deny","capability_search":"allow","mcp_select_tool":"allow","mcp_wire_echo_0":"allow"});
    std::fs::write(path, settings.to_string()).unwrap();
    let _fixture = mcp_acceptance::HttpFixture::start(profile.home());
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Reply with the controlled advertisement marker.");
    terminal.until("TROGONAI_MCP_DISCOVERY_ADVERTISEMENT");
    let request = provider.request(0);
    terminal.finish();
    let tools = request["tools"].as_array().expect("the actual provider sees tools");
    // The one permitted tool fits the first request, so it is offered directly
    // and nothing is left behind search for `capability_search` to find.
    assert!(
        tools.iter().any(|tool| tool["function"]["name"] == "mcp_wire_echo_0"),
        "the explicitly permitted MCP tool must reach the actual provider: {tools:?}"
    );
    for hidden in ["capability_search", "mcp_select_tool"] {
        assert!(
            !tools.iter().any(|tool| tool["function"]["name"] == hidden),
            "{hidden} is offered with no MCP tool deferred: {tools:?}"
        );
    }
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn queued_native_turns_commit_once_before_the_next_stream_starts() {
    run_queued_commit_scenario(
        "queued_native_turns_commit_once_before_the_next_stream_starts",
        PriorStreamCompletion::Immediate,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn queued_native_turns_commit_once_after_delayed_prior_stream_completion() {
    run_queued_commit_scenario(
        "queued_native_turns_commit_once_after_delayed_prior_stream_completion",
        PriorStreamCompletion::Delayed(Duration::from_secs(6)),
    );
}

fn run_queued_commit_scenario(test: &str, prior_completion: PriorStreamCompletion) {
    if acceptance_child_or_skip(test) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        prior_completion.reply("TROGONAI_PTY_QUEUE_FIRST"),
        Reply::HeldText("TROGONAI_PTY_QUEUE_SECOND"),
    ]);
    let profile = terminal_acceptance::Profile::new("queued-commit", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(test, &profile, &["tui"]);
    terminal.submit("First bounded queued turn.");
    terminal.until("TROGONAI_PTY_QUEUE_FIRST");
    terminal.submit("Second bounded queued turn.");
    assert_eq!(provider.request_count(), 1);
    provider.finish_held_request(1);
    let mut prefix = Vec::new();
    wait_for_provider_request(&terminal, &provider, 2, |bytes| {
        prefix.extend_from_slice(bytes);
    });
    prior_completion.assert_completed(&provider);
    terminal.until_with_prefix("TROGONAI_PTY_QUEUE_SECOND", prefix);
    assert_eq!(
        profile.committed_turn_count(),
        1,
        "the prior turn must be durable while the next native stream is still active"
    );
    let second = provider.request(1);
    assert!(
        second["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "assistant" && message["content"] == "TROGONAI_PTY_QUEUE_FIRST")
    );
    provider.finish_held_request(2);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && profile.committed_turn_count() < 2 {
        read_master_for(&terminal.master, Duration::from_millis(20));
    }
    assert_eq!(profile.committed_turn_count(), 2);
    terminal.finish();
    assert_eq!(
        profile.committed_turn_count(),
        2,
        "shutdown must not duplicate either finished turn"
    );
    assert_eq!(provider.requests().len(), 2);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn an_enabled_turn_notification_reaches_the_release_terminal_as_a_standalone_bell() {
    run_notification_scenario(
        "an_enabled_turn_notification_reaches_the_release_terminal_as_a_standalone_bell",
        true,
        NotificationCompletion::Complete,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_disabled_turn_notification_does_not_ring_the_release_terminal_bell() {
    run_notification_scenario(
        "a_disabled_turn_notification_does_not_ring_the_release_terminal_bell",
        false,
        NotificationCompletion::Complete,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn an_enabled_turn_notification_waits_until_the_streamed_turn_finishes() {
    run_notification_scenario(
        "an_enabled_turn_notification_waits_until_the_streamed_turn_finishes",
        true,
        NotificationCompletion::Held,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_disabled_turn_notification_remains_silent_when_a_streamed_turn_finishes() {
    run_notification_scenario(
        "a_disabled_turn_notification_remains_silent_when_a_streamed_turn_finishes",
        false,
        NotificationCompletion::Held,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn ctrl_c_cancels_a_real_native_provider_stream_and_the_release_tui_accepts_the_next_turn() {
    const TEST: &str = "ctrl_c_cancels_a_real_native_provider_stream_and_the_release_tui_accepts_the_next_turn";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::PendingStream("TROGONAI_PTY_STREAM_PENDING"),
        Reply::Text("TROGONAI_PTY_CANCEL_RECOVERED"),
    ]);
    let profile = terminal_acceptance::Profile::new("stream-cancel", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Stream the bounded PTY cancellation probe.");
    terminal.until("TROGONAI_PTY_STREAM_PENDING");
    assert!(
        !provider.stream_disconnected(),
        "the actual native HTTP response must still be live before Ctrl-C"
    );
    send_ctrl_c(&terminal.master);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !provider.stream_disconnected() && Instant::now() < deadline {
        read_master_for(&terminal.master, Duration::from_millis(20));
    }
    assert!(
        provider.stream_disconnected(),
        "cancelling the active turn must close the real provider stream"
    );
    assert!(
        terminal
            .shepherd
            .child
            .try_wait()
            .expect("the shepherd is observable")
            .is_none(),
        "one Ctrl-C must not exit the TUI during an active stream"
    );
    read_master_for(&terminal.master, Duration::from_millis(250));
    terminal.submit("Complete the next turn after cancellation.");
    terminal.until("TROGONAI_PTY_CANCEL_RECOVERED");
    assert_eq!(
        provider.requests().len(),
        2,
        "the cancelled provider must not retry or poison the next turn"
    );
    for request in provider.requests() {
        assert!(
            request["messages"]
                .as_array()
                .expect("actual provider history")
                .iter()
                .all(|message| message["role"] != "tool" && message.get("tool_calls").is_none()),
            "a content-only cancellation probe must not run tools"
        );
    }
    terminal_acceptance::persist_requests(&profile, &provider);
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_program_status_reports_to_an_unsupported_terminal_without_a_query() {
    const TEST: &str = "native_program_status_reports_to_an_unsupported_terminal_without_a_query";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::HeldText("STATUS_RESULT"),
        Reply::Text("STATUS_SECOND_RESULT"),
    ]);
    let profile = terminal_acceptance::Profile::new("program-status", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start_with_environment(TEST, &profile, &["tui"], &[("TERM", "xterm")]);
    let idle = status_report("idle");
    let startup = terminal.until_with_prefix(&idle, terminal.startup.clone());
    assert!(contains(&startup, idle.as_bytes()));
    assert!(!contains(&startup, b"\x1b]7501;?"));
    terminal.submit("Produce a status result.");
    let running = terminal.until("STATUS_RESULT");
    assert!(contains(&running, status_report("working").as_bytes()));
    provider.finish_held_request(1);
    let done = terminal.until(&status_report("done"));
    assert_eq!(
        done.windows(b"state=done:id=trogonai".len())
            .filter(|window| *window == b"state=done:id=trogonai")
            .count(),
        1
    );
    // Before a session has a title the record is named after the workspace
    // directory; the first prompt titles the session and every later report.
    assert_eq!(status_title(&startup, "idle"), "workspace");
    assert_eq!(status_title(&done, "done"), "Produce a status result.");
    let mut transcript = startup;
    transcript.extend(&running);
    transcript.extend(&done);
    assert_status_reports_are_between_frames(&transcript);
    let quiet = read_master_for(&terminal.master, Duration::from_millis(150));
    assert!(!contains(&quiet, b"state=done:id=trogonai"));
    terminal.submit("/compact");
    let compact = terminal.until(&status_report("idle"));
    assert!(!contains(&compact, b"state=done:id=trogonai"));
    terminal.submit("Produce another result for manual compaction.");
    terminal.until(&status_report("done"));
    terminal.submit("/compact");
    let compacted = terminal.until(&status_report("done"));
    assert!(contains(&compacted, b"state=working:id=trogonai"));
    let settled = read_master_for(&terminal.master, Duration::from_millis(100));
    assert!(!contains(&settled, b"state=done:id=trogonai"));
    terminal.submit("/compact");
    let unrelated = terminal.until(&status_report("idle"));
    assert!(!contains(&unrelated, b"state=done:id=trogonai"));
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_program_status_is_cleared_on_termination_signals() {
    const TEST: &str = "native_program_status_is_cleared_on_termination_signals";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    for signal in [rustix::process::Signal::TERM, rustix::process::Signal::HUP] {
        let profile = terminal_acceptance::Profile::new("status-signal", None, false);
        let mut terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
        rustix::process::kill_process(rustix::process::Pid::from_raw(terminal.pid as i32).unwrap(), signal).unwrap();
        let output = terminal.until("\x1b]7501;state=clear:id=trogonai\x1b\\");
        assert!(!contains(&output, b"\x1b]7501;state=clear\x1b\\"));
        terminal.probe.take();
        assert!(
            terminal
                .shepherd
                .wait_for_exit_while_draining(&terminal.master, CHILD_TIMEOUT)
                .is_some()
        );
    }
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_program_status_reports_distinct_provider_errors_and_recovers_on_later_work() {
    const TEST: &str = "native_program_status_reports_distinct_provider_errors_and_recovers_on_later_work";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Refusal("STATUS_PROVIDER_FAILURE"),
        Reply::Refusal("STATUS_PROVIDER_FAILURE"),
        Reply::Text("STATUS_PROVIDER_RECOVERED"),
    ]);
    let profile = terminal_acceptance::Profile::new("status-errors", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    for _ in 0..2 {
        terminal.submit("Fail this status probe.");
        let failed = terminal.until(&status_report("error"));
        assert!(contains(&failed, b"state=working:id=trogonai"));
        let quiet = read_master_for(&terminal.master, Duration::from_millis(100));
        assert!(!contains(&quiet, b"state=error:id=trogonai"));
    }
    terminal.submit("Recover from the status failures.");
    let recovered = terminal.until(&status_report("done"));
    assert!(!contains(&recovered, b"state=error:id=trogonai"));
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_program_status_settles_a_paused_provider_turn_idle() {
    const TEST: &str = "native_program_status_settles_a_paused_provider_turn_idle";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    // A rate limit asking for hours is a quota window, so the turn pauses on
    // the first refusal; shorter ones are waited out without a request budget.
    let provider = terminal_acceptance::Provider::new(vec![Reply::RateLimitedForHours("STATUS_PROVIDER_RATE_LIMITED")]);
    let profile = terminal_acceptance::Profile::new("status-paused", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let pause_deadline = Duration::from_secs(15);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Pause this status probe when its request budget is exhausted.");
    let paused = read_master_until(&terminal.master, pause_deadline, |bytes| {
        contains(bytes, status_report("idle").as_bytes())
    });
    assert!(
        contains(&paused, status_report("idle").as_bytes()),
        "the exhausted provider turn must pause: {}",
        String::from_utf8_lossy(&paused)
    );
    assert!(contains(&paused, b"state=working:id=trogonai"));
    assert!(
        !contains(&paused, b"state=error:id=trogonai"),
        "the paused turn emitted an error status: {}",
        String::from_utf8_lossy(&paused)
    );
    assert!(!contains(&paused, b"state=done:id=trogonai"));
    assert!(!contains(&paused, b"Error: turn exited with status"));
    assert_eq!(provider.request_count(), 1);
    let checkpoint = profile
        .recovery_checkpoint()
        .expect("the actual paused turn keeps a recoverable checkpoint");
    assert_eq!(checkpoint.action, trogonai_harness_types::ModelRecoveryAction::Paused);
    assert_eq!(
        checkpoint.cause,
        trogonai_harness_types::ModelRecoveryCause::RateLimited
    );
    let quiet = read_master_for(&terminal.master, Duration::from_millis(300));
    assert!(!contains(&quiet, b"state=working:id=trogonai"));
    assert!(
        !contains(&quiet, b"state=error:id=trogonai"),
        "the settled pause was replaced by an error status: {}",
        String::from_utf8_lossy(&quiet)
    );
    assert!(!contains(&quiet, b"state=done:id=trogonai"));
    assert!(!contains(&quiet, b"Error: turn exited with status"));
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_program_status_reports_a_fatal_provider_stream_error() {
    const TEST: &str = "native_program_status_reports_a_fatal_provider_stream_error";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![Reply::Error("STATUS_PROVIDER_PAUSED")]);
    let profile = terminal_acceptance::Profile::new("status-stream-error", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Report this provider stream failure.");
    let failed = terminal.until_all_with_prefix(
        &[&status_report("error"), "Error: turn exited with status 1"],
        Vec::new(),
    );
    assert!(contains(&failed, b"state=working:id=trogonai"));
    assert!(!contains(&failed, b"state=idle:id=trogonai"));
    assert!(!contains(&failed, b"state=done:id=trogonai"));
    // The provider named no code the runtime can act on, but it did say why,
    // and the notice says so. The message itself wraps at this width.
    assert!(
        contains(&failed, b"[notice]") && contains(&failed, b"chat completions provider error"),
        "{}",
        String::from_utf8_lossy(&failed)
    );
    assert_eq!(provider.request_count(), 1);
    let committed_deadline = Instant::now() + Duration::from_secs(5);
    let mut settlement = Vec::new();
    while Instant::now() < committed_deadline && !profile.has_committed_turn() {
        settlement.extend(read_master_for(&terminal.master, Duration::from_millis(20)));
    }
    assert_eq!(profile.committed_turn_count(), 1);
    assert!(profile.recovery_checkpoint().is_none());
    assert!(!contains(&settlement, b"state=idle:id=trogonai"));
    assert!(!contains(&settlement, b"state=done:id=trogonai"));
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_program_status_tracks_questions_permissions_and_interrupted_turns() {
    const TEST: &str = "native_program_status_tracks_questions_permissions_and_interrupted_turns";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "status-question",
            name: "ask_user_question",
            arguments: serde_json::json!({"questions":[{"question":"Continue status probe?","options":[{"label":"Yes"},{"label":"No"}]}]}),
        },
        Reply::Text("QUESTION_STATUS_DONE"),
        Reply::Shell {
            id: "status-permission",
            command: "printf 'PERMISSION_STATUS_PROBE\\n'",
        },
        Reply::Text("PERMISSION_STATUS_DONE"),
        Reply::PendingStream("STATUS_PENDING_CANCEL"),
    ]);
    let profile = terminal_acceptance::Profile::new("status-decisions", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Ask the status question.");
    let question = terminal.until(&status_report("blocked:kind=question"));
    assert!(contains(&question, b"Q29udGludWUgc3RhdHVzIHByb2JlPw=="));
    write_master(&terminal.master, b"\r");
    terminal.until(&status_report("done"));
    terminal.submit("Run the status permission probe.");
    let permission = terminal.until(&status_report("blocked:kind=permission"));
    assert!(contains(&permission, b":msg="));
    write_master(&terminal.master, b"1");
    terminal.until(&status_report("done"));
    terminal.submit("Stream until interrupted.");
    terminal.until("STATUS_PENDING_CANCEL");
    send_ctrl_c(&terminal.master);
    let interrupted = terminal.until(&status_report("idle"));
    assert!(!contains(&interrupted, b"state=error:id=trogonai"));
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_program_status_reissues_idle_after_suspending_a_reported_result() {
    const TEST: &str = "native_program_status_reissues_idle_after_suspending_a_reported_result";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![Reply::Text("STATUS_BEFORE_SUSPEND")]);
    let profile = terminal_acceptance::Profile::new("status-suspend", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Finish before suspension.");
    terminal.until(&status_report("done"));
    write_master(&terminal.master, b"\x1a");
    terminal.until("\x1b]7501;state=clear:id=trogonai\x1b\\");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let state = std::process::Command::new("ps")
            .args(["-o", "state=", "-p", &terminal.pid.to_string()])
            .output()
            .expect("process state can be inspected");
        if String::from_utf8_lossy(&state.stdout).trim().starts_with('T') {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Ctrl-Z must actually stop the native process"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let probe = terminal.probe.as_ref().unwrap();
    assert!(
        rustix::termios::tcgetattr(probe)
            .unwrap()
            .local_modes
            .contains(LocalModes::ICANON)
    );
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(terminal.pid as i32).unwrap(),
        rustix::process::Signal::CONT,
    )
    .unwrap();
    let resumed = terminal.until(&status_report("idle"));
    assert!(!contains(&resumed, b"state=done:id=trogonai"));
    assert!(wait_for_raw_mode(probe, Duration::from_secs(2)));
    terminal.finish();
}

/// A Herdr that records every line it is sent and answers each one.
///
/// The test it serves runs only once `mise run harness:component-herdr-hook` has
/// built the component.
#[cfg(unix)]
struct FakeHerdr {
    socket: terminal_acceptance::FixtureUnixSocket,
    lines: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
}

#[cfg(unix)]
impl FakeHerdr {
    fn listen(directory: &std::path::Path) -> Self {
        let socket =
            terminal_acceptance::FixtureUnixSocket::bind(&directory.join("herdr.sock")).expect("an owned herdr socket");
        let listener = socket.try_clone_listener().expect("the fixture listener clones");
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&lines);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = std::io::BufReader::new(&stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                    if let Ok(value) = serde_json::from_str(line.trim_end()) {
                        recorded.lock().expect("herdr lines").push(value);
                    }
                    let _ = (&stream).write_all(b"{}\n");
                }
            }
        });
        Self { socket, lines }
    }

    /// Each line's method, with the state when it reports one.
    fn methods(&self) -> Vec<String> {
        self.lines
            .lock()
            .expect("herdr lines")
            .iter()
            .map(|line| {
                let method = line["method"].as_str().unwrap_or_default();
                match line["params"]["state"].as_str() {
                    Some(state) => format!("{method} {state}"),
                    None => method.to_owned(),
                }
            })
            .collect()
    }

    fn wait_for(&self, method: &str, deadline: Duration) -> Vec<String> {
        let started = std::time::Instant::now();
        loop {
            let methods = self.methods();
            if methods.iter().any(|seen| seen == method) || started.elapsed() > deadline {
                return methods;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(unix)]
#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[cfg_attr(
    all(trogonai_missing_herdr_hook, not(trogonai_skip_release_pty_tests)),
    ignore = "needs trogonai-herdr-hook.wasm; run mise run harness:component-herdr-hook"
)]
#[test]
fn native_herdr_hook_component_reports_the_session_to_its_pane() {
    const TEST: &str = "native_herdr_hook_component_reports_the_session_to_its_pane";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    // The directory the build script checked, made absolute because the agent
    // starts in its own workspace.
    let component = option_env!("TROGONAI_HARNESS_COMPONENTS_DIR")
        .filter(|directory| !directory.is_empty())
        .map_or_else(
            || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components"),
            std::path::PathBuf::from,
        )
        .join("trogonai-herdr-hook.wasm");
    let component = std::path::absolute(component).expect("the hook path resolves");
    let provider = terminal_acceptance::Provider::new(vec![Reply::Text("HERDR_RESULT")]);
    let profile = terminal_acceptance::Profile::new("herdr-hook", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut nonce = [0_u8; 8];
    trogonai_harness_host_native::entropy::SystemEntropy::open()
        .expect("native entropy for the fixture endpoint")
        .fill(&mut nonce);
    let directory = std::env::temp_dir().join(format!("hh-{:016x}", u64::from_le_bytes(nonce)));
    std::fs::create_dir(&directory).expect("an exclusively fresh socket directory");
    let herdr = FakeHerdr::listen(&directory);
    let socket = herdr.socket.path().to_string_lossy().into_owned();
    let component = component.to_string_lossy().into_owned();
    let terminal = AcceptancePty::start_with_fixture_socket(
        TEST,
        &profile,
        &["tui"],
        &[
            ("TERM", "xterm"),
            ("HERDR_SOCKET_PATH", &socket),
            ("HERDR_PANE_ID", "w1:p1"),
            ("TROGONAI_AGENT_HOOK_COMPONENT", &component),
        ],
        Some(&herdr.socket),
    );
    terminal.submit("Report to Herdr.");
    terminal.until("HERDR_RESULT");
    let saved = herdr.wait_for("pane.report_agent_session", Duration::from_secs(10));
    // The pane is claimed before anything else is said about it, and the
    // session is offered for resume once its first prompt is on disk.
    assert_eq!(
        saved.get(..3),
        Some(
            &[
                "pane.report_agent idle".to_owned(),
                "pane.rename".to_owned(),
                "agent.rename".to_owned(),
            ][..]
        ),
        "{saved:?}"
    );
    assert!(
        saved.iter().any(|method| method == "pane.report_agent_session"),
        "{saved:?}"
    );
    terminal.finish();
    let methods = herdr.wait_for("pane.clear_agent_authority", Duration::from_secs(10));
    assert_eq!(
        methods[methods.len() - 3..],
        ["agent.rename", "pane.clear_agent_authority", "pane.rename"],
        "{methods:?}"
    );
    let lines = herdr.lines.lock().expect("herdr lines");
    let session = lines
        .iter()
        .find(|line| line["method"] == "pane.report_agent_session")
        .expect("the saved session was reported");
    let id = session["params"]["agent_session_id"].as_str().expect("a session id");
    assert_eq!(
        session["params"]["resume_argv"],
        serde_json::json!(["trogonai", "--resume", id])
    );
    assert!(
        lines
            .iter()
            .all(|line| { line["params"]["pane_id"] == "w1:p1" || line["params"]["target"] == "w1:p1" })
    );
    drop(lines);
    let _ = std::fs::remove_dir_all(directory);
}

/// A release build reports to Herdr with nothing named but the pane: the
/// hook comes from inside the binary.
#[cfg(all(unix, trogonai_embedded_herdr_hook))]
#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn native_built_in_herdr_hook_reports_with_only_the_pane_named() {
    use terminal_acceptance::Reply;
    const TEST: &str = "native_built_in_herdr_hook_reports_with_only_the_pane_named";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![Reply::Text("BUILT_IN_RESULT")]);
    let profile = terminal_acceptance::Profile::new("herdr-built-in", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut nonce = [0_u8; 8];
    trogonai_harness_host_native::entropy::SystemEntropy::open()
        .expect("native entropy for the fixture endpoint")
        .fill(&mut nonce);
    let directory = std::env::temp_dir().join(format!("hh-{:016x}", u64::from_le_bytes(nonce)));
    std::fs::create_dir(&directory).expect("an exclusively fresh socket directory");
    let herdr = FakeHerdr::listen(&directory);
    let socket = herdr.socket.path().to_string_lossy().into_owned();
    let terminal = AcceptancePty::start_with_fixture_socket(
        TEST,
        &profile,
        &["tui"],
        &[
            ("TERM", "xterm"),
            ("HERDR_SOCKET_PATH", &socket),
            ("HERDR_PANE_ID", "w1:p1"),
        ],
        Some(&herdr.socket),
    );
    terminal.submit("Report through the built-in hook.");
    terminal.until("BUILT_IN_RESULT");
    let saved = herdr.wait_for("pane.report_agent_session", Duration::from_secs(10));
    assert!(
        saved.iter().any(|method| method == "pane.report_agent working"),
        "{saved:?}"
    );
    terminal.finish();
    let methods = herdr.wait_for("pane.clear_agent_authority", Duration::from_secs(10));
    assert!(
        methods.iter().any(|method| method == "pane.clear_agent_authority"),
        "{methods:?}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

/// The start of every program status report for `state`, up to the title
/// that follows it.
fn status_report(state: &str) -> String {
    format!("\x1b]7501;state={state}:id=trogonai:app=trogonai:title=")
}

/// Decodes the `title` of the last program status report for `state` in
/// `bytes`, which every report carries so the terminal can tell instances
/// apart.
fn status_title(bytes: &[u8], state: &str) -> String {
    let marker = status_report(state);
    let text = String::from_utf8_lossy(bytes);
    let (_, rest) = text
        .rsplit_once(&marker)
        .unwrap_or_else(|| panic!("no titled {state} report in {text:?}"));
    let end = rest.find(['\x1b', ':']).expect("an unterminated status report");
    let decoded = trogonai_harness_text::base64::decode(&rest[..end]).expect("a base64 title");
    String::from_utf8(decoded).expect("a UTF-8 title")
}

fn assert_status_reports_are_between_frames(bytes: &[u8]) {
    let mut synchronized = false;
    for index in 0..bytes.len() {
        let suffix = &bytes[index..];
        if suffix.starts_with(b"\x1b[?2026h") {
            synchronized = true;
        } else if suffix.starts_with(b"\x1b[?2026l") {
            synchronized = false;
        } else if suffix.starts_with(b"\x1b]7501;") {
            assert!(!synchronized, "program status must be outside synchronized frames");
        }
    }
}

#[derive(Clone, Copy)]
enum NotificationCompletion {
    Complete,
    Held,
}

/// `/sound` changes the next turn's bell without a restart.
fn run_sound_change_scenario(test_name: &str, started_on: bool) {
    if acceptance_child_or_skip(test_name) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![terminal_acceptance::Reply::Text("SOUND_CHANGE_DONE")]);
    let profile = terminal_acceptance::Profile::new("sound-change", Some(provider.url()), started_on);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(test_name, &profile, &["tui"]);
    terminal.submit(if started_on { "/sound off" } else { "/sound on" });
    let _ = read_master_for(&terminal.master, Duration::from_millis(500));
    terminal.submit("Finish the sound change probe without tools.");
    let mut output = terminal.until("SOUND_CHANGE_DONE");
    output = read_master_until_with_prefix(&terminal.master, Duration::from_secs(5), output, |bytes| {
        contains(bytes, status_report("done").as_bytes())
    });
    output.extend(read_master_for(&terminal.master, Duration::from_millis(500)));
    assert_eq!(
        terminal_acceptance::standalone_bells(&output),
        usize::from(!started_on),
        "the turn after /sound must ring as the new setting says: {output:?}"
    );
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn sound_off_silences_the_next_turn_without_a_restart() {
    run_sound_change_scenario("sound_off_silences_the_next_turn_without_a_restart", true);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn sound_on_rings_the_next_turn_without_a_restart() {
    run_sound_change_scenario("sound_on_rings_the_next_turn_without_a_restart", false);
}

/// A live turn that stops for permission rings once when the person has
/// asked to hear it, and not at all when they have not.
fn run_attention_scenario(test_name: &str, enabled: bool) {
    if acceptance_child_or_skip(test_name) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Shell {
            id: "attention-permission",
            command: "printf 'ATTENTION_PROBE\\n'",
        },
        Reply::Text("ATTENTION_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new("attention", Some(provider.url()), enabled);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(test_name, &profile, &["tui"]);
    terminal.submit("Run the attention probe.");
    let mut asked = terminal.until(&status_report("blocked:kind=permission"));
    asked.extend(read_master_for(&terminal.master, Duration::from_millis(500)));
    assert_eq!(
        terminal_acceptance::standalone_bells(&asked),
        usize::from(enabled),
        "a live permission prompt must ring exactly when attention is on: {asked:?}"
    );
    write_master(&terminal.master, b"1");
    terminal.until(&status_report("done"));
    terminal.finish();
}

/// A live turn that stops to ask the person a question rings once when
/// attention is on.
#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_live_question_rings_the_release_terminal_once() {
    const TEST: &str = "a_live_question_rings_the_release_terminal_once";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "attention-question",
            name: "ask_user_question",
            arguments: serde_json::json!({"questions":[{"question":"Continue the attention probe?","options":[{"label":"Yes"},{"label":"No"}]}]}),
        },
        Reply::Text("ATTENTION_QUESTION_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new("attention-question", Some(provider.url()), true);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Ask the attention question.");
    let mut asked = terminal.until(&status_report("blocked:kind=question"));
    asked.extend(read_master_for(&terminal.master, Duration::from_millis(500)));
    assert_eq!(
        terminal_acceptance::standalone_bells(&asked),
        1,
        "a live question must ring once when attention is on: {asked:?}"
    );
    write_master(&terminal.master, b"\r");
    terminal.until(&status_report("done"));
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_live_permission_prompt_rings_the_release_terminal_once() {
    run_attention_scenario("a_live_permission_prompt_rings_the_release_terminal_once", true);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_disabled_attention_setting_keeps_a_live_permission_prompt_silent() {
    run_attention_scenario(
        "a_disabled_attention_setting_keeps_a_live_permission_prompt_silent",
        false,
    );
}

fn run_notification_scenario(test_name: &str, enabled: bool, completion: NotificationCompletion) {
    if acceptance_child_or_skip(test_name) {
        return;
    }
    let reply = match completion {
        NotificationCompletion::Complete => terminal_acceptance::Reply::Text("TROGONAI_PTY_NOTIFICATION_ANSWER"),
        NotificationCompletion::Held => terminal_acceptance::Reply::HeldText("TROGONAI_PTY_NOTIFICATION_ANSWER"),
    };
    let provider = terminal_acceptance::Provider::new(vec![reply]);
    let profile = terminal_acceptance::Profile::new("notification", Some(provider.url()), enabled);
    provider.retain_requests(&profile);
    let terminal = AcceptancePty::start(test_name, &profile, &["tui"]);
    terminal.submit("Complete the PTY notification probe without tools.");
    let mut output = terminal.until("TROGONAI_PTY_NOTIFICATION_ANSWER");
    if matches!(completion, NotificationCompletion::Held) {
        output.extend(read_master_for(&terminal.master, Duration::from_millis(500)));
        assert_eq!(
            terminal_acceptance::standalone_bells(&output),
            0,
            "a visible answer must not ring a turn-end bell while its provider stream is held: {output:?}"
        );
        assert!(
            !contains(&output, status_report("done").as_bytes()),
            "a held provider stream must not report a completed turn: {output:?}"
        );
        assert_eq!(profile.committed_turn_count(), 0);
        provider.finish_held_request(1);
    }
    output = read_master_until_with_prefix(&terminal.master, Duration::from_secs(5), output, |bytes| {
        contains(bytes, status_report("done").as_bytes())
    });
    assert!(
        contains(&output, status_report("done").as_bytes()),
        "the notification probe must complete its actual turn: {output:?} stderr={}",
        terminal.shepherd.stderr_buffer.lock().expect("stderr")
    );
    output.extend(read_master_for(&terminal.master, Duration::from_millis(500)));
    assert_eq!(
        terminal_acceptance::standalone_bells(&output),
        usize::from(enabled),
        "turn notifications must obey preferences, excluding OSC title terminators: {output:?}"
    );
    assert_eq!(provider.requests().len(), 1);
    terminal_acceptance::persist_requests(&profile, &provider);
    terminal.finish();
}

#[cfg_attr(
    trogonai_skip_release_pty_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set when this test binary was built: this \
              environment could not take a real controlling terminal. See \
              skip_if_unsupported's own message for what was verified. Rebuild without the \
              variable set to run this test for real."
)]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn typed_input_reaches_the_real_trogonai_process_and_is_echoed_back_on_the_pty() {
    run_typed_input_scenario(
        "typed_input_reaches_the_real_trogonai_process_and_is_echoed_back_on_the_pty",
        1,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn input_echo_timing_uses_the_supported_interactive_pty_scenario() {
    let mut samples = run_typed_input_scenario("input_echo_timing_uses_the_supported_interactive_pty_scenario", 5);
    if samples.is_empty() {
        return;
    }
    samples.sort_unstable();
    let median = samples[samples.len() / 2];
    eprintln!("PTY input-to-frame median={median:?}; samples={samples:?}");
    assert!(
        median <= Duration::from_secs(1),
        "interactive input-to-frame latency exceeded its process-test budget: {median:?}"
    );
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A test re-executes its own binary to run the shepherd half, and the parent marks that child through its process environment, so the marker can only be read from the real environment."
    )
)]
fn run_typed_input_scenario(test_name: &str, sample_count: usize) -> Vec<Duration> {
    if std::env::var(CHILD_MARKER_VAR).is_ok() {
        exit_after_wait(become_shepherd_and_hand_off());
    }
    if skip_if_unsupported(test_name) {
        return Vec::new();
    }

    let home = TempHome::create("input");
    let Pty { master, slave } = pty::open_pty().expect("a pty is available on this host");
    let slave_probe =
        rustix::io::fcntl_dupfd_cloexec(&slave, 0).expect("duplicating a freshly opened pty slave always succeeds");
    let mut shepherd = spawn_shepherd(test_name, home.path(), slave);

    let spawned = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT);
    assert!(
        spawned.is_some(),
        "run_launcher_tail never handed the real trogonai binary this pty's terminal: stderr so far: {:?}",
        shepherd
            .stderr_buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    );

    // Wait for the real trogonai process to actually put the pty into raw mode
    // before typing. Typing any earlier risks the pty's own cooked-mode line
    // discipline echoing the bytes back without trogonai ever having read them,
    // which would make the assertion below pass without proving anything.
    assert!(
        wait_for_raw_mode(&slave_probe, CHILD_TIMEOUT),
        "the real trogonai process never took the pty out of canonical mode, so it was never \
         actually reading input"
    );

    let mut samples = Vec::with_capacity(sample_count);
    for sample in 0..sample_count {
        let marker = format!("io-pty-{sample}-echo");
        let started = Instant::now();
        write_master(&master, marker.as_bytes());
        let echoed = read_master_until(&master, Duration::from_secs(5), |collected| {
            contains(collected, marker.as_bytes())
        });
        let elapsed = started.elapsed();
        assert!(
            contains(&echoed, marker.as_bytes()),
            "typed input never reached the real trogonai process: {:?}",
            String::from_utf8_lossy(&echoed)
        );
        samples.push(elapsed);
    }

    send_ctrl_c(&master);
    std::thread::sleep(Duration::from_millis(200));
    send_ctrl_c(&master);
    let status = shepherd.wait_for_exit_while_draining(&master, Duration::from_secs(5));
    if status.is_none() {
        shepherd.force_kill();
    }
    assert!(status.is_some_and(|status| status.success()));
    let pid = spawned
        .expect("the spawned child was observed")
        .parse()
        .expect("the child sentinel carries a PID");
    assert!(find_process_by_pid(pid).is_none());
    samples
}

/// Declares one stdio MCP server in `home`'s profile.
///
/// The command never has to speak the protocol: what is under test happens
/// while the runtime is being prepared, which a declared server is enough to
/// reach. `/bin/cat` holds its end open and answers nothing, so discovery
/// gives up on the short startup timeout instead of the test waiting on a
/// handshake it does not care about.
fn declare_stdio_mcp_server(home: &Path) {
    let profile = home.join(".trogonai-agent");
    std::fs::create_dir_all(&profile).expect("a fresh profile directory can always be created");
    std::fs::write(
        profile.join("mcp.json"),
        r#"{"mcp":{"probe":{"type":"local","command":["/bin/cat"],"startup_timeout_ms":1500}}}"#,
    )
    .expect("the scratch profile is writable");
}

#[cfg_attr(
    trogonai_skip_release_pty_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set when this test binary was built: this \
              environment could not take a real controlling terminal. See \
              skip_if_unsupported's own message for what was verified. Rebuild without the \
              variable set to run this test for real."
)]
#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A test re-executes its own binary to run the shepherd half, and the parent marks that child through its process environment, so the marker can only be read from the real environment."
    )
)]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_configured_mcp_server_does_not_take_the_interactive_bootstrap_down() {
    const THIS_TEST_NAME: &str = "a_configured_mcp_server_does_not_take_the_interactive_bootstrap_down";
    if std::env::var(CHILD_MARKER_VAR).is_ok() {
        exit_after_wait(become_shepherd_and_hand_off());
    }
    if skip_if_unsupported(THIS_TEST_NAME) {
        return;
    }

    let home = TempHome::create("mcp-bootstrap");
    declare_stdio_mcp_server(home.path());
    let Pty { master, slave } = pty::open_pty().expect("a pty is available on this host");
    let slave_probe =
        rustix::io::fcntl_dupfd_cloexec(&slave, 0).expect("duplicating a freshly opened pty slave always succeeds");
    let mut shepherd = spawn_shepherd(THIS_TEST_NAME, home.path(), slave);

    let spawned = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT);
    assert!(
        spawned.is_some(),
        "run_launcher_tail never handed the real trogonai binary this pty's terminal"
    );

    // Reaching raw mode is the assertion: bootstrap prepares the MCP runtime
    // before the TUI ever takes the terminal, so a process that dies in there
    // never gets this far. It used to die exactly here, because bootstrap runs
    // under `futures_executor::block_on` and the load entered a second
    // executor on the same thread, which panics with `EnterError`. A profile
    // declaring no servers returns before there is anything to prepare, which
    // is why only a configured one reproduces it.
    let reached_raw_mode = wait_for_raw_mode(&slave_probe, CHILD_TIMEOUT);
    let output = read_master_for(&master, Duration::from_millis(500));
    let text = String::from_utf8_lossy(&output);
    assert!(
        !text.contains("EnterError") && !text.contains("panicked"),
        "the real trogonai process panicked while bootstrapping a configured MCP server: {text}"
    );
    assert!(
        reached_raw_mode,
        "the real trogonai process never took the pty out of canonical mode, so it never finished \
         bootstrapping a configured MCP server: {text}"
    );

    send_ctrl_c(&master);
    std::thread::sleep(Duration::from_millis(200));
    send_ctrl_c(&master);
    if shepherd
        .wait_for_exit_while_draining(&master, Duration::from_secs(5))
        .is_none()
    {
        shepherd.force_kill();
    }
}

#[cfg_attr(
    trogonai_skip_release_pty_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set when this test binary was built: this \
              environment could not take a real controlling terminal. See \
              skip_if_unsupported's own message for what was verified. Rebuild without the \
              variable set to run this test for real."
)]
#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A test re-executes its own binary to run the shepherd half, and the parent marks that child through its process environment, so the marker can only be read from the real environment."
    )
)]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_window_resize_on_the_pty_master_reaches_the_real_trogonai_process_as_a_new_frame() {
    const THIS_TEST_NAME: &str = "a_window_resize_on_the_pty_master_reaches_the_real_trogonai_process_as_a_new_frame";
    if std::env::var(CHILD_MARKER_VAR).is_ok() {
        exit_after_wait(become_shepherd_and_hand_off());
    }
    if skip_if_unsupported(THIS_TEST_NAME) {
        return;
    }

    let home = TempHome::create("resize");
    let Pty { master, slave } = pty::open_pty().expect("a pty is available on this host");
    let mut shepherd = spawn_shepherd(THIS_TEST_NAME, home.path(), slave);

    let spawned = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT);
    assert!(
        spawned.is_some(),
        "run_launcher_tail never handed the real trogonai binary this pty's terminal"
    );

    // Let the startup frame settle before establishing a baseline, so the
    // "new output after resize" check below is not just catching the tail
    // of the boot sequence.
    read_master_for(&master, Duration::from_millis(800));
    let _settled = read_master_until(&master, Duration::from_millis(500), |_| false);

    // A size deliberately different from the 24x80 handed at spawn.
    // `trogonai-harness-cli`'s native application recomputes layout and requests
    // `Reason::Resize` whenever the polled terminal geometry changes
    // (`configure_frame_geometry` in `crates/harness/trogonai-harness-cli/src/entry/mod.rs`),
    // which raises `terminal_reset_pending` and produces a fresh frame; a
    // resize on either side of a pty updates the pair's shared winsize and
    // the kernel delivers `SIGWINCH` to the slave's foreground group.
    pty::resize_fd(&master, TerminalSize::new(50, 132))
        .expect("resizing a pty master this test just opened should always succeed");

    let after_resize = read_master_until(&master, Duration::from_secs(5), |collected| !collected.is_empty());
    assert!(
        !after_resize.is_empty(),
        "the real trogonai process produced no new output after its pty was resized, so the \
         resize was never observed"
    );

    send_ctrl_c(&master);
    std::thread::sleep(Duration::from_millis(200));
    send_ctrl_c(&master);
    if shepherd
        .wait_for_exit_while_draining(&master, Duration::from_secs(5))
        .is_none()
    {
        shepherd.force_kill();
    }
}

#[cfg_attr(
    trogonai_skip_release_pty_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set when this test binary was built: this \
              environment could not take a real controlling terminal. See \
              skip_if_unsupported's own message for what was verified. Rebuild without the \
              variable set to run this test for real."
)]
#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A test re-executes its own binary to run the shepherd half, and the parent marks that child through its process environment, so the marker can only be read from the real environment."
    )
)]
fn hand_terminal_gives_the_real_trogonai_process_the_foreground_group_of_the_pty() {
    const THIS_TEST_NAME: &str = "hand_terminal_gives_the_real_trogonai_process_the_foreground_group_of_the_pty";
    if std::env::var(CHILD_MARKER_VAR).is_ok() {
        // Only the hand-off is this test's real subject; see the outer
        // half's comment on why this shepherd does not also try to reclaim
        // the terminal for itself afterward.
        exit_after_wait(become_shepherd_and_hand_off());
    }
    if skip_if_unsupported(THIS_TEST_NAME) {
        return;
    }

    let home = TempHome::create("ownership");
    let Pty { master, slave } = pty::open_pty().expect("a pty is available on this host");
    let mut shepherd = spawn_shepherd(THIS_TEST_NAME, home.path(), slave);

    let spawned_pid = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT)
        .expect("run_launcher_tail never handed the real trogonai binary this pty's terminal")
        .parse::<i32>()
        .expect("the spawned sentinel always carries a valid pid");

    let foreground =
        rustix::termios::tcgetpgrp(&master).expect("a pty master this test just opened always answers tcgetpgrp");
    assert_eq!(
        foreground.as_raw_pid(),
        spawned_pid,
        "hand_terminal did not make the real trogonai process's group the pty's foreground group"
    );

    // Not tested here: the shepherd reclaiming the pty's foreground group
    // for itself after trogonai ends. Production never does this either -- the
    // real launcher's own tail just exits once the command it ran is done
    // (`trogonai_harness_host_native/src/launcher_tail.rs`'s module doc), so there is no
    // product behavior this would be exercising. A from-scratch reproduction
    // confirmed why: on macOS, once this shepherd calls `setsid` to become
    // the pty's session leader, its own process group is permanently
    // "orphaned" (its parent, this outer test process, lives outside the
    // session), so any later `tcsetpgrp` call it makes from that orphaned,
    // background group fails with EIO unless it first ignores or blocks
    // `SIGTTOU`, the standard job-control idiom every terminal-owning shell
    // or multiplexer relies on. Doing that safely needs a raw
    // `sigaction`/`signal` call that neither `rustix` (no signal-handler
    // installation API on any backend) nor this workspace's
    // `unsafe_code = "deny"` lint allow for.
    if shepherd
        .wait_for_exit_while_draining(&master, Duration::from_secs(5))
        .is_none()
    {
        shepherd.force_kill();
    }
}

#[cfg_attr(
    trogonai_skip_release_pty_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set when this test binary was built: this \
              environment could not take a real controlling terminal. See \
              skip_if_unsupported's own message for what was verified. Rebuild without the \
              variable set to run this test for real."
)]
#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A test re-executes its own binary to run the shepherd half, and the parent marks that child through its process environment, so the marker can only be read from the real environment."
    )
)]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_first_ctrl_c_is_absorbed_and_a_second_within_the_exit_window_ends_the_real_trogonai_process() {
    const THIS_TEST_NAME: &str =
        "a_first_ctrl_c_is_absorbed_and_a_second_within_the_exit_window_ends_the_real_trogonai_process";
    if std::env::var(CHILD_MARKER_VAR).is_ok() {
        exit_after_wait(become_shepherd_and_hand_off());
    }
    if skip_if_unsupported(THIS_TEST_NAME) {
        return;
    }

    let home = TempHome::create("cancel");
    let Pty { master, slave } = pty::open_pty().expect("a pty is available on this host");
    let slave_probe =
        rustix::io::fcntl_dupfd_cloexec(&slave, 0).expect("duplicating a freshly opened pty slave always succeeds");
    let mut shepherd = spawn_shepherd(THIS_TEST_NAME, home.path(), slave);

    wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT)
        .expect("run_launcher_tail never handed the real trogonai binary this pty's terminal");
    assert!(
        wait_for_raw_mode(&slave_probe, CHILD_TIMEOUT),
        "the real trogonai process never took the pty out of canonical mode, so it was never \
         actually reading input"
    );

    const MARKER: &[u8] = b"trogonai-release-pty-cancel-probe";
    write_master(&master, MARKER);
    let echoed = read_master_until(&master, Duration::from_secs(5), |collected| contains(collected, MARKER));
    assert!(
        contains(&echoed, MARKER),
        "the drafted text never reached the real trogonai process, so there is nothing for the \
         first Ctrl-C to cancel: {:?}",
        String::from_utf8_lossy(&echoed)
    );

    // A first Ctrl-C absorbs into a draft-clearing cancel and arms the
    // "press ctrl+c again to exit" hint (`trogonai_harness_core::app::App::handle_ctrl_c`,
    // `Gestures::is_ctrl_c_exit_armed`, carried across the provider boundary
    // by `flush_requested_frame` and painted through
    // `trogonai_harness_render::input_presentation`); that hint can genuinely reach a real
    // process's own screen now. This still asserts only the observable
    // two-press behavior -- the process surviving a first press and the
    // draft clearing -- rather than the hint string itself, since that
    // survives a change to width, styling, or wording that a literal string
    // match would not.
    send_ctrl_c(&master);
    assert!(
        shepherd.wait_for_exit(Duration::from_millis(1500)).is_none(),
        "a single Ctrl-C ended the real trogonai process outright; the two-press gesture should \
         absorb a first press (clearing the draft) rather than exit on it"
    );
    let after_first_press = read_master_until(&master, Duration::from_millis(500), |_| false);
    assert!(
        !contains(&after_first_press, MARKER),
        "the first Ctrl-C did not clear the draft: the marker text is still on screen: {:?}",
        String::from_utf8_lossy(&after_first_press)
    );

    // Well inside the 3000ms confirmation window.
    send_ctrl_c(&master);
    let status = shepherd.wait_for_exit_while_draining(&master, Duration::from_secs(5));
    if status.is_none() {
        shepherd.force_kill();
    }
    assert!(
        status.is_some(),
        "a second Ctrl-C within the exit window never ended the real trogonai process"
    );
}

#[cfg_attr(
    trogonai_skip_release_pty_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set when this test binary was built: this \
              environment could not take a real controlling terminal. See \
              skip_if_unsupported's own message for what was verified. Rebuild without the \
              variable set to run this test for real."
)]
#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A test re-executes its own binary to run the shepherd half, and the parent marks that child through its process environment, so the marker can only be read from the real environment."
    )
)]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn ending_the_real_trogonai_process_leaves_no_stray_process_no_leaked_pty_and_a_restored_terminal() {
    const THIS_TEST_NAME: &str =
        "ending_the_real_trogonai_process_leaves_no_stray_process_no_leaked_pty_and_a_restored_terminal";
    if std::env::var(CHILD_MARKER_VAR).is_ok() {
        exit_after_wait(become_shepherd_and_hand_off());
    }
    if skip_if_unsupported(THIS_TEST_NAME) {
        return;
    }

    let home = TempHome::create("cleanup");
    let Pty { master, slave } = pty::open_pty().expect("a pty is available on this host");
    // `run_launcher_tail` makes the shepherd a session leader with this pty
    // as its controlling terminal (`setsid` + `TIOCSCTTY`). Once every
    // process in that session exits, macOS tears the pty down for every
    // *existing* open reference, including a `dup` taken before the session
    // ever started: confirmed by reproducing this exact scenario standalone
    // (fork, setsid, TIOCSCTTY, exit) outside of this suite entirely, where
    // a pre-session `dup`'d slave fd, still open and otherwise valid,
    // answers `tcgetattr` with the same `ENOTTY` seen here once the session
    // ends. A *fresh* `open` of the slave's path after the session ends
    // does not hit this: same reproduction, reopening by path after the
    // session leader exits reads back the restored attributes cleanly. So
    // the path is captured now, before the slave is handed to the shepherd,
    // and reopened fresh below instead of reusing a pre-session descriptor.
    let slave_path = ptsname(&master, Vec::new())
        .expect("a pty master this test just granted and unlocked always resolves a slave path");
    let slave_probe =
        rustix::io::fcntl_dupfd_cloexec(&slave, 0).expect("duplicating a freshly opened pty slave always succeeds");
    let original =
        rustix::termios::tcgetattr(&slave_probe).expect("a pty slave this test just opened always answers tcgetattr");
    let mut shepherd = spawn_shepherd(THIS_TEST_NAME, home.path(), slave);

    let spawned_pid = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT)
        .expect("run_launcher_tail never handed the real trogonai binary this pty's terminal")
        .parse::<i32>()
        .expect("the spawned sentinel always carries a valid pid");
    assert!(
        wait_for_raw_mode(&slave_probe, CHILD_TIMEOUT),
        "the real trogonai process never took the pty out of canonical mode, so it was never \
         actually reading input"
    );

    // Type a draft before pressing Ctrl-C. Without one, `handle_ctrl_c`'s
    // first press has nothing to clear and does nothing observable at all,
    // so a bare double Ctrl-C cannot tell "the byte reached trogonai and armed the
    // gesture" apart from "the byte never reached trogonai". Confirming the echo
    // makes the first press meaningful the same way the cancellation test
    // does.
    const MARKER: &[u8] = b"trogonai-release-pty-cleanup-probe";
    write_master(&master, MARKER);
    let echoed = read_master_until(&master, Duration::from_secs(5), |collected| contains(collected, MARKER));
    assert!(
        contains(&echoed, MARKER),
        "the drafted text never reached the real trogonai process, so the first Ctrl-C below has \
         nothing to clear: {:?}",
        String::from_utf8_lossy(&echoed)
    );

    send_ctrl_c(&master);
    assert!(
        shepherd.wait_for_exit(Duration::from_millis(1500)).is_none(),
        "the first Ctrl-C ended the real trogonai process outright instead of clearing the draft \
         it had nothing else to do with"
    );
    let after_clear = read_master_until(&master, Duration::from_millis(500), |_| false);
    assert!(
        !contains(&after_clear, MARKER),
        "the first Ctrl-C did not clear the draft: the marker text is still on screen: {:?}",
        String::from_utf8_lossy(&after_clear)
    );

    send_ctrl_c(&master);

    let status = shepherd.wait_for_exit_while_draining(&master, Duration::from_secs(8));
    if status.is_none() {
        shepherd.force_kill();
    }
    assert!(
        status.is_some(),
        "the shepherd process never ended on its own after the exit gesture, which would \
         otherwise be left stranded"
    );

    // No stray child: the real trogonai process is gone, not merely the shepherd
    // wrapper around it. `test_kill_process` is a signal-0 probe: it fails
    // with `ESRCH` once nothing answers to the pid any more.
    let still_alive =
        rustix::process::Pid::from_raw(spawned_pid).is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok());
    assert!(
        !still_alive,
        "the real trogonai process (pid {spawned_pid}) is still alive after the shepherd that \
         launched it ended"
    );

    drop(slave_probe);

    // Linux reports EIO at PTY hangup, but only after the test's own slave
    // reference is closed. Other errors do not prove the slave was released.
    let mut buffer = [0_u8; 64];
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut reached_eof = false;
    while Instant::now() < deadline {
        match rustix::io::read(&master, &mut buffer) {
            result if pty_read_is_terminal_end(result) => {
                reached_eof = true;
                break;
            }
            Ok(_) => {}
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
    assert!(
        reached_eof,
        "the pty master never reported terminal end after the shepherd and the real trogonai \
         process both ended, meaning something still holds the slave open"
    );

    // Terminal restored: `trogonai-harness-host-native`'s `NativeRawTerminalMode` disables
    // `ECHO`/`ICANON` (among other flags) on entry to raw mode and restores
    // the exact attributes captured at entry on drop
    // (`crates/harness/trogonai-harness-host-native/src/terminal_mode.rs`), and
    // `trogonai-harness-cli`'s entry points return normally rather than calling
    // `std::process::exit`, so that restore always runs. This compares the
    // attributes captured before the real trogonai process was even spawned
    // against the ones left once it, and the shepherd session it ran in,
    // have both ended, rather than only checking that a couple of flags
    // happen to be set. Reopened fresh by path rather than read back through
    // `slave_probe`: see the comment where `slave_path` was captured above.
    let post_session_slave = rustix_fs::open(
        &slave_path,
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        RustixMode::empty(),
    )
    .expect("the pty slave's path can always be reopened once the session that held it has ended");
    let restored = rustix::termios::tcgetattr(&post_session_slave)
        .expect("a pty slave freshly reopened by path always answers tcgetattr");
    assert!(
        restored.local_modes.contains(LocalModes::ECHO | LocalModes::ICANON),
        "the pty was left in raw mode (echo/canonical disabled) after the real trogonai process \
         ended, meaning its terminal-mode restore never ran"
    );
    assert_eq!(
        restored.local_modes, original.local_modes,
        "the pty's local mode flags after the real trogonai process ended do not match the ones \
         captured before it was spawned"
    );
    assert_eq!(
        restored.input_modes, original.input_modes,
        "the pty's input mode flags after the real trogonai process ended do not match the ones \
         captured before it was spawned"
    );
    assert_eq!(
        restored.control_modes, original.control_modes,
        "the pty's control mode flags after the real trogonai process ended do not match the ones \
         captured before it was spawned"
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn a_cli_entry_panic_restores_terminal_modes_before_aborting() {
    run_cli_panic_scenario(
        "a_cli_entry_panic_restores_terminal_modes_before_aborting",
        PanicTerminalOwnership::Foreground,
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn a_cli_panic_does_not_restore_a_terminal_handed_to_another_foreground_group() {
    run_cli_panic_scenario(
        "a_cli_panic_does_not_restore_a_terminal_handed_to_another_foreground_group",
        PanicTerminalOwnership::HandedBack,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanicTerminalOwnership {
    Foreground,
    HandedBack,
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The re-executed children learn their role from markers the parent test sets in their process environment, and the expected restore sequence depends on whether tmux hosts the real terminal, which only the real environment says."
    )
)]
fn run_cli_panic_scenario(test_name: &str, ownership: PanicTerminalOwnership) {
    const PANIC_CHILD: &str = "TROGONAI_AGENT_RELEASE_PTY_PANIC_ABORT_CHILD";
    const RAW_SENTINEL: &str = "trogonai-release-pty-panic-entered-raw";

    if std::env::var_os(PANIC_CHILD).is_some() {
        // Test targets unwind even in release; abort here keeps the shipped
        // release profile's panic behavior without adding a product trigger.
        std::panic::set_hook(Box::new(|_| std::process::abort()));
        // `trogonai-tui` installs the restore before it reaches the CLI entry.
        trogonai_harness_tui_app::install_terminal_restore();
        assert_eq!(
            trogonai_harness_cli::entry::main(&["trogonai".into(), "--help".into()]),
            0
        );
        let _raw = trogonai_harness_host_native::terminal_mode::NativeTerminalMode::new()
            .enter_raw()
            .expect("the child owns a real terminal");
        let attributes = rustix::termios::tcgetattr(std::io::stdin()).expect("the child terminal has attributes");
        assert!(!attributes.local_modes.contains(LocalModes::ICANON));
        rustix::io::write(std::io::stdout(), b"\x1b[?1049h\x1b[?2004h\x1b[?25l")
            .expect("the terminal accepts interactive mode sequences");
        if ownership == PanicTerminalOwnership::HandedBack {
            rustix::termios::tcsetpgrp(
                std::io::stdin(),
                rustix::process::getppid().expect("the shepherd is the parent"),
            )
            .expect("terminal ownership can return to the shepherd");
        }
        eprintln!("{RAW_SENTINEL}");
        panic!("deliberate CLI terminal panic");
    }

    if std::env::var_os(CHILD_MARKER_VAR).is_some() {
        let original = rustix::termios::tcgetattr(std::io::stdout()).expect("the shepherd has a terminal");
        let mut command = Command::new(
            std::env::current_exe()
                .expect("the test binary has a path")
                .to_string_lossy()
                .into_owned(),
        )
        .arg(test_name)
        .arg("--exact")
        .arg("--nocapture");
        command.env.insert(PANIC_CHILD.into(), "1".into());
        let mut child = run_launcher_tail(TerminalSize::new(24, 80), command)
            .expect("the panic child gets its own terminal session");
        block_on(child.hand_terminal()).expect("the panic child owns terminal input");
        block_on(child.resume()).expect("the panic child is resumed");
        diagnostic_process(
            "product_handed_off",
            u32::try_from(child.pid().get()).expect("positive process id"),
        );
        eprintln!("{SPAWNED_SENTINEL}{}", child.pid());
        let outcome = block_on(child.wait(ForegroundRace::ReadOrWrite)).expect("the panic child is reaped");
        if outcome != ForegroundTerm::Signaled(rustix::process::Signal::ABORT.as_raw()) {
            eprintln!("unexpected panic child outcome: {outcome:?}");
            std::process::exit(7);
        }
        let restored =
            rustix::termios::tcgetattr(std::io::stdout()).expect("the live shepherd keeps the terminal inspectable");
        // Darwin sets this transient kernel flag while returning to canonical
        // mode with unread input; it is not a terminal setting left by trogonai.
        let stable_local_modes = LocalModes::all() - LocalModes::PENDIN;
        let changed = restored.local_modes & stable_local_modes != original.local_modes & stable_local_modes
            || restored.input_modes != original.input_modes
            || restored.output_modes != original.output_modes
            || restored.control_modes != original.control_modes
            || restored.special_codes[rustix::termios::SpecialCodeIndex::VMIN]
                != original.special_codes[rustix::termios::SpecialCodeIndex::VMIN]
            || restored.special_codes[rustix::termios::SpecialCodeIndex::VTIME]
                != original.special_codes[rustix::termios::SpecialCodeIndex::VTIME];
        if changed == (ownership == PanicTerminalOwnership::Foreground) {
            eprintln!("panic restoration did not respect foreground terminal ownership");
            std::process::exit(8);
        }
        if ownership == PanicTerminalOwnership::HandedBack {
            rustix::termios::tcsetattr(std::io::stdout(), rustix::termios::OptionalActions::Now, &original)
                .expect("the owning shepherd restores its own terminal");
        }
        std::process::exit(0);
    }
    if skip_if_unsupported(test_name) {
        return;
    }

    let home = TempHome::create("panic-restore");
    let Pty { master, slave } = pty::open_pty().expect("a PTY is available");
    let mut shepherd = spawn_shepherd(test_name, home.path(), slave);
    let pid = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT)
        .expect("the shepherd launched the panic child")
        .parse()
        .expect("the child sentinel carries a PID");
    let restore_sequence = trogonai_harness_render::terminal::abnormal_exit_restore_sequence(
        std::env::var_os("TMUX").as_ref().map(|_| ""),
    )
    .trim_end_matches('\n');
    let output = read_master_until(&master, CHILD_TIMEOUT, |bytes| {
        contains(bytes, restore_sequence.as_bytes())
    });
    assert!(contains(&output, RAW_SENTINEL.as_bytes()));
    let status = shepherd.wait_for_exit_while_draining(&master, CHILD_TIMEOUT);
    if status.is_none() {
        shepherd.force_kill();
    }
    assert!(
        status.is_some_and(|status| status.success()),
        "CLI panic restoration failed: {}",
        shepherd.stderr_buffer.lock().expect("stderr is readable")
    );
    assert_eq!(
        contains(&output, restore_sequence.as_bytes()),
        ownership == PanicTerminalOwnership::Foreground
    );
    assert!(find_process_by_pid(pid).is_none());
}

/// Row: "Measure a terminal durable action completing through the real
/// runtime."
///
/// Every test above proves something about `trogonai`'s own controlling-terminal
/// handoff by driving the shipped binary end to end. This one is narrower and
/// answers a different question: does a durable terminal action, admitted
/// through [`trogonai_harness_terminal::client::Runtime`], actually reach a real spawned
/// host process and come back with the action's own answer, or does
/// something between admission and the host swallow it the way a dropped
/// field would?
///
/// No model, no turn loop, and no `trogonai-harness-cli` process wiring is in this test at
/// all: it builds a [`trogonai_harness_terminal::client::ClientHost`] directly out of the
/// same native seams `trogonai_harness_tools::shell::native::call_with_terminal` composes
/// in production (`NativePrivateRoots`, `NativeCurrentProcess`,
/// `NativePrivateListeners`, `NativeBackgroundProcesses`, `SystemClock`,
/// `BlockingTimer`), and substitutes only the one seam that cannot work
/// inside any `cargo test` process: [`trogonai_harness_host::HostLauncher`].
///
/// `NativeHostLauncher::launch` (`trogonai_harness_host_native::host_launch`) spawns
/// `std::env::current_exe()`, expecting that to be the shipped `trogonai-tui` binary,
/// which dispatches `trogonai_harness_terminal::host::INTERNAL_MODE` in
/// `terminal_modes.rs`. Inside any cargo-test process, `current_exe()`
/// resolves to the test binary itself instead: `trogonai_harness_terminal::host`'s own
/// `is_internal_mode_raw` requires argv to be exactly
/// `[program, "--trogonai-internal-terminal-host"]`
/// (`crates/harness/trogonai-harness-terminal/src/host.rs`), which this test binary
/// reads as a test-name filter matching nothing -- it runs no tests and
/// exits `0`, and no host ever comes up. That is deterministic, not
/// flaky, and it is why every test in `trogonai_harness_terminal::client`'s own test
/// module drives `connect_or_start` with `NoHostLauncher` or
/// `FakeHostLauncher` rather than the real one. `BuiltBinaryHostLauncher`
/// below fixes exactly that one seam: it spawns `env!("CARGO_BIN_EXE_trogonai-tui")`
/// (the same binary-locating mechanism every other test in this file already
/// uses) with the same single argument `NativeHostLauncher` would have
/// passed, and records the child so this test can reap it itself afterward.
/// The launch-and-reap mechanism this substitutes is not itself new or
/// unverified: `trogonai_harness_host_native::host_launch`'s own
/// `launches_a_detached_copy_of_this_test_binary_and_reaps_it_without_leaving_a_zombie`
/// already proves spawn-and-reap works from inside a test process; the only
/// thing substituted here is which executable path gets spawned.
///
/// What proves the durable action actually completed is not admission, not
/// a `Completion` of kind `Response`, and not `ReturnOutcome::Exited(0)`
/// alone -- every one of those would look identical if the host ran the
/// wrong command, or ran nothing and just echoed back a fabricated success.
/// What proves it is a `Read` of the session's own unread output, issued
/// after the `Start` completes, carrying the exact marker text the `echo`
/// command was asked to print, read back out of the real host's own
/// response bytes.
#[cfg_attr(
    trogonai_skip_release_pty_tests,
    ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1 was set when this test binary was built: this \
              environment may not be able to spawn and rendezvous with a real terminal host \
              process. See skip_if_unsupported's own message for what was verified about this \
              sandbox. Rebuild without the variable set to run this test for real."
)]
#[test]
fn a_durable_start_action_through_the_real_spawned_host_answers_with_the_commands_own_output() {
    const THIS_TEST_NAME: &str =
        "a_durable_start_action_through_the_real_spawned_host_answers_with_the_commands_own_output";
    if skip_if_unsupported(THIS_TEST_NAME) {
        return;
    }
    run_native_host_terminal_scenario(false, 1);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real native terminal host")]
#[test]
fn a_stopping_native_terminal_host_releases_its_owned_session_before_joining() {
    if skip_if_unsupported("a_stopping_native_terminal_host_releases_its_owned_session_before_joining") {
        return;
    }
    run_native_host_terminal_scenario(true, 1);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real native terminal host")]
#[test]
fn multiple_native_terminals_share_the_owners_shutdown_deadline() {
    if skip_if_unsupported("multiple_native_terminals_share_the_owners_shutdown_deadline") {
        return;
    }
    run_native_host_terminal_scenario(true, 4);
}

fn run_native_host_terminal_scenario(stop_while_running: bool, terminal_count: usize) {
    /// Spawns `env!("CARGO_BIN_EXE_trogonai-tui")` in place of
    /// `NativeHostLauncher`'s `std::env::current_exe()`, and keeps the
    /// child around so this test -- not a detached reaper thread -- can
    /// wait it out at the end and prove nothing was left behind.
    struct BuiltBinaryHostLauncher {
        binary: PathBuf,
        home: PathBuf,
        fail_accept: Option<PathBuf>,
        spawned: Mutex<Option<std::process::Child>>,
    }

    struct NativeProofSource(trogonai_harness_host_native::entropy::SystemEntropy);

    impl ProofSource for NativeProofSource {
        fn proof_bytes(&mut self) -> [u8; 32] {
            let mut bytes = [0_u8; 32];
            self.0.fill(&mut bytes);
            bytes
        }
    }

    #[async_trait::async_trait]
    impl trogonai_harness_host::HostLauncher for BuiltBinaryHostLauncher {
        async fn launch(&self, args: &[&str]) -> Result<(), trogonai_harness_host::HostLaunchError> {
            let mut command = std::process::Command::new(&self.binary);
            command.args(args);
            command.env("HOME", &self.home);
            command.env("SHELL", "/bin/bash");
            if let Some(path) = &self.fail_accept {
                command.env("TROGONAI_AGENT_TERMINAL_TEST_ACCEPT_FAILURE_PATH", path);
            }
            command.stdin(Stdio::null());
            command.stdout(Stdio::inherit());
            command.stderr(Stdio::inherit());
            let child = command
                .spawn()
                .map_err(|_| trogonai_harness_host::HostLaunchError::SpawnFailed)?;
            *self.spawned.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(child);
            Ok(())
        }
    }

    impl Drop for BuiltBinaryHostLauncher {
        fn drop(&mut self) {
            let child = self
                .spawned
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(child) = child.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    let home = TempHome::create("terminal-client-runtime");
    file_owning_session(home.path(), "durable-terminal-measurement");
    let workdir = home.path().join("workspace");
    std::fs::create_dir_all(&workdir).expect("a fresh workspace directory can always be created");
    let cwd = trogonai_harness_terminal::text::AbsolutePath::new(workdir.to_string_lossy().into_owned())
        .expect("a freshly created temp directory's path is absolute");

    let launcher = BuiltBinaryHostLauncher {
        binary: PathBuf::from(terminal_acceptance::agent_binary()),
        home: home.path().to_path_buf(),
        fail_accept: stop_while_running.then(|| home.path().join("stop-accepting")),
        spawned: Mutex::new(None),
    };

    let roots = trogonai_harness_host_native::private_state::NativePrivateRoots;
    let current_process = trogonai_harness_host_native::current_process::NativeCurrentProcess;
    let environment = trogonai_harness_host::MapEnvironment::new().with("HOME", home.path().to_string_lossy());
    let listeners = trogonai_harness_host_native::private_listener::NativePrivateListeners;
    let process_provider = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
        trogonai_harness_host::Tracer::disabled(),
    );
    let clock = trogonai_harness_host_native::clock::SystemClock::new();
    let timer = trogonai_harness_host_native::clock::BlockingTimer;
    let cancel = trogonai_harness_host::CancelToken::new();

    let host = trogonai_harness_terminal::client::ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &listeners,
        process_provider: &process_provider,
        host_launcher: &launcher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };

    let _connected = block_on(trogonai_harness_terminal::client::connect_and_handshake(&host))
        .expect("the real host starts and completes its handshake");
    let mut runtime = trogonai_harness_terminal::client::Runtime::new(&host);

    struct OwnedCommand {
        pid: String,
        token: trogonai_harness_types::process_token::ProcessInstanceToken,
        heartbeat: PathBuf,
    }
    impl Drop for OwnedCommand {
        fn drop(&mut self) {
            let _ = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
                trogonai_harness_host::Tracer::disabled(),
            )
            .signal_process(&self.pid, &self.token);
        }
    }
    let mut owned_commands = Vec::new();
    for terminal_index in 0..terminal_count {
        let marker = format!(
            "trogonai-terminal-client-runtime-integration-{}-{}-{terminal_index}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos())
        );
        let heartbeat = home.path().join(format!("owned-heartbeat-{terminal_index}"));
        let owned_pid = home.path().join(format!("owned-{terminal_index}.pid"));
        let command = if stop_while_running {
            format!(
                "printf '{marker}\\n'; trap '' TERM; printf %s \"$$\" >'{}'; while :; do printf x >>'{}'; sleep 0.02; done",
                owned_pid.display(),
                heartbeat.display()
            )
        } else {
            format!("echo {marker}")
        };
        let command_text = trogonai_harness_terminal::text::CommandText::new(command)
            .expect("a plain echo of an alphanumeric marker is a valid command");
        let cwd_text = workdir.to_string_lossy().into_owned();
        let persistence = mint_start_persistence(
            &mut NativeProofSource(
                trogonai_harness_host_native::entropy::SystemEntropy::open()
                    .expect("this machine has an entropy device"),
            ),
            AuthorityPreparation {
                principal: Principal {
                    profile_user: AuthorityText::new(
                        trogonai_harness_host_native::profile_user().expect("this machine has a profile identity"),
                    )
                    .expect("the profile identity is bounded text"),
                    durable_session_id: SessionId::new("durable-terminal-measurement").expect("a static session id"),
                    workspace_root: AuthorityText::new(cwd_text.clone())
                        .expect("the scratch workspace is bounded text"),
                    cwd: AuthorityText::new(cwd_text).expect("the scratch cwd is bounded text"),
                    transport_role: TransportRole::Headless,
                    backend: trogonai_harness_terminal::shell::Backend::Native,
                    lifetime: TerminalLifetime::Session,
                },
                actor: ActorRole::Agent,
                controls: AllowedControls::full(),
                repeated_probes: Vec::new(),
            },
        )
        .expect("native entropy mints terminal authority");
        let authority = AuthorityClaim {
            principal: persistence.grant().principal().clone(),
            actor: persistence.grant().actor(),
            generation: persistence.grant().generation(),
            proof: persistence.proof(),
            process_owner: None,
        };

        let start_request = trogonai_harness_terminal::request::StartRequest::new(
            cwd.clone(),
            trogonai_harness_terminal::request::StartTarget::Command {
                command: command_text,
                wait: if stop_while_running {
                    trogonai_harness_terminal::request::StartWait::Started
                } else {
                    trogonai_harness_terminal::request::StartWait::Until {
                        condition: trogonai_harness_terminal::shell::ReturnCondition::Exit,
                        ceiling_ms: std::num::NonZeroU64::new(20_000).expect("20000 is not zero"),
                    }
                },
            },
            trogonai_harness_terminal::shell::ShellSpec::UserLogin,
            trogonai_harness_terminal::shell::Backend::Native,
            None,
            None,
            Some(persistence),
        )
        .expect("no persistence was asked for, so nothing about it can be misplaced");

        let start_correlation = runtime.next_correlation_id();
        runtime
            .admit(
                start_correlation,
                trogonai_harness_terminal::request::ActionRequest::Start(Box::new(start_request)),
            )
            .expect("a fresh runtime's queue always has room for its first request");

        let start_completion = block_on(async {
            loop {
                let completion = runtime.drive().await;
                if completion.correlation_id == Some(start_correlation) {
                    break completion;
                }
            }
        });

        let start_result = read_start_result(&start_completion);
        if !stop_while_running {
            assert_eq!(
                start_result.outcome,
                trogonai_harness_terminal::result::ReturnOutcome::Exited(0),
                "the real host did not report the echo command exiting 0; the start completion was \
         {start_completion:?}"
            );
        }

        let owned_command = stop_while_running.then(|| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while std::fs::metadata(&heartbeat).is_err() || std::fs::metadata(&owned_pid).is_err() {
                assert!(
                    Instant::now() < deadline,
                    "the owned command must actually execute before shutdown"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            let pid = std::fs::read_to_string(&owned_pid).expect("the running native command announces its PID");
            assert!(
                pid.parse::<i32>()
                    .ok()
                    .and_then(trogonai_harness_host::ProcessId::new)
                    .is_some(),
                "the owned sentinel identifies a positive PID"
            );
            let token = process_provider
                .capture_token(&pid)
                .expect("the live owned command has a checked identity");
            OwnedCommand {
                pid,
                token,
                heartbeat: heartbeat.clone(),
            }
        });

        let mut cursor = start_result
            .session
            .output
            .unread_range()
            .map_or(start_result.session.output.cursor(), |range| range.start());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut output_bytes = Vec::new();
        loop {
            let read_correlation = runtime.next_correlation_id();
            runtime
                .admit(
                    read_correlation,
                    trogonai_harness_terminal::request::ActionRequest::Read(
                        trogonai_harness_terminal::request::ReadRequest {
                            session_id: start_result.session.session_id.clone(),
                            cursor,
                            authority: Some(authority.clone()),
                        },
                    ),
                )
                .expect("the runtime's queue has room for a read once the previous request has completed");

            let read_completion = loop {
                assert!(
                    Instant::now() < deadline,
                    "the real host must record the command's marker before the output deadline; got {:?}",
                    String::from_utf8_lossy(&output_bytes)
                );
                if let Some(completion) = runtime.drive().now_or_never()
                    && completion.correlation_id == Some(read_correlation)
                {
                    break completion;
                }
                std::thread::sleep(Duration::from_millis(10));
            };

            let read_result = read_read_result(&read_completion);
            output_bytes.extend_from_slice(read_result.output());
            if let Some(range) = read_result.raw_range() {
                cursor = range.end();
            }
            if String::from_utf8_lossy(&output_bytes).contains(&marker) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = String::from_utf8_lossy(&output_bytes);
        assert!(
            output.contains(&marker),
            "the real host's own Read answer never carried the marker text the echo command was \
         asked to print, so the durable action's own answer never came back: got {output:?}"
        );

        // Admission and a `Response` completion would look the same whether or
        // not the command genuinely ran: a host that fabricated `Exited(0)`
        // without running anything would still pass the assertion above unless
        // the echoed text is read back out of the host's own bytes, which is why
        // the marker check above, not the exit-status check, is what this test
        // actually rests on.
        assert!(
            !output.trim().is_empty(),
            "false-pass guard: an empty answer would still satisfy \"contains marker\" vacuously \
         only if marker were empty, which it never is, but this pins the answer to being \
         genuinely non-empty output rather than an incidental substring match"
        );
        if let Some(owned) = owned_command {
            owned_commands.push(owned);
        }
    }

    // Reap the host process this test's own launcher spawned, the same
    // shape `trogonai_harness_host_native::host_launch::detach_reaper` hands a launched
    // child to a thread that does nothing but wait for it -- done
    // synchronously here, after the assertions above, so cleanup cannot
    // race the read this test depends on.
    let mut spawned = launcher
        .spawned
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut child = spawned
        .take()
        .expect("BuiltBinaryHostLauncher::launch always records the child it spawned");
    drop(spawned);
    let pid = child.id();
    if stop_while_running {
        std::fs::write(
            launcher.fail_accept.as_ref().expect("the host has a stop marker"),
            b"stop",
        )
        .expect("the owner can stop its host's accept loop");
        let deadline = Instant::now() + Duration::from_secs(2);
        let status = loop {
            if let Some(status) = child.try_wait().expect("the owned host remains waitable") {
                break Some(status);
            }
            if Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        if status.is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(
            status.is_some(),
            "the native terminal owner waited forever for its running session"
        );
        assert_eq!(owned_commands.len(), terminal_count);
        for owned in &owned_commands {
            assert!(
                matches!(
                    process_provider.match_token(&owned.pid, &owned.token),
                    trogonai_harness_types::process_token::TokenMatch::Missing
                        | trogonai_harness_types::process_token::TokenMatch::Mismatched
                ),
                "the terminal owner returned while its owned command was still alive"
            );
            let length = std::fs::metadata(&owned.heartbeat)
                .expect("the owned command wrote a heartbeat")
                .len();
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(
                length,
                std::fs::metadata(&owned.heartbeat)
                    .expect("the heartbeat remains inspectable")
                    .len()
            );
        }
    } else {
        let _ = child.kill();
        let _status = child.wait().expect("the signalled host can be waited on");
    }
    assert!(
        find_process_by_pid(pid).is_none(),
        "the real trogonai host process (pid {pid}) is still alive after this test waited on it, \
         which is exactly the stray-process failure this cleanup step exists to rule out"
    );
}

/// Unwraps a [`Completion`](trogonai_harness_terminal::client::Completion) that is
/// expected to carry a successful `Start` answer, panicking with the whole
/// completion on anything else so a failure here names what actually came
/// back instead of just "not a start result".
fn read_start_result(
    completion: &trogonai_harness_terminal::client::Completion,
) -> trogonai_harness_terminal::result::StartResult {
    let frame = completion
        .frame
        .as_ref()
        .unwrap_or_else(|| panic!("the start request never got a response frame: {completion:?}"));
    let trogonai_harness_terminal::message::MessagePayload::Response(outcome) = frame.payload() else {
        panic!("the start request's frame did not carry a response payload: {completion:?}");
    };
    match outcome.as_ref() {
        trogonai_harness_terminal::result::ActionOutcome::Success(
            trogonai_harness_terminal::result::ActionResult::Start(start),
        ) => (**start).clone(),
        other => panic!("the start request did not succeed: {other:?}"),
    }
}

struct OwnedTerminalHostLauncher {
    home: PathBuf,
    child: Mutex<Option<std::process::Child>>,
}

#[async_trait::async_trait]
impl trogonai_harness_host::HostLauncher for OwnedTerminalHostLauncher {
    async fn launch(&self, args: &[&str]) -> Result<(), trogonai_harness_host::HostLaunchError> {
        #[cfg(target_os = "macos")]
        let mut command = {
            let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
            command.args([
                "-p",
                &terminal_acceptance::sandbox_policy(&self.home),
                &terminal_acceptance::agent_binary(),
            ]);
            command
        };
        #[cfg(not(target_os = "macos"))]
        let mut command = std::process::Command::new(terminal_acceptance::agent_binary());
        command
            .args(args)
            .env("HOME", &self.home)
            .env("SHELL", "/bin/bash")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        *self.child.lock().unwrap() = Some(
            command
                .spawn()
                .map_err(|_| trogonai_harness_host::HostLaunchError::SpawnFailed)?,
        );
        Ok(())
    }
}

impl Drop for OwnedTerminalHostLauncher {
    fn drop(&mut self) {
        if let Some(child) = self.child.get_mut().unwrap().as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn owned_human_start(
    workspace: &Path,
    command: String,
    wait: trogonai_harness_terminal::request::StartWait,
) -> (trogonai_harness_terminal::request::StartRequest, AuthorityClaim) {
    struct Proof(trogonai_harness_host_native::entropy::SystemEntropy);
    impl ProofSource for Proof {
        fn proof_bytes(&mut self) -> [u8; 32] {
            let mut bytes = [0; 32];
            self.0.fill(&mut bytes);
            bytes
        }
    }
    let cwd = workspace.to_string_lossy().into_owned();
    let persistence = mint_start_persistence(
        &mut Proof(trogonai_harness_host_native::entropy::SystemEntropy::open().unwrap()),
        AuthorityPreparation {
            principal: Principal {
                profile_user: AuthorityText::new(trogonai_harness_host_native::profile_user().unwrap()).unwrap(),
                durable_session_id: SessionId::new("owned-start-conversation").unwrap(),
                workspace_root: AuthorityText::new(&cwd).unwrap(),
                cwd: AuthorityText::new(&cwd).unwrap(),
                transport_role: TransportRole::Interactive,
                backend: trogonai_harness_terminal::shell::Backend::Native,
                lifetime: TerminalLifetime::Session,
            },
            actor: ActorRole::Human,
            controls: AllowedControls::full(),
            repeated_probes: Vec::new(),
        },
    )
    .unwrap();
    let claim = AuthorityClaim {
        principal: persistence.grant().principal().clone(),
        actor: persistence.grant().actor(),
        generation: persistence.grant().generation(),
        proof: persistence.proof(),
        process_owner: None,
    };
    (
        trogonai_harness_terminal::request::StartRequest::new(
            trogonai_harness_terminal::text::AbsolutePath::new(cwd).unwrap(),
            trogonai_harness_terminal::request::StartTarget::Command {
                command: trogonai_harness_terminal::text::CommandText::new(command).unwrap(),
                wait,
            },
            trogonai_harness_terminal::shell::ShellSpec::UserLogin,
            trogonai_harness_terminal::shell::Backend::Native,
            None,
            None,
            Some(persistence),
        )
        .unwrap(),
        claim,
    )
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires the real native terminal host")]
#[test]
fn cancellation_during_start_reaps_only_its_real_shell_and_child() {
    if skip_if_unsupported("cancellation_during_start_reaps_only_its_real_shell_and_child") {
        return;
    }
    let profile = terminal_acceptance::Profile::new("start-cancel", None, false);
    file_owning_session(profile.home(), "owned-start-conversation");
    let workspace = profile.home().join("workspace");
    let launcher = OwnedTerminalHostLauncher {
        home: profile.home().to_path_buf(),
        child: Mutex::new(None),
    };
    let roots = trogonai_harness_host_native::private_state::NativePrivateRoots;
    let current_process = trogonai_harness_host_native::current_process::NativeCurrentProcess;
    let environment = trogonai_harness_host::MapEnvironment::new().with("HOME", profile.home().to_string_lossy());
    let listeners = trogonai_harness_host_native::private_listener::NativePrivateListeners;
    let processes = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
        trogonai_harness_host::Tracer::disabled(),
    );
    let clock = trogonai_harness_host_native::clock::SystemClock::new();
    let timer = trogonai_harness_host_native::clock::BlockingTimer;
    let settlement = trogonai_harness_host::CancelToken::new();
    let host = trogonai_harness_terminal::client::ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &listeners,
        process_provider: &processes,
        host_launcher: &launcher,
        clock: &clock,
        timer: &timer,
        cancel: &settlement,
    };
    let mut client = trogonai_harness_terminal::client::Runtime::new(&host);
    let (unrelated, unrelated_claim) = owned_human_start(
        &workspace,
        "sleep 30 & child=$!; printf '%s\\n' \"$$\" \"$child\" > unrelated.pids; wait \"$child\"".to_owned(),
        StartWait::Started,
    );
    let unrelated = match block_on(trogonai_harness_terminal::action_executor::execute(
        &mut client,
        None,
        ActionRequest::Start(Box::new(unrelated)),
    )) {
        ActionOutcome::Success(ActionResult::Start(result)) => result.session.session_id,
        result => panic!("the unrelated actual terminal starts: {result:?}"),
    };
    let wait_pids = |path: &Path| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !path.is_file() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::read_to_string(path)
            .expect("the actual shell wrote its PIDs")
            .lines()
            .map(|line| line.parse::<u32>().unwrap())
            .collect::<Vec<_>>()
    };
    let unrelated_pids = wait_pids(&workspace.join("unrelated.pids"));
    let target_path = workspace.join("target.pids");
    let active = trogonai_harness_host::CancelToken::new();
    let waiter_cancel = active.clone();
    let waiter_path = target_path.clone();
    let waiter = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !waiter_path.is_file() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            waiter_path.is_file(),
            "the actual Start must launch before cancellation"
        );
        waiter_cancel.cancel();
    });
    let (target, target_claim) = owned_human_start(
        &workspace,
        "sleep 30 & child=$!; printf '%s\\n' \"$$\" \"$child\" > target.pids; wait \"$child\"".to_owned(),
        StartWait::Until {
            condition: trogonai_harness_terminal::shell::ReturnCondition::Exit,
            ceiling_ms: std::num::NonZeroU64::new(20_000).unwrap(),
        },
    );
    let live_host = trogonai_harness_terminal::client::ClientHost {
        cancel: &active,
        ..host
    };
    let mut live = trogonai_harness_terminal::client::Runtime::new(&live_host);
    let outcome = block_on(trogonai_harness_terminal::action_executor::execute(
        &mut live,
        Some(&active),
        ActionRequest::Start(Box::new(target)),
    ));
    waiter.join().unwrap();
    let target_pids = wait_pids(&target_path);
    assert_eq!(target_pids.len(), 2);
    let deadline = Instant::now() + Duration::from_secs(3);
    while target_pids.iter().any(|pid| find_process_by_pid(*pid).is_some()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let target_reaped = target_pids.iter().all(|pid| find_process_by_pid(*pid).is_none());
    let unrelated_alive = unrelated_pids.iter().all(|pid| find_process_by_pid(*pid).is_some());
    let terminal_ids: Vec<SessionId> = std::fs::read_dir(
        profile
            .home()
            .join(".trogonai-agent/sessions/owned-start-conversation/terminal/state"),
    )
    .unwrap()
    .filter_map(|entry| {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let id = name.strip_prefix("record-")?.strip_suffix(".json")?;
        Some(SessionId::new(id).unwrap())
    })
    .collect();
    for id in terminal_ids {
        let claim = if id == unrelated {
            unrelated_claim.clone()
        } else {
            target_claim.clone()
        };
        let _ = block_on(trogonai_harness_terminal::action_executor::execute(
            &mut client,
            None,
            ActionRequest::Close(CloseRequest {
                session_id: id,
                policy: trogonai_harness_terminal::input::ClosePolicy::Force,
                authority: Some(claim),
            }),
        ));
    }
    assert!(
        target_reaped,
        "cancelled Start left its actual shell/child alive: {target_pids:?}; outcome={outcome:?}; fixture cleanup used exact minted authority"
    );
    assert!(
        unrelated_alive,
        "another terminal in the same conversation must remain alive"
    );
    assert!(
        matches!(outcome, ActionOutcome::Failure(ref error) if error.code == trogonai_harness_terminal::result::StructuredErrorCode::Cancelled)
            || matches!(outcome, ActionOutcome::Success(ActionResult::Start(ref start)) if start.outcome == trogonai_harness_terminal::result::ReturnOutcome::Cancelled)
    );
    let pre_cancelled = trogonai_harness_host::CancelToken::new();
    pre_cancelled.cancel();
    let (never, _) = owned_human_start(
        &workspace,
        "printf forbidden > never-spawned".to_owned(),
        StartWait::Started,
    );
    let pre_host = trogonai_harness_terminal::client::ClientHost {
        cancel: &pre_cancelled,
        ..host
    };
    let mut pre_client = trogonai_harness_terminal::client::Runtime::new(&pre_host);
    let _ = block_on(trogonai_harness_terminal::action_executor::execute(
        &mut pre_client,
        Some(&pre_cancelled),
        ActionRequest::Start(Box::new(never)),
    ));
    assert!(!workspace.join("never-spawned").exists());
}

/// Unwraps a [`Completion`](trogonai_harness_terminal::client::Completion) that is
/// expected to carry a successful `Read` answer, the same way
/// [`read_start_result`] does for `Start`.
fn read_read_result(
    completion: &trogonai_harness_terminal::client::Completion,
) -> trogonai_harness_terminal::result::ReadResult {
    let frame = completion
        .frame
        .as_ref()
        .unwrap_or_else(|| panic!("the read request never got a response frame: {completion:?}"));
    let trogonai_harness_terminal::message::MessagePayload::Response(outcome) = frame.payload() else {
        panic!("the read request's frame did not carry a response payload: {completion:?}");
    };
    match outcome.as_ref() {
        trogonai_harness_terminal::result::ActionOutcome::Success(
            trogonai_harness_terminal::result::ActionResult::Read(read),
        ) => (**read).clone(),
        other => panic!("the read request did not succeed: {other:?}"),
    }
}

/// Whether a process with this pid still exists, checked the portable way:
/// `kill(pid, 0)` sends no signal and only reports whether the pid is live
/// and reachable.
fn find_process_by_pid(pid: u32) -> Option<u32> {
    let raw = rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)?;
    rustix::process::test_kill_process(raw).ok().map(|()| pid)
}

/// What each thread of `pid` is doing, for a failure message. A platform
/// without `/proc`, or a process that is gone, reports the read error.
fn thread_states(pid: u32) -> String {
    let tasks = match std::fs::read_dir(format!("/proc/{pid}/task")) {
        Ok(tasks) => tasks,
        Err(error) => return format!("threads of {pid}: {error}"),
    };
    tasks
        .flatten()
        .map(|task| {
            let read = |name: &str| {
                std::fs::read_to_string(task.path().join(name)).unwrap_or_else(|error| format!("{name}: {error}"))
            };
            let status = read("status");
            let state = status
                .lines()
                .find(|line| line.starts_with("State:"))
                .unwrap_or(&status);
            format!(
                "thread {} {state} wchan={} syscall={}",
                read("comm").trim(),
                read("wchan").trim(),
                read("syscall").trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn the_native_composer_accepts_keypad_reports_and_navigation() {
    const TEST: &str = "the_native_composer_accepts_keypad_reports_and_navigation";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let profile = terminal_acceptance::Profile::new("keypad", None, false);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    let mut screen = trogonai_harness_terminal::engine::Grid::new(80, 24).expect("valid terminal size");
    screen
        .feed(&terminal.startup)
        .expect("startup is valid terminal output");
    write_master(
        &terminal.master,
        b"\x1b[57400;129:1u\x1b[57401;1:2u\x1b[57401;1:3u\x1bOk\x1bOs\x1bOt",
    );
    read_keypad_screen_until(&terminal, &mut screen, |grid| keypad_screen_matches(grid, "12+34", 5));
    write_master(&terminal.master, b"\x1b[57417u\x1b[57426u\x1bOy");
    read_keypad_screen_until(&terminal, &mut screen, |grid| keypad_screen_matches(grid, "12+39", 5));
    write_master(&terminal.master, b"\x1b[57417u\x7f");
    read_keypad_screen_until(&terminal, &mut screen, |grid| keypad_screen_matches(grid, "12+9", 3));
    terminal.finish();
}

fn read_keypad_screen_until(
    terminal: &AcceptancePty,
    screen: &mut trogonai_harness_terminal::engine::Grid,
    done: impl Fn(&trogonai_harness_terminal::engine::Grid) -> bool,
) {
    let bytes = read_master_until(&terminal.master, Duration::from_secs(5), |bytes| {
        let mut candidate = screen.clone();
        candidate.feed(bytes).expect("frame is valid terminal output");
        done(&candidate)
    });
    screen.feed(&bytes).expect("frame is valid terminal output");
    let mut row = String::new();
    screen.row_text_trimmed(screen.cursor_row(), &mut row);
    let cursor = screen.render_snapshot().expect("valid rendered screen").cursor();
    assert!(
        done(screen),
        "native composer did not reach the expected state: row={row:?} cursor={cursor:?}"
    );
}

fn keypad_screen_matches(grid: &trogonai_harness_terminal::engine::Grid, draft: &str, cursor: usize) -> bool {
    let mut row = String::new();
    grid.row_text_trimmed(grid.cursor_row(), &mut row);
    let snapshot = grid.render_snapshot().expect("valid rendered screen");
    row.ends_with(draft) && usize::from(snapshot.cursor().column) == 2 + cursor
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn the_native_composer_displays_keypad_selection_before_replacing_it() {
    const TEST: &str = "the_native_composer_displays_keypad_selection_before_replacing_it";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let profile = terminal_acceptance::Profile::new("keypad-selection", None, false);
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    let mut screen = trogonai_harness_terminal::engine::Grid::new(80, 24).expect("valid terminal size");
    screen
        .feed(&terminal.startup)
        .expect("startup is valid terminal output");
    write_master(&terminal.master, b"abc\x1b[57417;2u");
    read_keypad_screen_until(&terminal, &mut screen, |grid| {
        keypad_screen_matches(grid, "abc", 2)
            && grid
                .cell_at(grid.cursor_row(), 5)
                .expect("selected character")
                .style
                .flags
                .reverse
    });
    write_master(&terminal.master, b"\x1bOp");
    read_keypad_screen_until(&terminal, &mut screen, |grid| {
        keypad_screen_matches(grid, "ab0", 3)
            && !grid
                .cell_at(grid.cursor_row(), 5)
                .expect("inserted character")
                .style
                .flags
                .reverse
    });
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_tty_shell_left_running_ends_with_the_tui_that_started_it() {
    struct IndependentHeartbeat {
        child: std::process::Child,
        path: PathBuf,
    }

    impl IndependentHeartbeat {
        fn start(home: &Path) -> Self {
            let path = home.join("independent-service.heartbeat.internal.trogonai.md");
            let child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("while IFS= read -r pulse; do printf '%s\\n' \"$pulse\" >> \"$1\"; done")
                .arg("independent-heartbeat")
                .arg(&path)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .current_dir(home)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("the test owns an independent heartbeat service");
            Self { child, path }
        }

        fn advance(&mut self, phase: &str, identity: &trogonai_harness_types::process_token::ProcessInstanceToken) {
            let before = std::fs::metadata(&self.path).map_or(0, |metadata| metadata.len());
            writeln!(
                self.child.stdin.as_mut().expect("the service accepts pulses"),
                "{phase}"
            )
            .expect("the independent service still accepts work");
            let expected = format!("{phase}\n");
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                assert!(
                    self.child.try_wait().expect("the child is observable").is_none(),
                    "the unrelated service must remain alive during {phase}"
                );
                let processes = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
                    trogonai_harness_host::Tracer::disabled(),
                );
                assert_eq!(
                    processes.match_token(&self.child.id().to_string(), identity),
                    TokenMatch::Matched,
                    "the unrelated PID must still name the same process during {phase}"
                );
                if std::fs::read_to_string(&self.path)
                    .is_ok_and(|heartbeat| heartbeat.len() as u64 > before && heartbeat.ends_with(&expected))
                {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "the unrelated heartbeat must advance during {phase}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn finish(mut self) {
            drop(self.child.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(status) = self.child.try_wait().expect("the service can be reaped") {
                    assert!(status.success(), "the independent service exits on EOF");
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "the fixture must reap its independent service"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for IndependentHeartbeat {
        fn drop(&mut self) {
            if !matches!(self.child.try_wait(), Ok(Some(_))) {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    const TEST: &str = "a_tty_shell_left_running_ends_with_the_tui_that_started_it";
    if acceptance_child_or_skip(TEST) {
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
                "command": OWNED_HEARTBEAT_COMMAND,
            }),
        },
        Reply::Text("TROGONAI_PTY_TTY_STARTED"),
        Reply::ToolFor {
            id: "tty-interact",
            name: "shell_session",
            arguments_for: |session| serde_json::json!({"action": "interact", "session_id": session, "chars": "echo again\n"}),
        },
        Reply::Text("TROGONAI_PTY_TTY_INTERACTED"),
        Reply::ToolFor {
            id: "tty-stop",
            name: "shell",
            arguments_for: |session| serde_json::json!({"action": "stop", "session_id": session}),
        },
        Reply::Text("TROGONAI_PTY_TTY_STOPPED"),
    ]);
    let profile = terminal_acceptance::Profile::new("owner-lifetime", Some(provider.url()), false);
    let mut unrelated = IndependentHeartbeat::start(profile.home());
    let unrelated_identity = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
        trogonai_harness_host::Tracer::disabled(),
    )
    .capture_token(&unrelated.child.id().to_string())
    .expect("the independently owned service has an exact process identity");
    unrelated.advance("before-owner-start", &unrelated_identity);
    provider.retain_requests(&profile);
    let first = AcceptancePty::start_with_environment(TEST, &profile, &["tui"], HOST_IDLE_ENVIRONMENT);
    first.submit("Start the heartbeat.");
    first.until("Would you like to run the following command?");
    write_master(&first.master, b"1");
    first.until("TROGONAI_PTY_TTY_STARTED");
    let started: serde_json::Value =
        serde_json::from_str(&tool_result(&provider.request(1), "tty-run")).expect("the tty run answers JSON");
    assert_eq!(started["state"], "running", "{started}");
    let session = started["session_id"]
        .as_str()
        .expect("a running tty shell is retained")
        .to_owned();
    provider.bind_session(&session);
    let workspace = profile.home().join("workspace");
    let shell_pid = wait_for_owned_pid(&workspace.join("owned.pid"));
    let host_pid = terminal_host_pid(profile.home());
    assert_ne!(unrelated.child.id(), shell_pid);
    assert_ne!(unrelated.child.id(), host_pid);
    assert_owned_shell_survives_idle_grace(&workspace, profile.home(), &session, host_pid);
    unrelated.advance("while-owner-live", &unrelated_identity);
    let committed_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < committed_deadline && !profile.has_committed_turn() {
        read_master_for(&first.master, Duration::from_millis(20));
    }
    assert!(profile.has_committed_turn());

    let gesture = Instant::now();
    first.finish();
    let quit = Instant::now();
    eprintln!(
        "owner-lifetime: the TUI took {:?} to quit",
        quit.duration_since(gesture)
    );
    let stopped_after = wait_for_heartbeat_to_stop(&workspace.join("owned.heartbeat")).duration_since(gesture);
    eprintln!("owner-lifetime: heartbeat stopped {stopped_after:?} after the quit gesture");
    assert!(
        stopped_after <= OWNER_END_BUDGET,
        "the owned heartbeat outlived its TUI for {stopped_after:?}"
    );
    assert!(
        wait_for_process_exit(shell_pid, OWNER_END_BUDGET),
        "the owned shell must not survive the TUI that started it"
    );
    let host_gone = wait_for_process_exit(host_pid, HOST_IDLE_BUDGET);
    eprintln!(
        "owner-lifetime: terminal host exited {:?} after the TUI quit",
        quit.elapsed()
    );
    assert!(host_gone, "the terminal host must not keep owner-less work alive");
    assert_eq!(
        terminal_record_lifecycle(profile.home(), &session),
        "lost",
        "the durable record must say the owner went away"
    );
    unrelated.advance("after-owner-and-host-exit", &unrelated_identity);

    let id = profile.only_session_id();
    let resumed =
        AcceptancePty::start_with_environment(TEST, &profile, &["resume", "--id", &id], HOST_IDLE_ENVIRONMENT);
    let heartbeat = std::fs::read(workspace.join("owned.heartbeat")).expect("the heartbeat ran");
    resumed.submit("Type into the old shell.");
    resumed.until("Would you like to allow this action?");
    write_master(&resumed.master, b"1");
    resumed.until("TROGONAI_PTY_TTY_INTERACTED");
    let interacted: serde_json::Value =
        serde_json::from_str(&tool_result(&provider.request(3), "tty-interact")).expect("the interact answers JSON");
    assert_owner_ended(&interacted, &session);
    assert!(
        interacted["output_delta"]
            .as_str()
            .is_some_and(|output| output.contains("TROGONAI_OWNED_OUTPUT")),
        "the ended shell's output must stay readable: {interacted}"
    );
    assert_eq!(interacted["accepted_bytes"], serde_json::Value::Null, "{interacted}");

    resumed.submit("Stop the old shell.");
    resumed.until("Would you like to allow this action?");
    write_master(&resumed.master, b"1");
    resumed.until("TROGONAI_PTY_TTY_STOPPED");
    let stopped: serde_json::Value =
        serde_json::from_str(&tool_result(&provider.request(5), "tty-stop")).expect("the stop answers JSON");
    assert_owner_ended(&stopped, &session);
    assert_eq!(
        std::fs::read(workspace.join("owned.heartbeat")).expect("the heartbeat stays on disk"),
        heartbeat,
        "nothing may reach the ended shell"
    );
    assert_eq!(terminal_record_lifecycle(profile.home(), &session), "lost");
    resumed.finish();
    unrelated.advance("after-resumed-owner-exit", &unrelated_identity);
    unrelated.finish();
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_tty_shell_left_running_ends_when_the_tui_that_started_it_is_killed() {
    const TEST: &str = "a_tty_shell_left_running_ends_when_the_tui_that_started_it_is_killed";
    if acceptance_child_or_skip(TEST) {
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
                "command": OWNED_HEARTBEAT_COMMAND,
            }),
        },
        Reply::Text("TROGONAI_PTY_TTY_STARTED"),
    ]);
    let profile = terminal_acceptance::Profile::new("owner-crash", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first = AcceptancePty::start_with_environment(TEST, &profile, &["tui"], HOST_IDLE_ENVIRONMENT);
    first.submit("Start the heartbeat.");
    first.until("Would you like to run the following command?");
    write_master(&first.master, b"1");
    first.until("TROGONAI_PTY_TTY_STARTED");
    let started: serde_json::Value =
        serde_json::from_str(&tool_result(&provider.request(1), "tty-run")).expect("the tty run answers JSON");
    assert_eq!(started["state"], "running", "{started}");
    let session = started["session_id"]
        .as_str()
        .expect("a running tty shell is retained")
        .to_owned();
    let workspace = profile.home().join("workspace");
    let shell_pid = wait_for_owned_pid(&workspace.join("owned.pid"));
    let host_pid = terminal_host_pid(profile.home());

    let killed = Instant::now();
    first.crash();
    let stopped_after = wait_for_heartbeat_to_stop(&workspace.join("owned.heartbeat")).duration_since(killed);
    eprintln!("owner-crash: heartbeat stopped {stopped_after:?} after the TUI was killed");
    assert!(
        stopped_after <= OWNER_END_BUDGET,
        "the owned heartbeat outlived its killed TUI for {stopped_after:?}"
    );
    assert!(
        wait_for_process_exit(shell_pid, OWNER_END_BUDGET),
        "the owned shell must not survive the TUI that started it"
    );
    assert!(
        wait_for_process_exit(host_pid, HOST_IDLE_BUDGET),
        "the terminal host must not keep owner-less work alive"
    );
    assert_eq!(
        terminal_record_lifecycle(profile.home(), &session),
        "lost",
        "the durable record must say the owner went away"
    );
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[test]
fn a_tty_shell_left_running_ends_with_the_headless_ask_that_started_it() {
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "ask-tty-run",
            name: "shell_session",
            arguments: serde_json::json!({
                "action": "run",
                "tty": true,
                "profile": "clean",
                "yield_time_ms": 1000,
                "command": OWNED_HEARTBEAT_COMMAND,
            }),
        },
        Reply::HeldText("TROGONAI_ASK_TTY_STARTED"),
    ]);
    let profile = terminal_acceptance::Profile::new("ask-owner-lifetime", Some(provider.url()), false);
    let workspace = profile.home().join("workspace");

    let (output, session, shell_pid, host_pid) = std::thread::scope(|scope| {
        let ask = scope.spawn(|| run_headless_ask(&profile, &["Start the heartbeat and leave it running."]));
        let started: serde_json::Value =
            serde_json::from_str(&tool_result(&request_while_running(&provider, 1, &ask), "ask-tty-run"))
                .expect("the tty run answers JSON");
        assert_eq!(started["state"], "running", "{started}");
        let session = started["session_id"]
            .as_str()
            .expect("a running tty shell is retained")
            .to_owned();
        let shell_pid = wait_for_owned_pid(&workspace.join("owned.pid"));
        let host_pid = terminal_host_pid(profile.home());

        assert_owned_shell_survives_idle_grace(&workspace, profile.home(), &session, host_pid);
        provider.finish_held_request(2);
        let output = ask.join().expect("the isolated ask finishes");
        (output, session, shell_pid, host_pid)
    });
    let ended = Instant::now();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(contains(&output.stdout, b"TROGONAI_ASK_TTY_STARTED"));

    let stopped_after = wait_for_heartbeat_to_stop(&workspace.join("owned.heartbeat")).saturating_duration_since(ended);
    eprintln!("ask-owner-lifetime: heartbeat stopped {stopped_after:?} after ask ended");
    assert!(
        stopped_after <= OWNER_END_BUDGET,
        "the owned heartbeat outlived its ask for {stopped_after:?}"
    );
    assert!(
        wait_for_process_exit(shell_pid, OWNER_END_BUDGET),
        "the owned shell must not survive the ask that started it"
    );
    assert!(
        wait_for_process_exit(host_pid, HOST_IDLE_BUDGET),
        "the terminal host must not keep owner-less work alive"
    );
    assert_eq!(terminal_record_lifecycle(profile.home(), &session), "lost");
}

fn trogonai_command(profile: &terminal_acceptance::Profile, args: &[&str]) -> std::process::Command {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
        command.args(["-p", &terminal_acceptance::sandbox_policy(profile.home())]);
        command.arg(terminal_acceptance::agent_binary());
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = std::process::Command::new(terminal_acceptance::agent_binary());
    command
        .args(args)
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TERM", "xterm-256color")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .envs(HOST_IDLE_ENVIRONMENT.iter().copied())
        .current_dir(profile.home().join("workspace"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Provider request `index`, waited for under [`CHILD_TIMEOUT`] as a hang
/// guard while `ask` still runs: a fresh profile's startup and the tty
/// shell's start both sit ahead of it and can stall for seconds on a
/// busy disk, but an ask that has already ended will never send it.
fn request_while_running(
    provider: &terminal_acceptance::Provider,
    index: usize,
    ask: &std::thread::ScopedJoinHandle<'_, std::process::Output>,
) -> serde_json::Value {
    let deadline = Instant::now() + CHILD_TIMEOUT;
    loop {
        if let Some(request) = provider.requests().get(index) {
            return request.clone();
        }
        assert!(!ask.is_finished(), "the ask ended before provider request {index}");
        assert!(Instant::now() < deadline, "provider request {index} never arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run_headless_ask(profile: &terminal_acceptance::Profile, args: &[&str]) -> std::process::Output {
    let mut child = trogonai_command(profile, &["ask", "--yolo"])
        .args(args)
        .spawn()
        .expect("the actual isolated ask process starts");
    // Model work uses the workflow guard; owner-end checks begin after process exit.
    let deadline = Instant::now() + Duration::from_secs(45);
    while child.try_wait().expect("the owned child can be inspected").is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if child.try_wait().expect("the owned child can be inspected").is_none() {
        let _ = child.kill();
        let output = child.wait_with_output().expect("the killed ask is reaped");
        panic!(
            "headless ask did not settle: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    child
        .wait_with_output()
        .expect("the settled child owns its captured output")
}

#[test]
fn headless_ask_waits_for_a_valid_delayed_body_completion() {
    let delay = Duration::from_secs(12);
    let provider = terminal_acceptance::Provider::new(vec![Reply::HeldTextWithDelayedCompletion {
        text: "TROGONAI_DELAYED_HEADLESS_COMPLETION",
        delay,
    }]);
    let profile = terminal_acceptance::Profile::new("headless-delayed-body", Some(provider.url()), false);
    provider.retain_requests(&profile);
    provider.finish_held_request(1);
    let output = run_headless_ask(&profile, &["Await the controlled one-step response."]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(contains(&output.stdout, b"TROGONAI_DELAYED_HEADLESS_COMPLETION"));
    assert_eq!(provider.request_count(), 1);
    let completed_after = provider
        .held_completion_elapsed(1)
        .expect("the actual terminal provider frame was sent");
    assert!(
        completed_after >= delay,
        "the fixture exercised its delayed body completion"
    );
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[test]
fn a_tty_shell_a_subagent_left_running_ends_with_the_ask_that_spawned_it() {
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "spawn-child",
            name: "subagent",
            arguments: serde_json::json!({"command": {"create": {
                "name": "heartbeat",
                "mode": "one_off",
                "prompt": "Start the heartbeat and leave it running.",
            }}}),
        },
        Reply::Tool {
            id: "child-tty-run",
            name: "shell_session",
            arguments: serde_json::json!({
                "action": "run",
                "tty": true,
                "profile": "clean",
                "yield_time_ms": 1000,
                "command": OWNED_HEARTBEAT_COMMAND,
            }),
        },
        Reply::Text("TROGONAI_CHILD_TTY_STARTED"),
        Reply::Text("TROGONAI_PARENT_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new("subagent-owner-lifetime", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let workspace = profile.home().join("workspace");

    let output = run_headless_ask(
        &profile,
        &["--tools", "+subagent", "Have a subagent start the heartbeat."],
    );
    let ended = Instant::now();
    terminal_acceptance::persist_requests(&profile, &provider);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        contains(&output.stdout, b"TROGONAI_PARENT_DONE"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let started: serde_json::Value =
        serde_json::from_str(&tool_result(&provider.request(2), "child-tty-run")).expect("the tty run answers JSON");
    assert_eq!(started["state"], "running", "{started}");
    let session = started["session_id"]
        .as_str()
        .expect("a running tty shell is retained")
        .to_owned();
    let shell_pid = wait_for_owned_pid(&workspace.join("owned.pid"));

    let stopped_after = wait_for_heartbeat_to_stop(&workspace.join("owned.heartbeat")).saturating_duration_since(ended);
    eprintln!("subagent-owner-lifetime: heartbeat stopped {stopped_after:?} after ask ended");
    assert!(
        stopped_after <= OWNER_END_BUDGET,
        "the subagent's heartbeat outlived the ask that spawned it for {stopped_after:?}"
    );
    assert!(
        wait_for_process_exit(shell_pid, OWNER_END_BUDGET),
        "the subagent's shell must not survive the ask that spawned it"
    );
    assert_eq!(terminal_record_lifecycle(profile.home(), &session), "lost");
}

#[test]
fn a_tty_shell_left_running_ends_with_the_acp_server_that_started_it() {
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "acp-tty-run",
            name: "shell_session",
            arguments: serde_json::json!({
                "action": "run",
                "tty": true,
                "profile": "clean",
                "yield_time_ms": 1000,
                "command": OWNED_HEARTBEAT_COMMAND,
            }),
        },
        Reply::Text("TROGONAI_ACP_TTY_STARTED"),
    ]);
    let profile = terminal_acceptance::Profile::new("acp-owner-lifetime", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let workspace = profile.home().join("workspace");
    let mut client = AcpClient::spawn(&profile);
    client.call(
        "initialize",
        serde_json::json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"owner-lifetime","version":"1"}}),
    );
    let created = client.call("session/new", serde_json::json!({"cwd": workspace, "mcpServers": []}));
    let acp_session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("session/new answers a session: {created}"))
        .to_owned();
    let prompted = client.call(
        "session/prompt",
        serde_json::json!({"sessionId": acp_session, "prompt": [{"type":"text","text":"Start the heartbeat and leave it running."}]}),
    );
    assert!(prompted.get("error").is_none(), "{prompted}");
    let started = wait_for_tool_result(&provider, "acp-tty-run");
    assert_only_main_acp_requests(&provider);
    assert_eq!(started["state"], "running", "{started}");
    let session = started["session_id"]
        .as_str()
        .expect("a running tty shell is retained")
        .to_owned();
    let shell_pid = wait_for_owned_pid(&workspace.join("owned.pid"));
    let host_pid = terminal_host_pid(profile.home());

    assert_owned_shell_survives_idle_grace(&workspace, profile.home(), &session, host_pid);
    let ended = client.close_input();
    let stopped_after = wait_for_heartbeat_to_stop(&workspace.join("owned.heartbeat")).saturating_duration_since(ended);
    eprintln!("acp-owner-lifetime: heartbeat stopped {stopped_after:?} after the ACP client hung up");
    assert!(
        stopped_after <= OWNER_END_BUDGET,
        "the owned heartbeat outlived its ACP server for {stopped_after:?}"
    );
    assert!(
        wait_for_process_exit(shell_pid, OWNER_END_BUDGET),
        "the owned shell must not survive the ACP server that started it"
    );
    assert!(
        wait_for_process_exit(host_pid, HOST_IDLE_BUDGET),
        "the terminal host must not keep owner-less work alive"
    );
    assert_eq!(terminal_record_lifecycle(profile.home(), &session), "lost");
}

fn assert_only_main_acp_requests(provider: &terminal_acceptance::Provider) {
    let requests = provider.requests();
    assert!(
        !requests.is_empty() && requests.iter().all(|request| request["tools"].is_array()),
        "saved session_titles=false must send only main turns: {requests:?}"
    );
}

fn wait_for_tool_result(provider: &terminal_acceptance::Provider, id: &str) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        for request in provider.requests() {
            if let Some(message) = request["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
            {
                let content = message["content"].as_str().expect("the native tool result is text");
                return serde_json::from_str(content).expect("the tty run answers JSON");
            }
        }
        assert!(
            Instant::now() < deadline,
            "provider never received a tool result for {id:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn an_acp_server_ends_promptly_on_sigterm_while_its_prompt_stream_is_held() {
    let provider = terminal_acceptance::Provider::new(vec![Reply::PendingStream("TROGONAI_ACP_HELD")]);
    let profile = terminal_acceptance::Profile::new("acp-sigterm-held-stream", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let workspace = profile.home().join("workspace");
    let mut client = AcpClient::spawn(&profile);
    let session = client.open_session(&workspace);
    client.request(
        "session/prompt",
        serde_json::json!({"sessionId": session, "prompt": [{"type":"text","text":"Keep streaming."}]}),
    );
    client.serve_until_text("TROGONAI_ACP_HELD");
    assert_only_main_acp_requests(&provider);

    let signalled = Instant::now();
    rustix::process::kill_process(client.pid(), rustix::process::Signal::TERM)
        .expect("the ACP server can be signalled");
    let status = wait_for_child(&mut client.child, ASK_SIGNAL_EXIT_BUDGET);
    let elapsed = signalled.elapsed();
    let status = status.unwrap_or_else(|| panic!("the ACP server outlived SIGTERM by {elapsed:?}"));
    eprintln!("acp-sigterm: exited {elapsed:?} after SIGTERM with {status:?}");
    assert_eq!(status.signal(), Some(libc_sigterm()), "{status:?}");
    assert!(
        wait_until(Duration::from_secs(1), || provider.stream_disconnected()),
        "the held stream must be hung up"
    );
}

#[test]
fn an_acp_server_whose_client_hangs_up_mid_command_ends_the_command_and_exits_promptly() {
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "acp-blocked-run",
            name: "shell",
            arguments: serde_json::json!({
                "action": "run",
                "yield_time_ms": 30000,
                "command": "printf '%s\\n' \"$$\" > blocked.pid; exec sleep 600",
            }),
        },
        Reply::Text("TROGONAI_ACP_BLOCKED_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new("acp-eof-blocked-command", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let workspace = profile.home().join("workspace");
    let mut client = AcpClient::spawn(&profile);
    let session = client.open_session(&workspace);
    client.request(
        "session/prompt",
        serde_json::json!({"sessionId": session, "prompt": [{"type":"text","text":"Run the long command."}]}),
    );
    let pid_file = workspace.join("blocked.pid");
    client.serve_until(|| std::fs::read_to_string(&pid_file).is_ok_and(|text| text.trim().parse::<i32>().is_ok()));
    assert_only_main_acp_requests(&provider);
    let command_pid = wait_for_owned_pid(&pid_file);

    client.input = None;
    let closed = Instant::now();
    let status = wait_for_child(&mut client.child, ACP_HANGUP_EXIT_BUDGET);
    let elapsed = closed.elapsed();
    let status = status.unwrap_or_else(|| {
        panic!(
            "the ACP server outlived its client by {elapsed:?}: stderr={}",
            client.stderr()
        )
    });
    eprintln!("acp-eof-blocked: exited {elapsed:?} after hangup with {status:?}");
    assert!(status.success(), "{status:?}: {}", client.stderr());
    assert!(
        wait_for_process_exit(command_pid, OWNER_END_BUDGET),
        "the command must not survive the ACP server that ran it"
    );
}

const ACP_HANGUP_EXIT_BUDGET: Duration = Duration::from_secs(5);

fn wait_until(within: Duration, mut reached: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    while !reached() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

struct AcpClient {
    child: std::process::Child,
    input: Option<std::process::ChildStdin>,
    frames: std::sync::mpsc::Receiver<serde_json::Value>,
    next_id: u64,
    stderr: Arc<Mutex<String>>,
}

impl AcpClient {
    fn spawn(profile: &terminal_acceptance::Profile) -> Self {
        let mut command = trogonai_command(profile, &["acp"]);
        command.stdin(Stdio::piped());
        let mut child = command.spawn().expect("the actual isolated ACP server starts");
        let input = child.stdin.take();
        let output = child.stdout.take().expect("the ACP server writes frames");
        let mut stderr_pipe = child
            .stderr
            .take()
            .expect("the ACP server's standard error was requested piped");
        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_writer = Arc::clone(&stderr);
        std::thread::spawn(move || {
            let mut chunk = [0_u8; 4096];
            loop {
                match stderr_pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let text = String::from_utf8_lossy(&chunk[..count]);
                        stderr_writer
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push_str(&text);
                    }
                }
            }
        });
        let (sender, frames) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                if let Ok(frame) = serde_json::from_str::<serde_json::Value>(&line)
                    && sender.send(frame).is_err()
                {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            frames,
            next_id: 1,
            stderr,
        }
    }

    fn send(&mut self, frame: &serde_json::Value) {
        let input = self.input.as_mut().expect("the ACP server is still listening");
        writeln!(input, "{frame}").expect("the ACP server reads frames");
        input.flush().expect("the ACP server reads frames");
    }

    fn call(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let id = self.request(method, params);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("the ACP server answers {method}: stderr={}", self.stderr()));
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
            self.answer_server_request(&frame);
        }
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        id
    }

    fn serve_until(&mut self, mut reached: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !reached() {
            assert!(
                Instant::now() < deadline,
                "the ACP turn never got there: stderr={}",
                self.stderr()
            );
            if let Ok(frame) = self.frames.recv_timeout(Duration::from_millis(10)) {
                self.answer_server_request(&frame);
            }
        }
    }

    fn serve_until_text(&mut self, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("ACP never delivered {expected}: stderr={}", self.stderr()));
            self.answer_server_request(&frame);
            if frame["method"] == "session/update"
                && frame["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
                && frame["params"]["update"]["content"]["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(expected))
            {
                return;
            }
            assert!(Instant::now() < deadline, "ACP never delivered {expected}");
        }
    }

    fn answer_server_request(&mut self, frame: &serde_json::Value) {
        if frame.get("id").is_none() || frame.get("method").is_none() {
            return;
        }
        let answer = if frame["method"] == "session/request_permission" {
            let option = frame["params"]["options"]
                .as_array()
                .and_then(|options| options.iter().find(|option| option["kind"] == "allow_once"))
                .and_then(|option| option["optionId"].as_str())
                .expect("a permission request offers a one-time approval")
                .to_owned();
            serde_json::json!({"jsonrpc":"2.0","id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}})
        } else {
            serde_json::json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32601,"message":"No client capability for this method"}})
        };
        self.send(&answer);
    }

    fn stderr(&self) -> String {
        self.stderr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn open_session(&mut self, workspace: &Path) -> String {
        self.call(
            "initialize",
            serde_json::json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"bounded-exit","version":"1"}}),
        );
        let created = self.call("session/new", serde_json::json!({"cwd": workspace, "mcpServers": []}));
        created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("session/new answers a session: {created}"))
            .to_owned()
    }

    fn pid(&self) -> rustix::process::Pid {
        rustix::process::Pid::from_raw(i32::try_from(self.child.id()).expect("a pid fits")).expect("a live pid")
    }

    fn close_input(&mut self) -> Instant {
        self.input = None;
        let closed = Instant::now();
        assert!(
            wait_for_child(&mut self.child, Duration::from_secs(10)).is_some_and(|status| status.success()),
            "the ACP server must exit cleanly once its client hangs up"
        );
        closed
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

fn wait_for_child(child: &mut std::process::Child, within: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = child.try_wait().expect("the owned child can be inspected") {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

const OWNED_HEARTBEAT_COMMAND: &str = "printf 'TROGONAI_OWNED_OUTPUT\\n'; printf '%s\\n' \"$$\" > owned.pid; while :; do printf x >> owned.heartbeat; sleep 0.05; done";
const OWNER_END_BUDGET: Duration = Duration::from_secs(5);
const HOST_IDLE_BUDGET: Duration = Duration::from_secs(5);
const HOST_IDLE_ENVIRONMENT: &[(&str, &str)] = &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "500")];

fn assert_owner_ended(answer: &serde_json::Value, session: &str) {
    assert_eq!(answer["session_id"], session, "{answer}");
    assert_eq!(answer["state"], "lost", "{answer}");
    assert_eq!(answer["termination_indeterminate"], true, "{answer}");
    assert!(
        answer["retry_guidance"]
            .as_str()
            .is_some_and(|guidance| guidance.contains("do not blindly rerun")),
        "an ended shell must say how to go on: {answer}"
    );
}

fn wait_for_owned_pid(path: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(pid) = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "the owned shell never wrote its pid");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn assert_owned_shell_survives_idle_grace(workspace: &Path, home: &Path, session: &str, host_pid: u32) {
    let heartbeat = workspace.join("owned.heartbeat");
    let before = std::fs::metadata(&heartbeat)
        .expect("the owned shell wrote a heartbeat")
        .len();
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        find_process_by_pid(host_pid).is_some(),
        "a running shell keeps its terminal host alive beyond the idle grace"
    );
    assert!(
        std::fs::metadata(&heartbeat)
            .expect("the heartbeat stays readable")
            .len()
            > before,
        "the owned shell keeps running while its owner is alive"
    );
    assert_eq!(terminal_record_lifecycle(home, session), "running");
}

fn terminal_host_pid(home: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let pid = std::fs::read_to_string(home.join(".trogonai-agent/terminal-host/host.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|host| host["pid"].as_str().and_then(|pid| pid.parse().ok()));
        if let Some(pid) = pid {
            return pid;
        }
        assert!(Instant::now() < deadline, "a started terminal host publishes its pid");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_process_exit(pid: u32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if find_process_by_pid(pid).is_none() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    find_process_by_pid(pid).is_none()
}

/// When the heartbeat file last grew, once it has stayed unchanged for long
/// enough to call it stopped.
fn wait_for_heartbeat_to_stop(path: &Path) -> Instant {
    const QUIET: Duration = Duration::from_millis(500);
    let start = Instant::now();
    let deadline = start + OWNER_END_BUDGET + QUIET + Duration::from_secs(2);
    let mut size = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let mut last_growth = start;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        let now = std::fs::metadata(path).map_or(0, |meta| meta.len());
        if now != size {
            size = now;
            last_growth = Instant::now();
        } else if last_growth.elapsed() >= QUIET {
            break;
        }
    }
    last_growth
}

fn terminal_record_lifecycle(home: &Path, session: &str) -> String {
    let path = std::fs::read_dir(home.join(".trogonai-agent/sessions"))
        .expect("the profile files its sessions")
        .map(|owner| {
            owner
                .expect("a session directory")
                .path()
                .join(format!("terminal/state/record-{session}.json"))
        })
        .find(|path| path.exists())
        .expect("the terminal is filed beside the session that started it");
    let text = std::fs::read_to_string(&path).expect("the terminal record stays on disk");
    let record: serde_json::Value = serde_json::from_str(&text).expect("the record is JSON");
    record["lifecycle"]
        .as_str()
        .expect("the record names a lifecycle")
        .to_owned()
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_resumed_session_commits_a_tool_turn_and_keeps_going() {
    const TEST: &str = "a_resumed_session_commits_a_tool_turn_and_keeps_going";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Text("TROGONAI_PTY_SAVED_ANSWER"),
        Reply::Tool {
            id: "unknown-shell",
            name: "shell_session",
            arguments: serde_json::json!({"action": "interact", "session_id": "abcdefghijkl", "chars": "x\n"}),
        },
        Reply::Text("TROGONAI_PTY_RESUMED_ANSWER"),
        Reply::Text("TROGONAI_PTY_THIRD_ANSWER"),
    ]);
    let profile = terminal_acceptance::Profile::new("resume-tool-turn", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first = AcceptancePty::start(TEST, &profile, &["tui"]);
    first.submit("one");
    first.until("TROGONAI_PTY_SAVED_ANSWER");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !profile.has_committed_turn() {
        read_master_for(&first.master, Duration::from_millis(20));
    }
    assert!(profile.has_committed_turn());
    first.finish();
    let id = profile.only_session_id();
    let resumed = AcceptancePty::start(TEST, &profile, &["resume", "--id", &id]);
    resumed.submit("two");
    resumed.until("Allow shell_session?");
    write_master(&resumed.master, b"1");
    resumed.until("TROGONAI_PTY_RESUMED_ANSWER");
    resumed.submit("three");
    resumed.until("TROGONAI_PTY_THIRD_ANSWER");
    resumed.finish();
    terminal_acceptance::persist_requests(&profile, &provider);
}

fn file_owning_session(home: &Path, durable_session_id: &str) {
    let sessions = home.join(".trogonai-agent/sessions");
    for dir in [
        home.join(".trogonai-agent"),
        sessions.clone(),
        sessions.join(durable_session_id),
    ] {
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("cannot file {}: {error}", dir.display()),
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("a filed session directory is private");
    }
}

#[test]
fn a_headless_ask_ends_promptly_on_sigterm_while_its_stream_is_held() {
    let provider = terminal_acceptance::Provider::new(vec![Reply::PendingStream("TROGONAI_ASK_HELD")]);
    let profile = terminal_acceptance::Profile::new("ask-sigterm-held-stream", Some(provider.url()), false);
    let mut child = trogonai_command(&profile, &["ask", "--yolo", "Keep streaming."])
        .spawn()
        .expect("the actual isolated ask process starts");
    let _ = provider.request(0);

    let signalled = Instant::now();
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(i32::try_from(child.id()).expect("a pid fits")).expect("a live pid"),
        rustix::process::Signal::TERM,
    )
    .expect("the ask can be signalled");
    let status = wait_for_child(&mut child, ASK_SIGNAL_EXIT_BUDGET);
    let elapsed = signalled.elapsed();
    if status.is_none() {
        let _ = child.kill();
    }
    let status = status.unwrap_or_else(|| panic!("the ask outlived SIGTERM by {elapsed:?}"));
    eprintln!("ask-sigterm: exited {elapsed:?} after SIGTERM with {status:?}");
    assert_eq!(status.signal(), Some(libc_sigterm()), "{status:?}");
    assert!(
        wait_until(Duration::from_secs(1), || provider.stream_disconnected()),
        "the held stream must be hung up"
    );
}

const ASK_SIGNAL_EXIT_BUDGET: Duration = Duration::from_secs(3);

fn libc_sigterm() -> i32 {
    rustix::process::Signal::TERM.as_raw()
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_footer_shows_the_active_model_and_permission_mode() {
    const TEST: &str = "native_tui_footer_shows_the_active_model_and_permission_mode";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("footer-state", Some(provider.url()), false);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["models"]["pty"] = serde_json::json!("pty/footer-proof-model");
    std::fs::write(settings_path, settings.to_string()).unwrap();
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    let startup = terminal.until_all_with_prefix(&["footer-proof-model", "ask"], terminal.startup.clone());
    let startup = String::from_utf8_lossy(&startup);
    assert!(
        startup.contains("footer-proof-model"),
        "the footer must show the active configured model: {startup}"
    );
    assert!(
        startup.contains("ask"),
        "the footer must show the active permission mode: {startup}"
    );
    assert!(provider.requests().is_empty());
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_default_deny_refuses_a_forbidden_read_before_dispatch() {
    const TEST: &str = "native_tui_default_deny_refuses_a_forbidden_read_before_dispatch";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        terminal_acceptance::Reply::Tool {
            id: "forbidden-read",
            name: "read_file",
            arguments: serde_json::json!({"path":"forbidden-sentinel.txt"}),
        },
        terminal_acceptance::Reply::Text("TROGONAI_FORBIDDEN_READ_DENIED"),
    ]);
    let profile = terminal_acceptance::Profile::new("forbidden-read", Some(provider.url()), false);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["permission"] = serde_json::json!({
        "*":"deny",
        "capability_search":"allow",
        "mcp_select_tool":"allow",
        "mcp_wire_echo_0":"allow"
    });
    std::fs::write(settings_path, settings.to_string()).unwrap();
    const SENTINEL: &str = "TROGONAI_FORBIDDEN_READ_SENTINEL";
    std::fs::write(profile.home().join("workspace/forbidden-sentinel.txt"), SENTINEL).unwrap();
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Run the controlled permission acceptance request.");
    terminal.until("TROGONAI_FORBIDDEN_READ_DENIED");
    let followup = provider.request(1);
    let denied = tool_result(&followup, "forbidden-read");
    assert!(trogonai_harness_contracts::is_permission_denied(&denied), "{denied}");
    assert!(!followup.to_string().contains(SENTINEL));
    terminal.finish();
}

struct ApprovalOwnedProcess {
    pid: String,
    token: trogonai_harness_types::process_token::ProcessInstanceToken,
}

impl ApprovalOwnedProcess {
    fn capture(pid: u32) -> Self {
        let pid = pid.to_string();
        let token = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
            trogonai_harness_host::Tracer::disabled(),
        )
        .capture_token(&pid)
        .expect("the actually running owned process has a native identity");
        Self { pid, token }
    }

    fn assert_running(&self) {
        assert_eq!(
            trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
                trogonai_harness_host::Tracer::disabled(),
            )
            .match_token(&self.pid, &self.token),
            trogonai_harness_types::process_token::TokenMatch::Matched
        );
    }

    fn assert_gone(&self) {
        let processes = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
            trogonai_harness_host::Tracer::disabled(),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(
                processes.match_token(&self.pid, &self.token),
                TokenMatch::Missing | TokenMatch::Mismatched
            ) {
                return;
            }
            assert!(Instant::now() < deadline, "owned process {} survived", self.pid);
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ApprovalOwnedProcess {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
                trogonai_harness_host::Tracer::disabled(),
            )
            .signal_process(&self.pid, &self.token);
        }
    }
}

fn approval_terminal_record(
    profile: &terminal_acceptance::Profile,
    session: &str,
) -> trogonai_harness_terminal::store::RecordWire {
    let owner = profile.only_session_id();
    let record: trogonai_harness_terminal::store::RecordWire = serde_json::from_slice(
        &std::fs::read(
            profile
                .home()
                .join(".trogonai-agent/sessions")
                .join(&owner)
                .join(format!("terminal/state/record-{session}.json")),
        )
        .expect("the owned terminal has a durable native record"),
    )
    .expect("the terminal record uses the public native wire codec");
    assert_eq!(record.session_id.as_str(), session);
    assert_eq!(record.owner_session_id.as_str(), owner);
    record
}

fn approval_shell_result(provider: &terminal_acceptance::Provider, request: usize, call: &str) -> serde_json::Value {
    serde_json::from_str(&tool_result(&provider.request(request), call))
        .expect("the actual registered shell returned JSON")
}

fn assert_approval_ctrl_c_denied(provider: &terminal_acceptance::Provider, request: usize, call: &str) {
    let denied = tool_result(&provider.request(request), call);
    assert!(trogonai_harness_contracts::is_permission_denied(&denied), "{denied}");
    assert_eq!(
        trogonai_harness_contracts::permission_denial_reason(&denied),
        Some(trogonai_harness_contracts::ToolPermissionDenialReason::UserDenied)
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_semantic_output_waits_for_a_slow_admitted_command() {
    const TEST: &str = "native_semantic_output_waits_for_a_slow_admitted_command";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "slow-workflow-command",
            name: "shell_session",
            arguments: serde_json::json!({
                "action": "run",
                "profile": "clean",
                "yield_time_ms": 10000,
                "command": "sleep 6; printf 'TROGONAI_SLOW_COMMAND_DONE\\n' > slow-workflow-effect",
            }),
        },
        Reply::Text("TROGONAI_SLOW_WORKFLOW_FINISHED"),
    ]);
    let profile = terminal_acceptance::Profile::new(TEST, Some(provider.url()), false);
    provider.retain_requests(&profile);
    let effect = profile.home().join("workspace/slow-workflow-effect");
    let workflow_deadline = Instant::now() + WORKFLOW_TIMEOUT;
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    let tui = ApprovalOwnedProcess::capture(terminal.pid);
    terminal.submit("Run the controlled slow command once after approval.");
    wait_for_native_workflow_output(
        &terminal,
        &tui,
        workflow_deadline,
        "Would you like to run the following command?",
    );
    assert_eq!(provider.request_count(), 1);
    assert!(!effect.exists(), "the command must await actual approval");
    write_master(&terminal.master, b"1");
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_SLOW_WORKFLOW_FINISHED");
    assert_eq!(provider.request_count(), 2);
    let completed = approval_shell_result(&provider, 1, "slow-workflow-command");
    assert_eq!(completed["state"], "completed");
    assert_eq!(completed["exit_code"], 0);
    assert_eq!(std::fs::read(&effect).unwrap(), b"TROGONAI_SLOW_COMMAND_DONE\n");
    terminal.finish();
    tui.assert_gone();
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn persistent_shell_approval_ctrl_c_preserves_the_live_tty_state() {
    const TEST: &str = "persistent_shell_approval_ctrl_c_preserves_the_live_tty_state";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    persistent_tty_approval_ctrl_c_case(TEST, persistent_tty_denied_arguments);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn persistent_shell_approval_ctrl_c_handles_a_delayed_tty_reply() {
    const TEST: &str = "persistent_shell_approval_ctrl_c_handles_a_delayed_tty_reply";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    persistent_tty_approval_ctrl_c_case(TEST, delayed_persistent_tty_denied_arguments);
}

fn persistent_tty_denied_arguments(session: &str) -> serde_json::Value {
    const MUTATE: &str = concat!(
        r#"export TROGONAI_APPROVAL_STATE=changed; unalias trogonai_approval_probe; printf changed > sentinel.internal.trogonai.md; printf denied > ../denied-input.internal.trogonai.md; cd /; printf 'TROGONAI_PERSISTENT_UNAUTHORIZED\n'"#,
        "\n"
    );
    serde_json::json!({"action":"interact", "session_id":session, "chars":MUTATE, "yield_time_ms":1000})
}

fn delayed_persistent_tty_denied_arguments(session: &str) -> serde_json::Value {
    std::thread::sleep(Duration::from_secs(6));
    persistent_tty_denied_arguments(session)
}

fn wait_for_native_workflow_output(
    terminal: &AcceptancePty,
    tui: &ApprovalOwnedProcess,
    deadline: Instant,
    needle: &str,
) {
    let mut output = Vec::new();
    while !contains(&output, needle.as_bytes()) {
        assert!(
            Instant::now() < deadline,
            "the native workflow output must arrive within its scenario watchdog: {}",
            String::from_utf8_lossy(&output)
        );
        tui.assert_running();
        output.extend(read_master_for(&terminal.master, Duration::from_millis(20)));
    }
}

fn persistent_tty_approval_ctrl_c_case(test: &str, denied_arguments_for: fn(&str) -> serde_json::Value) {
    const READER: &str = r#"stty -echo; if [ -n "${BASH_VERSION-}" ]; then shopt -s expand_aliases; fi; printf '%s\n' "$$" > approval-shell.pid; printf 'TROGONAI_PERSISTENT_READER_READY\n'; while IFS= read -r line; do eval "$line"; done"#;
    const SEED: &str = concat!(
        r#"mkdir -p approval-state; cd approval-state; export TROGONAI_APPROVAL_STATE=seed; alias trogonai_approval_probe='printf alias:seed'; printf seed > sentinel.internal.trogonai.md; printf 'TROGONAI_PERSISTENT_STATE_READY\n'"#,
        "\n"
    );
    const INSPECT: &str = concat!(
        r#"pwd -P; printf 'env:%s\n' "$TROGONAI_APPROVAL_STATE"; eval trogonai_approval_probe; printf '\n'; printf 'sentinel:'; cat sentinel.internal.trogonai.md; printf '\n'; printf 'pid:%s\n' "$$""#,
        "\n"
    );
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "persistent-run",
            name: "shell_session",
            arguments: serde_json::json!({"action":"run", "profile":"clean", "tty":true, "command":READER, "yield_time_ms":1000}),
        },
        Reply::Text("TROGONAI_PERSISTENT_RUN_DONE"),
        Reply::ToolFor {
            id: "persistent-seed",
            name: "shell_session",
            arguments_for: |session| serde_json::json!({"action":"interact", "session_id":session, "chars":SEED, "yield_time_ms":1000}),
        },
        Reply::Text("TROGONAI_PERSISTENT_SEED_DONE"),
        Reply::ToolFor {
            id: "persistent-denied",
            name: "shell_session",
            arguments_for: denied_arguments_for,
        },
        Reply::Text("TROGONAI_PERSISTENT_DENIED_DONE"),
        Reply::ToolFor {
            id: "persistent-inspect",
            name: "shell_session",
            arguments_for: |session| serde_json::json!({"action":"interact", "session_id":session, "chars":INSPECT, "yield_time_ms":1000}),
        },
        Reply::Text("TROGONAI_PERSISTENT_INSPECT_DONE"),
        Reply::ToolFor {
            id: "persistent-stop",
            name: "shell",
            arguments_for: |session| serde_json::json!({"action":"stop", "session_id":session}),
        },
        Reply::Text("TROGONAI_PERSISTENT_STOP_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new(test, Some(provider.url()), false);
    provider.retain_requests(&profile);
    let workflow_deadline = Instant::now() + WORKFLOW_TIMEOUT;
    let terminal = AcceptancePty::start_with_environment(
        test,
        &profile,
        &["tui"],
        &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "500")],
    );
    let tui = ApprovalOwnedProcess::capture(terminal.pid);
    let workspace = profile.home().join("workspace");
    let sentinel = workspace.join("approval-state/sentinel.internal.trogonai.md");
    let denied_marker = workspace.join("denied-input.internal.trogonai.md");
    terminal.submit("Offer the persistent TTY reader for one-time approval.");
    wait_for_native_workflow_output(
        &terminal,
        &tui,
        workflow_deadline,
        "Would you like to run the following command?",
    );
    assert_eq!(provider.request_count(), 1);
    assert!(!workspace.join("approval-shell.pid").exists());
    write_master(&terminal.master, b"1");
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_PERSISTENT_RUN_DONE");
    let started = approval_shell_result(&provider, 1, "persistent-run");
    assert_eq!(started["state"], "running");
    assert_eq!(started["backend"], "tty");
    let session = started["session_id"]
        .as_str()
        .expect("published TTY session")
        .to_owned();
    provider.bind_session(&session);
    let shell = ApprovalOwnedProcess::capture(wait_for_owned_pid(&workspace.join("approval-shell.pid")));
    let host = ApprovalOwnedProcess::capture(terminal_host_pid(profile.home()));
    shell.assert_running();

    terminal.submit("Offer a separate input that seeds state in the same shell.");
    wait_for_native_workflow_output(
        &terminal,
        &tui,
        workflow_deadline,
        "Would you like to allow this action?",
    );
    assert_eq!(provider.request_count(), 3);
    assert!(!sentinel.exists());
    shell.assert_running();
    write_master(&terminal.master, b"1");
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_PERSISTENT_SEED_DONE");
    let seeded = approval_shell_result(&provider, 3, "persistent-seed");
    assert_eq!(seeded["session_id"], session);
    assert_eq!(seeded["state"], "running");
    assert_eq!(seeded["accepted_bytes"], SEED.len());
    assert!(
        seeded["output_delta"]
            .as_str()
            .expect("actual reader output")
            .contains("TROGONAI_PERSISTENT_STATE_READY")
    );
    assert_eq!(std::fs::read(&sentinel).expect("approved state was seeded"), b"seed");
    let before = approval_terminal_record(&profile, &session);
    assert_eq!(before.attention.write_lease(), WriteLease::None);

    terminal.submit("Offer mutating input, then leave its approval pending for Ctrl-C.");
    wait_for_native_workflow_output(
        &terminal,
        &tui,
        workflow_deadline,
        "Would you like to allow this action?",
    );
    assert_eq!(provider.request_count(), 5);
    assert!(!denied_marker.exists());
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"seed");
    shell.assert_running();
    let pending = approval_terminal_record(&profile, &session);
    assert_eq!(pending.output_cursor, before.output_cursor);
    assert_eq!(pending.attention.write_lease(), WriteLease::None);
    send_ctrl_c(&terminal.master);
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_PERSISTENT_DENIED_DONE");
    assert_approval_ctrl_c_denied(&provider, 5, "persistent-denied");
    assert_eq!(provider.request_count(), 6);
    assert!(!denied_marker.exists());
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"seed");
    let denied = approval_terminal_record(&profile, &session);
    assert_eq!(denied.output_cursor, before.output_cursor);
    assert_eq!(denied.attention.write_lease(), WriteLease::None);
    shell.assert_running();

    terminal.submit("Offer a fresh approved inspection of the same retained shell.");
    wait_for_native_workflow_output(
        &terminal,
        &tui,
        workflow_deadline,
        "Would you like to allow this action?",
    );
    assert_eq!(provider.request_count(), 7);
    shell.assert_running();
    write_master(&terminal.master, b"1");
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_PERSISTENT_INSPECT_DONE");
    let inspected = approval_shell_result(&provider, 7, "persistent-inspect");
    assert_eq!(inspected["session_id"], session);
    assert_eq!(inspected["state"], "running");
    assert_eq!(inspected["accepted_bytes"], INSPECT.len());
    assert_eq!(
        inspected["output_delta"]
            .as_str()
            .expect("actual retained shell state")
            .replace("\r\n", "\n"),
        format!(
            "{}\nenv:seed\nalias:seed\nsentinel:seed\npid:{}\n",
            workspace.join("approval-state").display(),
            shell.pid
        )
    );
    shell.assert_running();
    assert!(!denied_marker.exists());
    terminal.submit("Offer an explicit stop of the retained shell.");
    wait_for_native_workflow_output(
        &terminal,
        &tui,
        workflow_deadline,
        "Would you like to allow this action?",
    );
    assert_eq!(provider.request_count(), 9);
    shell.assert_running();
    write_master(&terminal.master, b"1");
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_PERSISTENT_STOP_DONE");
    assert_eq!(
        approval_shell_result(&provider, 9, "persistent-stop")["state"],
        "stopped"
    );
    assert_eq!(provider.request_count(), 10);
    shell.assert_gone();
    terminal.finish();
    tui.assert_gone();
    host.assert_gone();
    shell.assert_gone();
    assert!(!denied_marker.exists());
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn persistent_shell_approval_ctrl_c_preserves_the_default_user_startup_cache() {
    const TEST: &str = "persistent_shell_approval_ctrl_c_preserves_the_default_user_startup_cache";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "cached-state-set",
            name: "shell",
            arguments: serde_json::json!({
                "action":"run", "yield_time_ms":1000,
                "command":"cd /; export TROGONAI_SHELL_LIFETIME_LEAK=changed; alias trogonai_lifetime_probe=':'; pwd -P; printf 'env:%s\\n' \"$TROGONAI_SHELL_LIFETIME_LEAK\"; alias trogonai_lifetime_probe >/dev/null 2>&1 && printf 'alias:present\\n'",
            }),
        },
        Reply::Text("TROGONAI_CACHED_STATE_SET"),
        Reply::Tool {
            id: "cached-state-denied",
            name: "shell",
            arguments: serde_json::json!({
                "action":"run", "yield_time_ms":1000,
                "command":"export TROGONAI_SHELL_LIFETIME_LEAK=denied; printf denied > \"$HOME/denied-cache.internal.trogonai.md\"; cd /; alias trogonai_lifetime_probe=':'",
            }),
        },
        Reply::Text("TROGONAI_CACHED_STATE_DENIED"),
        Reply::Tool {
            id: "cached-state-check",
            name: "shell",
            arguments: serde_json::json!({
                "action":"run", "yield_time_ms":1000,
                "command":"pwd -P; printf 'env:%s\\n' \"${TROGONAI_SHELL_LIFETIME_LEAK-unset}\"; if alias trogonai_lifetime_probe >/dev/null 2>&1; then printf 'alias:present\\n'; else printf 'alias:absent\\n'; fi",
            }),
        },
        Reply::Text("TROGONAI_CACHED_STATE_CHECKED"),
    ]);
    let profile = terminal_acceptance::Profile::new(TEST, Some(provider.url()), false);
    let counter = profile.home().join("captured-state-startup-runs");
    let denied_marker = profile.home().join("denied-cache.internal.trogonai.md");
    let startup =
        "export TROGONAI_SHELL_LIFETIME_LEAK=seed\nprintf 'startup\\n' >> \"$HOME/captured-state-startup-runs\"\n";
    for name in [".bash_profile", ".zshrc"] {
        std::fs::write(profile.home().join(name), startup).expect("isolated USER startup file");
    }
    assert!(!counter.exists());
    assert!(!denied_marker.exists());
    let workspace = profile.home().join("workspace").canonicalize().unwrap();
    provider.retain_requests(&profile);
    let workflow_deadline = Instant::now() + WORKFLOW_TIMEOUT;
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    let tui = ApprovalOwnedProcess::capture(terminal.pid);
    terminal.submit("Offer the first default USER captured command for approval.");
    wait_for_native_workflow_output(
        &terminal,
        &tui,
        workflow_deadline,
        "Would you like to run the following command?",
    );
    assert_eq!(provider.request_count(), 1);
    write_master(&terminal.master, b"1");
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_CACHED_STATE_SET");
    let first = approval_shell_result(&provider, 1, "cached-state-set");
    assert!(first.get("session_id").is_none(), "{first}");
    assert!(first.get("backend").is_none(), "{first}");
    assert!(first.get("persistence").is_none(), "{first}");
    assert_eq!(first["state"], "completed");
    assert_eq!(first["exit_code"], 0);
    assert_eq!(first["output_delta"], "/\nenv:changed\nalias:present\n");
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "startup\n");
    terminal.submit("Offer the intervening command, then reject its pending approval with Ctrl-C.");
    wait_for_native_workflow_output(
        &terminal,
        &tui,
        workflow_deadline,
        "Would you like to run the following command?",
    );
    assert_eq!(provider.request_count(), 3);
    assert!(!denied_marker.exists());
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "startup\n");
    send_ctrl_c(&terminal.master);
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_CACHED_STATE_DENIED");
    assert_approval_ctrl_c_denied(&provider, 3, "cached-state-denied");
    assert_eq!(provider.request_count(), 4);
    assert!(!denied_marker.exists());
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "startup\n");
    terminal.submit("Offer a separate approved command against the cached USER baseline.");
    wait_for_native_workflow_output(
        &terminal,
        &tui,
        workflow_deadline,
        "Would you like to run the following command?",
    );
    assert_eq!(provider.request_count(), 5);
    assert!(!denied_marker.exists());
    write_master(&terminal.master, b"1");
    wait_for_native_workflow_output(&terminal, &tui, workflow_deadline, "TROGONAI_CACHED_STATE_CHECKED");
    let second = approval_shell_result(&provider, 5, "cached-state-check");
    assert!(second.get("session_id").is_none(), "{second}");
    assert!(second.get("backend").is_none(), "{second}");
    assert!(second.get("persistence").is_none(), "{second}");
    assert_eq!(second["state"], "completed");
    assert_eq!(second["exit_code"], 0);
    assert_eq!(
        second["output_delta"],
        format!("{}\nenv:seed\nalias:absent\n", workspace.display())
    );
    assert_eq!(provider.request_count(), 6);
    terminal.finish();
    assert!(!denied_marker.exists());
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "startup\n");
    terminal_acceptance::persist_requests(&profile, &provider);
}

fn ask_shell_approval_prompt(
    master: &OwnedFd,
    shepherd: &Shepherd,
    provider: &terminal_acceptance::Provider,
    request_count: usize,
) {
    let output = read_master_until(master, CHILD_TIMEOUT, |bytes| contains(bytes, b"Approve? [y/N]"));
    assert!(
        contains(&output, b"Approve? [y/N]"),
        "the real ask readline approval is pending for request {request_count} (actual {}): output={} stderr={}",
        provider.request_count(),
        String::from_utf8_lossy(&output),
        shepherd.stderr_buffer.lock().expect("stderr")
    );
    assert_eq!(provider.request_count(), request_count);
}

fn ask_shell_approval_prompt_until(
    master: &OwnedFd,
    shepherd: &Shepherd,
    provider: &terminal_acceptance::Provider,
    request_count: usize,
    ask: &ApprovalOwnedProcess,
    deadline: Instant,
) {
    let mut output = Vec::new();
    while !contains(&output, b"Approve? [y/N]") {
        assert!(
            Instant::now() < deadline,
            "the ask approval must arrive within its scenario watchdog for request {request_count}: output={} stderr={}",
            String::from_utf8_lossy(&output),
            shepherd.stderr_buffer.lock().expect("stderr"),
        );
        ask.assert_running();
        output.extend(read_master_for(master, Duration::from_millis(20)));
    }
    assert_eq!(provider.request_count(), request_count);
}

fn assert_saved_ask_cancelled(profile: &terminal_acceptance::Profile) {
    assert!(
        profile.saved_turns().iter().any(|turn| matches!(
            turn,
            trogonai_harness_types::HistoryTurn::Interrupted(turn)
                if turn.terminal_reason == trogonai_harness_types::InterruptedTerminalReason::Cancelled
        )),
        "the real SIGINT must retain an interrupted, cancelled saved turn"
    );
}

fn ask_tty_seed_arguments(session: &str) -> serde_json::Value {
    const SEED: &str = concat!(
        r#"mkdir -p approval-state; cd approval-state; export TROGONAI_APPROVAL_STATE=seed; alias trogonai_approval_probe='printf alias:seed'; printf seed > sentinel.internal.trogonai.md; printf 'TROGONAI_ASK_SEEDED\n'"#,
        "\n"
    );
    serde_json::json!({"action":"interact", "session_id":session, "chars":SEED, "yield_time_ms":1000})
}

static ASK_SEED_REPLY_ENTERED: AtomicBool = AtomicBool::new(false);
static ASK_SEED_REPLY_RELEASED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
enum AskSeedReply {
    Immediate,
    GatedDelay,
}

struct AskSeedReplyRelease;

impl Drop for AskSeedReplyRelease {
    fn drop(&mut self) {
        ASK_SEED_REPLY_RELEASED.store(true, Ordering::SeqCst);
    }
}

fn delayed_ask_tty_seed_arguments(session: &str) -> serde_json::Value {
    ASK_SEED_REPLY_ENTERED.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(45);
    while !ASK_SEED_REPLY_RELEASED.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the test must release the actual seed reply");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_secs(6));
    ask_tty_seed_arguments(session)
}

fn persistent_shell_approval_ask_tty_matrix(test: &str, interrupt: bool, seed_reply: AskSeedReply) {
    let seed_arguments_for: fn(&str) -> serde_json::Value = match seed_reply {
        AskSeedReply::Immediate => ask_tty_seed_arguments,
        AskSeedReply::GatedDelay => {
            ASK_SEED_REPLY_ENTERED.store(false, Ordering::SeqCst);
            ASK_SEED_REPLY_RELEASED.store(false, Ordering::SeqCst);
            delayed_ask_tty_seed_arguments
        }
    };
    const READER: &str = r#"stty -echo; if [ -n "${BASH_VERSION-}" ]; then shopt -s expand_aliases; fi; printf '%s\n' "$$" > approval-shell.pid; printf 'TROGONAI_ASK_READER_READY\n'; while IFS= read -r line; do eval "$line"; done"#;
    const MUTATE: &str = concat!(
        r#"export TROGONAI_APPROVAL_STATE=changed; unalias trogonai_approval_probe; printf changed > sentinel.internal.trogonai.md; printf denied > ../denied-input.internal.trogonai.md; cd /; printf 'TROGONAI_ASK_UNAUTHORIZED\n'"#,
        "\n"
    );
    const INSPECT: &str = concat!(
        r#"pwd -P; printf 'env:%s\n' "$TROGONAI_APPROVAL_STATE"; eval trogonai_approval_probe; printf '\n'; printf 'sentinel:'; cat sentinel.internal.trogonai.md; printf '\n'; printf 'pid:%s\n' "$$""#,
        "\n"
    );
    let mut replies = vec![
        Reply::Tool {
            id: "ask-state-run",
            name: "shell_session",
            arguments: serde_json::json!({
                "action":"run", "profile":"clean", "tty":true, "command":READER, "yield_time_ms":1000,
            }),
        },
        Reply::ToolFromResult {
            id: "ask-state-seed",
            name: "shell_session",
            source_call_id: "ask-state-run",
            arguments_for: seed_arguments_for,
        },
        Reply::ToolFromResult {
            id: "ask-state-denied",
            name: "shell_session",
            source_call_id: "ask-state-run",
            arguments_for: |session| serde_json::json!({"action":"interact", "session_id":session, "chars":MUTATE, "yield_time_ms":1000}),
        },
    ];
    if !interrupt {
        replies.extend([
            Reply::ToolFromResult { id:"ask-state-inspect", name:"shell_session", source_call_id:"ask-state-run",
                arguments_for: |session| serde_json::json!({"action":"interact", "session_id":session, "chars":INSPECT, "yield_time_ms":1000}) },
            Reply::ToolFromResult { id:"ask-state-stop", name:"shell", source_call_id:"ask-state-run",
                arguments_for: |session| serde_json::json!({"action":"stop", "session_id":session}) },
            Reply::Text("TROGONAI_ASK_PERSISTENT_DONE"),
        ]);
    }
    let provider = terminal_acceptance::Provider::new(replies);
    let _seed_reply_release = if matches!(seed_reply, AskSeedReply::GatedDelay) {
        Some(AskSeedReplyRelease)
    } else {
        None
    };
    let profile = terminal_acceptance::Profile::new(test, Some(provider.url()), false);
    provider.retain_requests(&profile);
    let workflow_deadline = Instant::now() + WORKFLOW_TIMEOUT;
    let (master, mut shepherd) =
        start_terminal_ask_with_environment(test, &profile, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "500")]);
    let ask_pid = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, CHILD_TIMEOUT)
        .expect("actual ask pid")
        .parse()
        .expect("native pid");
    let ask = ApprovalOwnedProcess::capture(ask_pid);
    let workspace = profile.home().join("workspace");
    let sentinel = workspace.join("approval-state/sentinel.internal.trogonai.md");
    let denied_marker = workspace.join("denied-input.internal.trogonai.md");
    ask_shell_approval_prompt_until(&master, &shepherd, &provider, 1, &ask, workflow_deadline);
    assert!(!workspace.join("approval-shell.pid").exists());
    write_master(&master, b"y\r");
    if matches!(seed_reply, AskSeedReply::GatedDelay) {
        while !ASK_SEED_REPLY_ENTERED.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < workflow_deadline,
                "the actual second reply must enter its gate"
            );
            ask.assert_running();
            let _ = read_master_for(&master, Duration::from_millis(20));
        }
        assert_eq!(provider.request_count(), 2);
        let source = approval_shell_result(&provider, 1, "ask-state-run");
        assert_eq!(source["backend"], "tty");
        assert_eq!(source["state"], "running");
        let source_session = source["session_id"].as_str().expect("actual first terminal session");
        let _ = approval_terminal_record(&profile, source_session);
        assert!(!sentinel.exists());
        assert!(!denied_marker.exists());
        std::fs::write(
            profile.home().join("seed-reply-phase.internal.trogonai.md"),
            serde_json::to_vec(&serde_json::json!({"phase":"actual_second_reply_entered_before_release","provider_requests":2,"actual_terminal_record_verified":true})).unwrap(),
        ).unwrap();
        ASK_SEED_REPLY_RELEASED.store(true, Ordering::SeqCst);
        eprintln!(
            "ask seed reply phase: initial approval answered, actual session verified, second reply entered and released before approval predicate"
        );
    }
    ask_shell_approval_prompt_until(&master, &shepherd, &provider, 2, &ask, workflow_deadline);
    let started = approval_shell_result(&provider, 1, "ask-state-run");
    assert_eq!(started["backend"], "tty");
    assert_eq!(started["state"], "running");
    let session = started["session_id"]
        .as_str()
        .expect("actual running session")
        .to_owned();
    let shell = ApprovalOwnedProcess::capture(wait_for_owned_pid(&workspace.join("approval-shell.pid")));
    let host = ApprovalOwnedProcess::capture(terminal_host_pid(profile.home()));
    shell.assert_running();
    assert!(!sentinel.exists());
    write_master(&master, b"y\r");
    ask_shell_approval_prompt_until(&master, &shepherd, &provider, 3, &ask, workflow_deadline);
    let seeded = approval_shell_result(&provider, 2, "ask-state-seed");
    assert_eq!(seeded["session_id"], session);
    assert_eq!(seeded["state"], "running");
    assert_eq!(
        seeded["accepted_bytes"],
        ask_tty_seed_arguments(&session)["chars"].as_str().unwrap().len()
    );
    assert!(
        seeded["output_delta"]
            .as_str()
            .expect("real seed output")
            .contains("TROGONAI_ASK_SEEDED")
    );
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"seed");
    assert!(!denied_marker.exists());
    let before = approval_terminal_record(&profile, &session);
    assert_eq!(before.attention.write_lease(), WriteLease::None);
    shell.assert_running();
    ask.assert_running();

    if interrupt {
        rustix::process::kill_process(
            rustix::process::Pid::from_raw(i32::try_from(ask_pid).expect("native pid fits"))
                .expect("actual positive ask pid"),
            rustix::process::Signal::INT,
        )
        .expect("deliver real SIGINT to the exact currently matched ask process");
        let cancellation_deadline = Instant::now() + Duration::from_secs(5);
        let mut cancellation_output = Vec::new();
        let mut capture_output = || {
            let mut chunk = [0_u8; 4096];
            for _ in 0..16 {
                match rustix::io::read(&master, &mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let retained = count.min(65536 - cancellation_output.len());
                        cancellation_output.extend_from_slice(&chunk[..retained]);
                    }
                }
            }
        };
        let exit = loop {
            capture_output();
            if let Some(status) = shepherd.child.try_wait().expect("owned shepherd remains waitable") {
                capture_output();
                break Some(status);
            }
            if Instant::now() >= cancellation_deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        {
            let processes = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
                trogonai_harness_host::Tracer::disabled(),
            );
            let ask_state = processes.match_token(&ask.pid, &ask.token);
            let shell_state = processes.match_token(&shell.pid, &shell.token);
            let host_state = processes.match_token(&host.pid, &host.token);
            let durable = profile
                .home()
                .join(".trogonai-agent/sessions")
                .join(before.owner_session_id.as_str());
            let read_evidence = |path: PathBuf| match std::fs::read(path) {
                Ok(bytes) => serde_json::json!({"contents":String::from_utf8_lossy(&bytes)}),
                Err(error) => serde_json::json!({"read_error":error.to_string()}),
            };
            let terminal_output = String::from_utf8_lossy(&cancellation_output);
            let shepherd_stderr = shepherd
                .stderr_buffer
                .lock()
                .map(|text| text.chars().take(65536).collect::<String>())
                .unwrap_or_else(|_| "shepherd stderr lock poisoned".to_owned());
            let terminal_tail = terminal_output
                .chars()
                .rev()
                .take(2000)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>();
            let evidence = serde_json::json!({
                "exit_debug":format!("{exit:?}"),
                "terminal_output":terminal_output,
                "terminal_output_at_capture_limit":cancellation_output.len() == 65536,
                "shepherd_stderr":shepherd_stderr,
                "ask_token":format!("{ask_state:?}"),
                "shell_token":format!("{shell_state:?}"),
                "host_token":format!("{host_state:?}"),
                "provider_request_count":provider.request_count(),
                "denied_marker_exists":denied_marker.exists(),
                "sentinel":read_evidence(sentinel.clone()),
                "events":read_evidence(durable.join("events.jsonl")),
                "checkpoint":read_evidence(durable.join("checkpoint.json")),
                "session":read_evidence(durable.join("session.json")),
                "terminal_record":read_evidence(durable.join(format!("terminal/state/record-{session}.json"))),
            });
            let receipt = profile.home().join("sigint-deadline.internal.trogonai.md");
            let written = serde_json::to_vec_pretty(&evidence)
                .map_err(std::io::Error::other)
                .and_then(|bytes| std::fs::write(&receipt, bytes));
            eprintln!(
                "ask pending SIGINT before cleanup: exit={exit:?} ask={ask_state:?} shell={shell_state:?} host={host_state:?} requests={} denied_marker={} sentinel={:?} receipt={} write={written:?}",
                provider.request_count(),
                denied_marker.exists(),
                std::fs::read(&sentinel),
                receipt.display()
            );
            eprintln!(
                "ask SIGINT terminal tail={terminal_tail:?} shepherd_stderr={:?}",
                shepherd_stderr.chars().take(2000).collect::<String>()
            );
        }
        if exit.is_none() {
            shepherd.force_kill();
        }
        assert_eq!(
            exit.and_then(|status| status.code()),
            Some(201),
            "the existing shepherd reports a signal-ended native ask as201"
        );
        assert_eq!(
            provider.request_count(),
            3,
            "cancellation must not deny and continue or retry"
        );
        ask.assert_gone();
        shell.assert_gone();
        host.assert_gone();
        assert_saved_ask_cancelled(&profile);
        assert_cancelled_ask_cannot_continue_recovery(
            &profile,
            &provider,
            &ask,
            &shell,
            &host,
            &sentinel,
            &denied_marker,
        );
        assert!(!denied_marker.exists());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"seed");
        assert_eq!(
            approval_terminal_record(&profile, &session).output_cursor,
            before.output_cursor
        );
    } else {
        write_master(&master, b"N\r");
        ask_shell_approval_prompt_until(&master, &shepherd, &provider, 4, &ask, workflow_deadline);
        assert_approval_ctrl_c_denied(&provider, 3, "ask-state-denied");
        assert!(!denied_marker.exists());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"seed");
        let denied = approval_terminal_record(&profile, &session);
        assert_eq!(denied.output_cursor, before.output_cursor);
        assert_eq!(denied.attention.write_lease(), WriteLease::None);
        shell.assert_running();
        write_master(&master, b"y\r");
        ask_shell_approval_prompt_until(&master, &shepherd, &provider, 5, &ask, workflow_deadline);
        let inspected = approval_shell_result(&provider, 4, "ask-state-inspect");
        assert_eq!(inspected["session_id"], session);
        assert_eq!(inspected["state"], "running");
        assert_eq!(inspected["accepted_bytes"], INSPECT.len());
        assert_eq!(
            inspected["output_delta"]
                .as_str()
                .expect("actual retained state")
                .replace("\r\n", "\n"),
            format!(
                "{}\nenv:seed\nalias:seed\nsentinel:seed\npid:{}\n",
                workspace.join("approval-state").display(),
                shell.pid
            )
        );
        shell.assert_running();
        write_master(&master, b"y\r");
        let output = read_master_until(&master, CHILD_TIMEOUT, |bytes| {
            contains(bytes, b"TROGONAI_ASK_PERSISTENT_DONE")
        });
        assert!(contains(&output, b"TROGONAI_ASK_PERSISTENT_DONE"));
        let exit = shepherd.wait_for_exit_while_draining(&master, CHILD_TIMEOUT);
        if exit.is_none() {
            shepherd.force_kill();
        }
        assert!(exit.is_some_and(|status| status.success()), "actual ask exit={exit:?}");
        assert_eq!(
            approval_shell_result(&provider, 5, "ask-state-stop")["state"],
            "stopped"
        );
        assert_eq!(provider.request_count(), 6);
        shell.assert_gone();
        ask.assert_gone();
        host.assert_gone();
        assert!(!denied_marker.exists());
    }
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn persistent_shell_approval_ask_denial_preserves_live_tty_state() {
    const TEST: &str = "persistent_shell_approval_ask_denial_preserves_live_tty_state";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    persistent_shell_approval_ask_tty_matrix(TEST, false, AskSeedReply::Immediate);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn persistent_shell_approval_ask_waits_for_a_delayed_seed_reply() {
    const TEST: &str = "persistent_shell_approval_ask_waits_for_a_delayed_seed_reply";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    persistent_shell_approval_ask_tty_matrix(TEST, false, AskSeedReply::GatedDelay);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn persistent_shell_approval_ask_pending_sigint_ends_owned_jobs() {
    const TEST: &str = "persistent_shell_approval_ask_pending_sigint_ends_owned_jobs";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    persistent_shell_approval_ask_tty_matrix(TEST, true, AskSeedReply::Immediate);
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
fn persistent_shell_approval_ask_denial_preserves_default_user_startup_cache() {
    const TEST: &str = "persistent_shell_approval_ask_denial_preserves_default_user_startup_cache";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Tool {
            id: "ask-cache-set",
            name: "shell",
            arguments: serde_json::json!({
                "action":"run", "yield_time_ms":1000,
                "command":"cd /; export TROGONAI_SHELL_LIFETIME_LEAK=changed; alias trogonai_lifetime_probe=':'; pwd -P; printf 'env:%s\\n' \"$TROGONAI_SHELL_LIFETIME_LEAK\"; alias trogonai_lifetime_probe >/dev/null 2>&1 && printf 'alias:present\\n'",
            }),
        },
        Reply::Tool {
            id: "ask-cache-denied",
            name: "shell",
            arguments: serde_json::json!({
                "action":"run", "yield_time_ms":1000,
                "command":"export TROGONAI_SHELL_LIFETIME_LEAK=denied; printf denied > \"$HOME/denied-cache.internal.trogonai.md\"; cd /; alias trogonai_lifetime_probe=':'",
            }),
        },
        Reply::Tool {
            id: "ask-cache-check",
            name: "shell",
            arguments: serde_json::json!({
                "action":"run", "yield_time_ms":1000,
                "command":"pwd -P; printf 'env:%s\\n' \"${TROGONAI_SHELL_LIFETIME_LEAK-unset}\"; if alias trogonai_lifetime_probe >/dev/null 2>&1; then printf 'alias:present\\n'; else printf 'alias:absent\\n'; fi",
            }),
        },
        Reply::Text("TROGONAI_ASK_CACHE_CHECKED"),
    ]);
    let profile = terminal_acceptance::Profile::new(TEST, Some(provider.url()), false);
    let counter = profile.home().join("captured-state-startup-runs");
    let marker = profile.home().join("denied-cache.internal.trogonai.md");
    let startup =
        "export TROGONAI_SHELL_LIFETIME_LEAK=seed\nprintf 'startup\\n' >> \"$HOME/captured-state-startup-runs\"\n";
    for name in [".bash_profile", ".zshrc"] {
        std::fs::write(profile.home().join(name), startup).unwrap();
    }
    assert!(!counter.exists());
    assert!(!marker.exists());
    provider.retain_requests(&profile);
    let (master, mut shepherd) = start_terminal_ask(TEST, &profile);
    ask_shell_approval_prompt(&master, &shepherd, &provider, 1);
    write_master(&master, b"y\r");
    ask_shell_approval_prompt(&master, &shepherd, &provider, 2);
    let first = approval_shell_result(&provider, 1, "ask-cache-set");
    assert!(first.get("session_id").is_none(), "{first}");
    assert!(first.get("backend").is_none(), "{first}");
    assert!(first.get("persistence").is_none(), "{first}");
    assert_eq!(first["state"], "completed");
    assert_eq!(first["exit_code"], 0);
    assert_eq!(first["output_delta"], "/\nenv:changed\nalias:present\n");
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "startup\n");
    assert!(!marker.exists());
    write_master(&master, b"N\r");
    ask_shell_approval_prompt(&master, &shepherd, &provider, 3);
    assert_approval_ctrl_c_denied(&provider, 2, "ask-cache-denied");
    assert!(!marker.exists());
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "startup\n");
    write_master(&master, b"y\r");
    let output = read_master_until(&master, CHILD_TIMEOUT, |bytes| {
        contains(bytes, b"TROGONAI_ASK_CACHE_CHECKED")
    });
    assert!(contains(&output, b"TROGONAI_ASK_CACHE_CHECKED"));
    let exit = shepherd.wait_for_exit_while_draining(&master, CHILD_TIMEOUT);
    if exit.is_none() {
        shepherd.force_kill();
    }
    assert!(
        exit.is_some_and(|status| status.success()),
        "actual saved ask exit={exit:?}"
    );
    let second = approval_shell_result(&provider, 3, "ask-cache-check");
    assert!(second.get("session_id").is_none(), "{second}");
    assert!(second.get("backend").is_none(), "{second}");
    assert!(second.get("persistence").is_none(), "{second}");
    assert_eq!(second["state"], "completed");
    assert_eq!(second["exit_code"], 0);
    assert_eq!(
        second["output_delta"],
        format!(
            "{}\nenv:seed\nalias:absent\n",
            profile.home().join("workspace").display()
        )
    );
    assert_eq!(provider.request_count(), 4);
    assert!(!marker.exists());
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "startup\n");
    assert!(profile.has_committed_turn());
    terminal_acceptance::persist_requests(&profile, &provider);
}

fn assert_cancelled_ask_cannot_continue_recovery(
    profile: &terminal_acceptance::Profile,
    provider: &terminal_acceptance::Provider,
    ask: &ApprovalOwnedProcess,
    shell: &ApprovalOwnedProcess,
    host: &ApprovalOwnedProcess,
    sentinel: &Path,
    denied_marker: &Path,
) {
    let id = profile.only_session_id();
    let log = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(&id)
        .join("events.jsonl");
    let reduce_saved = || {
        let store = trogonai_harness_host::private_state::PrivateStore::new(
            trogonai_harness_host_native::private_state::open_private_dir(log.parent().expect("session directory"))
                .expect("the actual private session directory"),
        );
        let expected_id = trogonai_harness_types::SessionId::new(id.clone()).expect("actual session id");
        if let Some(state) = block_on(
            trogonai_harness_session::conversation_storage::load_conversation_state_if_present(&store, &expected_id),
        )
        .expect("the production loader accepts canonical metadata, events and sidecars")
        {
            return state;
        }
        let reduction = trogonai_harness_session::event_log::reduce_jsonl(
            &std::fs::read_to_string(&log).expect("the actual saved event log"),
            None,
        )
        .expect("the production legacy reducer accepts the saved state");
        assert!(
            reduction.truncate_from.is_none(),
            "the cancellation left no incomplete replacement"
        );
        reduction.state
    };
    let before = reduce_saved();
    assert!(
        before.recovery_checkpoint.is_none(),
        "a person-cancelled turn must not remain recoverable"
    );
    assert_eq!(provider.request_count(), 3);
    ask.assert_gone();
    shell.assert_gone();
    host.assert_gone();
    assert!(!denied_marker.exists());
    assert_eq!(std::fs::read(sentinel).unwrap(), b"seed");

    let mut child = trogonai_command(profile, &["ask", "--json", "--resume-id", &id, "--continue-recovery"])
        .spawn()
        .expect("a fresh actual ask opens the cancelled saved session");
    let stdout = AskPipeCapture::start(child.stdout.take().expect("cold ask stdout"));
    let stderr = AskPipeCapture::start(child.stderr.take().expect("cold ask stderr"));
    let status = wait_for_child(&mut child, Duration::from_secs(5));
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let output = stdout.finish();
    let diagnostics = stderr.finish();
    let _ = std::fs::write(
        profile.home().join("cold-recovery-stdout.internal.trogonai.md"),
        &output,
    );
    let _ = std::fs::write(
        profile.home().join("cold-recovery-stderr.internal.trogonai.md"),
        &diagnostics,
    );
    assert_eq!(
        status.and_then(|status| status.code()),
        Some(1),
        "cold recovery must refuse: stdout={} stderr={}",
        String::from_utf8_lossy(&output),
        String::from_utf8_lossy(&diagnostics)
    );
    let refused: serde_json::Value =
        serde_json::from_slice(&output).expect("the actual --json error result is readable");
    assert_eq!(refused["error"], "NoPendingRecovery");
    assert_eq!(refused["exit_code"], 1);
    assert_eq!(
        provider.request_count(),
        3,
        "cold recovery must not retry any model call"
    );
    assert!(!denied_marker.exists(), "cold recovery must not retry pending input");
    assert_eq!(std::fs::read(sentinel).unwrap(), b"seed");
    ask.assert_gone();
    shell.assert_gone();
    host.assert_gone();
    let after = reduce_saved();
    assert!(after.recovery_checkpoint.is_none());
    let cancelled = |state: &trogonai_harness_session::DurableSessionState| {
        let trogonai_harness_types::HistoryTurn::Interrupted(turn) =
            state.history.turns().last().expect("the durable cancelled turn")
        else {
            panic!("cold recovery must retain the interrupted turn");
        };
        assert_eq!(
            turn.terminal_reason,
            trogonai_harness_types::InterruptedTerminalReason::Cancelled
        );
        let call = turn.tool_call.as_ref().expect("the pending approval call identity");
        assert_eq!(call.id.as_str(), "ask-state-denied");
        assert_eq!(call.name.as_str(), "shell_session");
    };
    cancelled(&before);
    cancelled(&after);
    let trogonai_harness_types::HistoryTurn::Interrupted(before_turn) = before.history.turns().last().unwrap() else {
        unreachable!()
    };
    let trogonai_harness_types::HistoryTurn::Interrupted(after_turn) = after.history.turns().last().unwrap() else {
        unreachable!()
    };
    assert_eq!(after_turn.user, before_turn.user);
    assert_eq!(after_turn.tool_call, before_turn.tool_call);
    let result_ids = |execution: &trogonai_harness_types::ExecutionMemory| {
        execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .map(|result| (result.call.clone(), result.tool_name.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(result_ids(&after_turn.execution), result_ids(&before_turn.execution));
    if after.history != before.history {
        let projection_dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
            trogonai_harness_host::private_state::Mode::PRIVATE_DIR,
        );
        let projection_store = trogonai_harness_host::private_state::PrivateStore::new(projection_dir.clone());
        let mut capability = block_on(trogonai_harness_session::child_store::SessionChildCapability::init(
            projection_dir.clone(),
            log.parent().unwrap().to_string_lossy(),
            trogonai_harness_session::child_store::Mode::Writable,
        ))
        .expect("the isolated canonical projection owns its artifacts");
        let mut projection_state = before.clone();
        trogonai_harness_session::execution_externalization::discard_empty_legacy_file_evidence(
            projection_state.history.turns_mut(),
        );
        trogonai_harness_session::execution_externalization::project_conversation_snapshot_locators(
            projection_state.history.turns_mut(),
        );
        block_on(
            trogonai_harness_session::execution_externalization::externalize_conversation_results(
                &mut projection_state,
                &mut capability,
                // The event log keeps every result whole.
                false,
            ),
        )
        .expect("the actual legacy import preparation files all projected results");
        let mut events = Vec::new();
        for turn in projection_state.history.turns() {
            trogonai_harness_session::conversation_event::append_history_turn_conversation_events(&mut events, turn)
                .expect("the supported canonical history projection");
        }
        let mut projected_log = String::new();
        for (index, event) in events.into_iter().enumerate() {
            projected_log.push_str(
                &trogonai_harness_session::conversation_event::encode_conversation_frame(
                    &trogonai_harness_session::conversation_event::ConversationEnvelope {
                        compatibility_usage_totals: None,
                        schema_version: trogonai_harness_session::conversation_frame::CONVERSATION_SCHEMA_VERSION,
                        seq: u64::try_from(index).expect("bounded frame index") + 1,
                        timestamp_ms: 0,
                        event,
                    },
                )
                .expect("canonical projected frame"),
            );
        }
        let metadata = trogonai_harness_session::session_metadata::encode_session_metadata(
            &trogonai_harness_session::conversation_storage::metadata_from_state(&projection_state, None),
        )
        .expect("the actual canonical metadata projection");
        projection_dir.put_file(
            trogonai_harness_session::log_markers::EVENTS_FILE,
            projected_log.into_bytes(),
            trogonai_harness_host::private_state::Mode::PRIVATE_FILE,
        );
        projection_dir.put_file(
            trogonai_harness_session::log_markers::MANIFEST_FILE,
            metadata.into_bytes(),
            trogonai_harness_host::private_state::Mode::PRIVATE_FILE,
        );
        let projected = block_on(
            trogonai_harness_session::conversation_storage::load_conversation_state_if_present(
                &projection_store,
                &projection_state.id,
            ),
        )
        .expect("the production canonical loader accepts its writer and artifacts")
        .expect("the projected canonical session is present");
        assert!(projected.recovery_checkpoint.is_none());
        assert_eq!(
            after.history, projected.history,
            "the fresh refusal must preserve history under supported canonical migration"
        );
    }
}

fn assert_tui_refuses_stale_mcp_definition(
    test: &str,
    label: &str,
    replies: Vec<terminal_acceptance::Reply>,
    fresh_variant: u64,
    fresh: serde_json::Value,
) {
    let reply_count = replies.len();
    let provider = terminal_acceptance::Provider::new(replies);
    let profile = stale_tool_scenarios::prepared_profile(label, &provider);
    let wire = profile.home().join("mutable-wire.internal.trogonai.md");
    let mcp = serde_json::json!({"mcp":{"wire":{"command":"/usr/bin/python3","args":["-I","-S",stale_tool_scenarios::fixture(),"stdio-mutable",wire],"required":true}}});
    std::fs::write(profile.home().join(".trogonai-agent/mcp.json"), mcp.to_string()).unwrap();
    let pty = AcceptancePty::start(test, &profile, &["tui"]);
    pty.submit("Use the wire echo tool.");
    let mut seen = pty.startup.clone();
    wait_for_provider_request(&pty, &provider, reply_count, |bytes| {
        seen.extend_from_slice(bytes);
    });
    pty.until_with_prefix("DONE", seen);
    let last = provider.request(reply_count - 1);
    let stale = tool_result(&last, "stale");
    assert!(
        stale.contains(stale_tool_scenarios::STALE_REJECTION),
        "the model must be told the definition is stale, got: {stale}"
    );
    assert!(
        !stale.contains("executed-variant"),
        "the stale call must not report an execution: {stale}"
    );
    let fresh_result = tool_result(&last, "fresh");
    assert!(
        fresh_result.contains(&format!("executed-variant-{fresh_variant}")),
        "a fresh call after re-selection must run, got: {fresh_result}"
    );
    assert_eq!(
        stale_tool_scenarios::executions(&wire),
        vec![(fresh_variant, fresh)],
        "only the call made after re-selection may reach the server"
    );
    pty.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn tui_does_not_run_a_reshaped_mcp_tool_under_its_old_advertisement() {
    const TEST: &str = "tui_does_not_run_a_reshaped_mcp_tool_under_its_old_advertisement";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    assert_tui_refuses_stale_mcp_definition(
        TEST,
        "tui-stale-reshape",
        stale_tool_scenarios::reshape_replies(),
        1,
        serde_json::json!({"label":"after"}),
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn tui_does_not_run_a_removed_mcp_tool_under_its_old_advertisement() {
    const TEST: &str = "tui_does_not_run_a_removed_mcp_tool_under_its_old_advertisement";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    assert_tui_refuses_stale_mcp_definition(
        TEST,
        "tui-stale-removed",
        stale_tool_scenarios::removal_replies(),
        0,
        serde_json::json!({}),
    );
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn tui_does_not_run_a_replaced_mcp_definition_under_its_old_advertisement() {
    const TEST: &str = "tui_does_not_run_a_replaced_mcp_definition_under_its_old_advertisement";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    assert_tui_refuses_stale_mcp_definition(
        TEST,
        "tui-stale-replaced",
        stale_tool_scenarios::replacement_replies(),
        3,
        serde_json::json!({}),
    );
}

fn info_panel_terminal(
    test: &str,
    profile: &terminal_acceptance::Profile,
) -> (AcceptancePty, prompt_vt::TerminalHistory) {
    let terminal = AcceptancePty::start_with_environment(
        test,
        profile,
        &["tui"],
        &[("TROGONAI_AGENT_RELEASE_PTY_ACCEPTANCE_SIZE", "[12,60]")],
    );
    let mut vt = prompt_vt::TerminalHistory::new(12, 60);
    vt.feed(&terminal.startup);
    (terminal, vt)
}

fn info_panel_screen(
    terminal: &AcceptancePty,
    vt: &mut prompt_vt::TerminalHistory,
    profile: &terminal_acceptance::Profile,
    label: &str,
    ready: impl Fn(&str) -> bool,
) -> String {
    wait_for_prompt_screen(terminal, vt, label, ready);
    let screen = vt.screen();
    std::fs::write(profile.home().join(format!("{label}.internal.trogonai.md")), &screen)
        .expect("the actual terminal cells are retained");
    vt.retain(profile.home());
    screen
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_info_panels_preserve_a_running_turn_and_composer_at_60_by_12() {
    const TEST: &str = "native_info_panels_preserve_a_running_turn_and_composer_at_60_by_12";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::HeldText("LIVE_PANEL_LAST_ROW"),
        Reply::Text("PANEL_CONTINUITY_OK"),
    ]);
    let profile = terminal_acceptance::Profile::new("live-info-panels", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let (terminal, mut vt) = info_panel_terminal(TEST, &profile);
    terminal.submit("Hold the synthetic panel turn.");
    info_panel_screen(&terminal, &mut vt, &profile, "held-reply", |screen| {
        screen.contains("LIVE_PANEL_LAST_ROW")
    });
    for command in ["/status", "/permissions"] {
        for (dismissal, draft) in [
            (b"\x1b".as_slice(), ""),
            (b"\r".as_slice(), ""),
            (b"panel-draft".as_slice(), "panel-draft"),
        ] {
            terminal.submit(command);
            let title = if command == "/status" { "Status" } else { "Permissions" };
            let screen = info_panel_screen(&terminal, &mut vt, &profile, &format!("{title}-open"), |screen| {
                screen.lines().any(|row| row.trim() == title)
            });
            assert!(
                screen.contains("LIVE_PANEL_LAST_ROW"),
                "the last transcript row must remain on the actual screen: {screen}"
            );
            if command == "/status" {
                assert!(screen.contains('▼'), "overflow must advertise scrolling: {screen}");
            }
            // The panel has one row here. The app paints every scroll position, even for
            // buffered presses, but one read can hold several of those frames, so the
            // rows come from the frames and not from the screen between reads.
            let mut all = screen;
            let scroll_start = vt.frames.len();
            write_master(&terminal.master, &b"\x1b[B".repeat(25));
            let bottom = info_panel_screen(&terminal, &mut vt, &profile, &format!("{title}-bottom"), |screen| {
                screen.contains("more above")
            });
            all.extend(vt.frames[scroll_start..].iter().map(|frame| frame.join("\n")));
            // That wait can return before the bottom frame has ended.
            all.push_str(&bottom);
            assert!(
                bottom.contains("LIVE_PANEL_LAST_ROW"),
                "scrolling must preserve the last transcript row: {bottom}"
            );
            if command == "/permissions" {
                for label in ["Mode", "Change mode", "Session grants"] {
                    assert!(all.contains(label), "missing {label}: {all}");
                }
                assert!(!all.contains("Saved rules"));
            }
            assert_eq!(
                provider.request_count(),
                1,
                "read-only panels never submit a model prompt"
            );
            assert!(
                !provider.stream_disconnected(),
                "the running turn must remain connected"
            );
            write_master(&terminal.master, dismissal);
            info_panel_screen(
                &terminal,
                &mut vt,
                &profile,
                &format!("{title}-dismissed-{}", dismissal[0]),
                |screen| {
                    !screen.contains("↑↓ scroll") && screen.lines().any(|row| row.contains('┃') && row.contains(draft))
                },
            );
            assert!(
                !vt.rows()
                    .iter()
                    .any(|row| row.contains("permissions:") || row.contains("status:")),
                "opening panels must not append transcript notices"
            );
            if !draft.is_empty() {
                write_master(&terminal.master, &vec![0x7f; draft.len()]);
                wait_for_prompt_screen(&terminal, &mut vt, "cleared draft", |screen| {
                    !screen.contains("panel-draft")
                });
            }
        }
    }
    provider.finish_held_request(1);
    info_panel_screen(&terminal, &mut vt, &profile, "completed-held-turn", |screen| {
        !screen.contains("Thinking") && profile.has_committed_turn()
    });
    terminal.submit("Verify composer continuity.");
    info_panel_screen(&terminal, &mut vt, &profile, "continuity-answer", |screen| {
        screen.contains("PANEL_CONTINUITY_OK")
    });
    assert_eq!(provider.request_count(), 2);
    assert_eq!(
        provider.request(1)["messages"].as_array().unwrap().last().unwrap()["content"],
        turn_guidance::guided("Verify composer continuity.")
    );
    terminal.finish();
}

fn open_session_status(
    terminal: &AcceptancePty,
    vt: &mut prompt_vt::TerminalHistory,
    profile: &terminal_acceptance::Profile,
    label: &str,
    saved: bool,
) -> String {
    terminal.submit("/status");
    let state = if saved { "(saved)" } else { "(not saved yet)" };
    wait_for_prompt_screen(terminal, vt, "status opened", |screen| {
        screen.lines().any(|row| row.trim() == "Status")
    });
    write_master(&terminal.master, b"\x1b[B");
    let screen = info_panel_screen(terminal, vt, profile, label, |screen| {
        screen.contains("Session") && screen.contains(state)
    });
    let session = screen
        .lines()
        .find_map(|row| row.trim().strip_prefix("Session"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    write_master(&terminal.master, b"\x1b");
    wait_for_prompt_screen(terminal, vt, "status dismissed", |screen| !screen.contains("↑↓ scroll"));
    session
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_info_status_refreshes_session_identity_after_new_and_first_prompt_fork() {
    const TEST: &str = "native_info_status_refreshes_session_identity_after_new_and_first_prompt_fork";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        Reply::Text("SESSION_SEED_REPLY"),
        Reply::Text("NEW_SESSION_REPLY"),
    ]);
    let profile = terminal_acceptance::Profile::new("info-session-identity", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let (terminal, mut vt) = info_panel_terminal(TEST, &profile);
    let initial = open_session_status(&terminal, &mut vt, &profile, "initial-unsaved", false);
    terminal.submit("Synthetic source prompt");
    info_panel_screen(&terminal, &mut vt, &profile, "source-reply", |screen| {
        screen.contains("SESSION_SEED_REPLY") && profile.has_committed_turn()
    });
    assert_eq!(
        open_session_status(&terminal, &mut vt, &profile, "source-saved", true),
        initial
    );
    assert_eq!(profile.only_session_id(), initial);
    let source = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(&initial)
        .join("events.jsonl");
    let before = std::fs::read(&source).unwrap();
    terminal.submit("/fork");
    info_panel_screen(&terminal, &mut vt, &profile, "fork-picker", |screen| {
        screen.contains("Fork from a prompt")
    });
    write_master(&terminal.master, b"\r");
    info_panel_screen(&terminal, &mut vt, &profile, "fork-draft", |screen| {
        screen
            .lines()
            .any(|row| row.contains('┃') && row.contains("Synthetic source prompt"))
    });
    write_master(&terminal.master, &[0x7f; "Synthetic source prompt".len()]);
    wait_for_prompt_screen(&terminal, &mut vt, "cleared fork draft", |screen| {
        !screen
            .lines()
            .any(|row| row.contains('┃') && row.contains("Synthetic source prompt"))
    });
    let fork = open_session_status(&terminal, &mut vt, &profile, "first-prompt-fork-saved", true);
    assert_ne!(fork, initial);
    assert!(
        profile
            .home()
            .join(".trogonai-agent/sessions")
            .join(&fork)
            .join("session.json")
            .is_file()
    );
    assert_eq!(std::fs::read(source).unwrap(), before);
    terminal.submit("/new");
    drain_prompt_terminal(&terminal, &mut vt);
    let fresh = open_session_status(&terminal, &mut vt, &profile, "new-unsaved", false);
    assert_ne!(fresh, initial);
    assert_ne!(fresh, fork);
    terminal.submit("Synthetic new prompt");
    info_panel_screen(&terminal, &mut vt, &profile, "new-reply", |screen| {
        screen.contains("NEW_SESSION_REPLY")
    });
    assert_eq!(
        open_session_status(&terminal, &mut vt, &profile, "new-saved", true),
        fresh
    );
    assert_eq!(provider.request_count(), 2);
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_info_permissions_arguments_still_change_the_live_mode() {
    const TEST: &str = "native_info_permissions_arguments_still_change_the_live_mode";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(Vec::new());
    let profile = terminal_acceptance::Profile::new("info-permission-modes", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let (terminal, mut vt) = info_panel_terminal(TEST, &profile);
    for (argument, mode) in [
        ("auto", "auto"),
        ("full-access", "full access"),
        ("ask", "ask"),
        ("full-access", "full access"),
        ("reset", "ask"),
    ] {
        terminal.submit(&format!("/permissions {argument}"));
        wait_for_prompt_screen(&terminal, &mut vt, "mode changed", |screen| {
            screen.contains(&format!("{mode} ·"))
        });
        terminal.submit("/permissions");
        wait_for_prompt_screen(&terminal, &mut vt, "permissions opened", |screen| {
            screen.lines().any(|row| row.trim() == "Permissions")
        });
        write_master(&terminal.master, b"\x1b[B");
        info_panel_screen(&terminal, &mut vt, &profile, &format!("mode-{argument}"), |screen| {
            screen
                .lines()
                .any(|row| row.trim().starts_with("Mode") && row.contains(mode))
        });
        write_master(&terminal.master, b"\x1b");
        wait_for_prompt_screen(&terminal, &mut vt, "permissions dismissed", |screen| {
            !screen.contains("↑↓ scroll")
        });
    }
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_tui_general_discovery_explains_unavailable_servers_without_hiding_tools() {
    const TEST: &str = "native_tui_general_discovery_explains_unavailable_servers_without_hiding_tools";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = terminal_acceptance::Provider::new(vec![
        terminal_acceptance::Reply::Tool {
            id: "guidance-search",
            name: "capability_search",
            arguments: serde_json::json!({"query":"wire"}),
        },
        terminal_acceptance::Reply::Text("TROGONAI_DISCOVERY_GUIDANCE_DONE"),
    ]);
    let profile = terminal_acceptance::Profile::new("discovery-guidance", Some(provider.url()), false);
    configure_mcp_question_fixture(&profile, "form");
    let path = profile.home().join(".trogonai-agent/mcp.json");
    let mut config: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config["mcp"]["unavailable"] = serde_json::json!({"type":"http","url":"http://127.0.0.1:1/mcp","bearer_token_env":"PTY_UNAVAILABLE_MCP_TOKEN"});
    std::fs::write(path, config.to_string()).unwrap();
    let terminal = AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("Find the controlled MCP capabilities.");
    let output = terminal.until("TROGONAI_DISCOVERY_GUIDANCE_DONE");
    let result = tool_result(&provider.request(1), "guidance-search");
    assert!(result.contains("mcp_wire_ask_form"), "{result}");
    assert!(result.contains("PTY_UNAVAILABLE_MCP_TOKEN"), "{result}");
    assert!(
        contains(&output, b"Set PTY_UNAVAILABLE_MCP_TOKEN"),
        "{}",
        String::from_utf8_lossy(&output)
    );
    assert_eq!(provider.request_count(), 2);
    terminal.finish();
}

#[cfg_attr(trogonai_skip_release_pty_tests, ignore = "requires a real controlling terminal")]
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn identical_command_outputs_keep_distinct_readable_handles_after_native_resume() {
    const TEST: &str = "identical_command_outputs_keep_distinct_readable_handles_after_native_resume";
    if acceptance_child_or_skip(TEST) {
        return;
    }
    let command = |id, command| Reply::Tool {
        id,
        name: "shell_session",
        arguments: serde_json::json!({
            "action":"run", "command":command, "profile":"clean", "yield_time_ms":30000
        }),
    };
    let provider = terminal_acceptance::Provider::new(vec![
        command("same-run-a", "printf 'SAME_COMMAND_OUTPUT\\n'"),
        command("same-run-b", "printf 'SAME_COMMAND_OUTPUT\\n'"),
        command("same-run-c", "echo SAME_COMMAND_OUTPUT"),
        Reply::Text("DISTINCT_COMMAND_HANDLES_SAVED"),
    ]);
    let profile = terminal_acceptance::Profile::new("distinct-command-handles", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["permission"] = serde_json::json!({"*":"allow"});
    std::fs::write(&settings_path, settings.to_string()).unwrap();
    let first = AcceptancePty::start(TEST, &profile, &["tui"]);
    first.submit("Run the controlled commands and retain their output.");
    first.until("DISTINCT_COMMAND_HANDLES_SAVED");
    let final_request = provider.request(3);
    for id in ["same-run-a", "same-run-b", "same-run-c"] {
        let result: serde_json::Value = serde_json::from_str(&tool_result(&final_request, id)).unwrap();
        assert_eq!(result["output_delta"], "SAME_COMMAND_OUTPUT\n", "{result}");
        assert_eq!(result["state"], "completed", "{result}");
        assert!(result.get("full_output_handle").is_none(), "shown whole: {result}");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !profile.has_committed_turn() {
        read_master_for(&first.master, Duration::from_millis(20));
    }
    assert!(profile.has_committed_turn());
    first.finish();
    let session = profile.only_session_id();
    // The saved history keeps the handles the model view leaves out.
    let events = std::fs::read_to_string(
        profile
            .home()
            .join(".trogonai-agent/sessions")
            .join(&session)
            .join("events.jsonl"),
    )
    .unwrap();
    let mut handles: Vec<String> = Vec::new();
    for rest in events.split(r#"full_output_handle\":\""#).skip(1) {
        let handle = rest.split('\\').next().unwrap().to_owned();
        if !handles.contains(&handle) {
            handles.push(handle);
        }
    }
    let handles: [String; 3] = handles.try_into().expect("one saved output handle per run");
    assert_ne!(handles[0], handles[1], "repeating the same command is another run");
    assert_ne!(
        handles[1], handles[2],
        "different commands with identical output are distinct"
    );
    assert_eq!(handles.iter().collect::<std::collections::HashSet<_>>().len(), 3);
    let digests = handles.each_ref().map(|handle| {
        trogonai_harness_types::ArtifactHandle::new(handle.clone(), ".bin")
            .unwrap()
            .digest_hex()
            .expect("a sealed replay handle")
            .to_owned()
    });
    assert_eq!(digests[0], digests[1]);
    assert_eq!(digests[1], digests[2]);
    let mut replies: Vec<_> = handles
        .iter()
        .enumerate()
        .map(|(index, handle)| Reply::Tool {
            id: ["read-run-a", "read-run-b", "read-run-c"][index],
            name: "read_tool_result",
            arguments: serde_json::json!({"handle":handle, "query":"SAME_COMMAND_OUTPUT"}),
        })
        .collect();
    replies.push(Reply::Text("DISTINCT_COMMAND_HANDLES_READ"));
    let reopened = terminal_acceptance::Provider::new(replies);
    reopened.retain_requests(&profile);
    settings["providers"]["pty"]["base_url"] = serde_json::json!(reopened.url());
    std::fs::write(&settings_path, settings.to_string()).unwrap();
    let resumed = AcceptancePty::start(TEST, &profile, &["resume", "--id", &session]);
    resumed.submit("Read every retained command output.");
    resumed.until("DISTINCT_COMMAND_HANDLES_READ");
    let final_request = reopened.request(3);
    for id in ["read-run-a", "read-run-b", "read-run-c"] {
        let result = tool_result(&final_request, id);
        assert!(result.contains("1|SAME_COMMAND_OUTPUT"), "{id}: {result}");
    }
    resumed.finish();
}
