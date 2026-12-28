//! Shared re-exec/shepherd PTY harness, duplicated from
//! `tests/release_binary_pty.rs` rather than extracted out of it: that file
//! stays byte-for-byte untouched so its own suite's passing status cannot be
//! put at risk by a refactor serving a different test file's needs.
//!
//! See `release_binary_pty.rs`'s own module doc comment for why this dance
//! (re-exec, `setsid`, `run_launcher_tail`, a watchdog that kills a whole
//! process group) exists at all.
//!
//! Included by `#[path]` into more than one test binary, each of which only
//! exercises the subset of this toolkit its own scenarios need; unused-item
//! warnings are therefore per-binary noise, not a sign of actual dead code.
#![allow(dead_code)]
#![allow(clippy::expect_used, clippy::panic)]

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_executor::block_on;
use rustix::fd::OwnedFd;
use rustix::fs::{self as rustix_fs, Mode as RustixMode, OFlags};
use rustix::pty::ptsname;
use rustix::termios::LocalModes;
use trogonai_harness_host::background_process::BackgroundProcesses as _;
use trogonai_harness_host::foreground_child::{ForegroundChild, ForegroundRace, ForegroundTerm};
use trogonai_harness_host::process::Command;
use trogonai_harness_host::terminal_session::TerminalSize;
use trogonai_harness_host_native::launcher_tail::run_launcher_tail;
use trogonai_harness_host_native::pty::{self, Pty};

/// Set to `1` to turn a hang or failure acquiring a controlling terminal
/// into a printed skip instead of a loud failure.
pub const SKIP_ENV: &str = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS";

/// Marks a re-exec'd child: presence alone diverts that test's own body into
/// its shepherd half instead of the outer driver half.
pub const CHILD_MARKER_VAR: &str = "TROGONAI_AGENT_RELEASE_PTY_TEST_CHILD";

/// Hang guard for a whole re-exec'd scenario, startup included, before the
/// outer side kills the shepherd's process group outright. Waits for a state
/// run until the scenario's remaining time; only a test's own asserted budgets
/// are timing claims.
pub const SCENARIO_WATCHDOG: Duration = Duration::from_secs(45);

/// Hang guard for one wait on something the child will produce, such as its
/// exit or a readiness file. It proves nothing about speed, so it outlasts a
/// loaded machine's startup and shutdown.
pub const HANG_GUARD: Duration = Duration::from_secs(120);

/// Printed to the shepherd's own standard error once `run_launcher_tail` has
/// handed the real agent binary the terminal, with its pid appended.
pub const SPAWNED_SENTINEL: &str = "trogonai-release-pty-test-spawned pid=";

pub const OWNED_HEARTBEAT_COMMAND: &str = "printf 'TROGONAI_OWNED_OUTPUT\\n'; printf '%s\\n' \"$$\" > owned.pid; while :; do printf x >> owned.heartbeat; sleep 0.05; done";
pub const OWNER_END_BUDGET: Duration = Duration::from_secs(5);
pub const HOST_IDLE_BUDGET: Duration = Duration::from_secs(5);
pub const HOST_IDLE_ENVIRONMENT: &[(&str, &str)] = &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "500")];

/// Runtime fallback for a test that needs a real controlling terminal.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
pub fn skip_if_unsupported(test_name: &str) -> bool {
    if std::env::var(SKIP_ENV).is_ok_and(|value| value == "1") {
        eprintln!(
            "SKIPPED: {test_name} needs a real controlling terminal. {SKIP_ENV}=1 was set, so \
             this test did not attempt the dance."
        );
        true
    } else {
        false
    }
}

/// A disposable `$HOME`, removed when dropped.
pub struct TempHome {
    path: PathBuf,
}

static TEMP_HOME_ORDINAL: AtomicU64 = AtomicU64::new(0);

impl TempHome {
    pub fn create(label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the system clock is after 1970")
            .as_nanos();
        let ordinal = TEMP_HOME_ORDINAL.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("trogonai-exit-bounded-{label}-{stamp}-{ordinal}"));
        std::fs::create_dir_all(&path).expect("a fresh temp directory can always be created");
        let path = path.canonicalize().expect("the scratch home was just created");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A re-exec'd shepherd process, plus what watches it.
pub struct Shepherd {
    pub child: std::process::Child,
    pub stderr_buffer: Arc<Mutex<String>>,
    _stderr_reader: std::thread::JoinHandle<()>,
    kill_at: Arc<Mutex<Instant>>,
    _watchdog: std::thread::JoinHandle<()>,
}

pub fn spawn_shepherd_with_environment(
    this_test_name: &str,
    home: &Path,
    slave: OwnedFd,
    cli_args: Option<&[&str]>,
    environment: &[(&str, &str)],
    child_timeout: Duration,
) -> Shepherd {
    let exe = std::env::current_exe().expect("a test binary always knows its own path");
    let mut command = std::process::Command::new(exe);
    if let Some(args) = cli_args {
        super::terminal_acceptance::require_tool_components();
        command.env_clear();
        command.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        command.env("SHELL", "/bin/bash");
        command.env("TERM", "xterm-256color");
        command.env("NO_PROXY", "127.0.0.1,localhost");
        command.env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1");
        command.env("TROGONAI_AGENT_AUTO_UPGRADE", "0");
        command.env(
            super::terminal_acceptance::ARGS_ENV,
            serde_json::to_string(args).expect("CLI arguments are JSON text"),
        );
        // The child starts in another directory, where the relative binary path
        // Bazel hands out does not resolve.
        command.env(
            super::terminal_acceptance::AGENT_BINARY_ENV,
            super::terminal_acceptance::agent_binary(),
        );
        command.current_dir(home.join("workspace"));
        command.envs(environment.iter().copied());
    }
    command.args([this_test_name, "--exact", "--nocapture"]);
    command.env(CHILD_MARKER_VAR, "1");
    command.env("HOME", home);
    command.stdin(Stdio::null());
    command.stdout(Stdio::from(slave));
    command.stderr(Stdio::piped());
    let mut child = command.spawn().expect("this test binary can always re-exec itself");
    let child_pid = child.id();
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

    let kill_at = Arc::new(Mutex::new(Instant::now() + child_timeout));
    let watched = Arc::clone(&kill_at);
    let watchdog = std::thread::spawn(move || {
        loop {
            let until = *watched.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left);
        }
        if let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(child_pid).expect("a pid fits in an i32")) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    });

    Shepherd {
        child,
        stderr_buffer,
        _stderr_reader: stderr_reader,
        kill_at,
        _watchdog: watchdog,
    }
}

impl Shepherd {
    /// Holds the watchdog off for at least `window` from now. A step with its
    /// own bound calls this, so a scenario that started late cannot have the
    /// TUI killed in the middle of it.
    pub fn hold_watchdog(&self, window: Duration) {
        let mut kill_at = self.kill_at.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *kill_at = (*kill_at).max(Instant::now() + window);
    }

    pub fn force_kill(&self) {
        if let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(self.child.id()).unwrap_or(0)) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }

    pub fn wait_for_exit_while_draining(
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

/// Waits for a complete `needle` line to appear in `buffer`, without
/// blocking past `within`, and returns the rest of that line.
///
/// Unbuffered standard error can deliver `eprintln!`'s pieces in separate
/// reads, so the needle may arrive before the value after it. Returning only
/// once the line has ended keeps a loaded runner from parsing a cut-off pid.
pub fn wait_for_sentinel(buffer: &Arc<Mutex<String>>, needle: &str, within: Duration) -> Option<String> {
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
pub fn write_master(master: &OwnedFd, bytes: &[u8]) {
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

/// Reads whatever arrives on the pty master for `within`.
pub fn read_master_for(master: &OwnedFd, within: Duration) -> Vec<u8> {
    read_master_until(master, within, |_| false)
}

/// Reads from the pty master until `done` says the accumulated bytes are
/// enough, or `within` elapses, whichever comes first.
pub fn read_master_until(master: &OwnedFd, within: Duration, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let mut collected = Vec::new();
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

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len().max(1)).any(|window| window == needle)
}

/// Polls `probe`'s termios until canonical mode (`ICANON`) is off.
pub fn wait_for_raw_mode(probe: &OwnedFd, within: Duration) -> bool {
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

/// Sends one Ctrl-C byte (`0x03`) to the pty master.
pub fn send_ctrl_c(master: &OwnedFd) {
    write_master(master, &[0x03]);
}

/// Sends the two Ctrl-C presses that close the TUI. They go in one write
/// because the TUI times the second press from when it handles the first: on a
/// loaded host, separate writes can be handled further apart than the exit
/// window, and the TUI then keeps waiting for one more press (#3802).
pub fn send_exit_gesture(master: &OwnedFd) {
    write_master(master, &[0x03, 0x03]);
}

/// What a re-exec'd shepherd runs before any test-specific behavior.
///
/// # Panics
///
/// Exits the process (rather than panicking) on failure; see
/// `release_binary_pty.rs`'s own copy of this function for why.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
pub fn become_shepherd_and_hand_off() -> Box<dyn ForegroundChild> {
    let command = if let Ok(args) = std::env::var(super::terminal_acceptance::ARGS_ENV) {
        super::terminal_acceptance::isolated_command(&args)
    } else {
        Command::new(super::terminal_acceptance::agent_binary()).arg("tui")
    };
    let outcome = run_launcher_tail(TerminalSize::new(24, 80), command);
    let child = match outcome {
        Ok(child) => child,
        Err(error) => {
            eprintln!("trogonai-exit-bounded-test-launcher-tail-failed {error:?}");
            std::process::exit(5);
        }
    };
    if block_on(child.hand_terminal()).is_err() {
        eprintln!("trogonai-exit-bounded-test-hand-terminal-failed");
        std::process::exit(6);
    }
    let _ = block_on(child.resume());
    eprintln!("{SPAWNED_SENTINEL}{}", child.pid());
    child
}

/// Waits for `child` to end and exits this process with a code that
/// distinguishes a clean exit from a signal or a wait failure.
pub fn exit_after_wait(mut child: Box<dyn ForegroundChild>) -> ! {
    std::process::exit(match block_on(child.wait(ForegroundRace::ReadOrWrite)) {
        Ok(ForegroundTerm::Exited(code)) => code.clamp(0, 120),
        Ok(ForegroundTerm::Signaled(_) | ForegroundTerm::Unknown(_)) => 201,
        Err(_) => 202,
    });
}

pub struct WorkflowWait {
    pid: String,
    identity: trogonai_harness_types::process_token::ProcessInstanceToken,
    deadline: Instant,
}

impl WorkflowWait {
    pub fn capture(terminal: &AcceptancePty, deadline: Instant) -> Self {
        let pid = terminal.pid.to_string();
        let identity = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
            trogonai_harness_host::Tracer::disabled(),
        )
        .capture_token(&pid)
        .expect("the actual workflow owner has a native process identity");
        Self {
            pid,
            identity,
            deadline,
        }
    }

    pub fn assert_live(&self, terminal: &mut AcceptancePty) {
        assert_eq!(terminal.pid.to_string(), self.pid);
        let status = terminal
            .shepherd
            .child
            .try_wait()
            .expect("the workflow shepherd remains observable");
        assert!(
            status.is_none(),
            "the workflow owner ended before its result: {status:?}; stderr={}",
            terminal.shepherd.stderr_buffer.lock().expect("stderr")
        );
        assert_eq!(
            trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
                trogonai_harness_host::Tracer::disabled(),
            )
            .match_token(&self.pid, &self.identity),
            trogonai_harness_types::process_token::TokenMatch::Matched,
            "the original workflow owner must remain live",
        );
    }
}

pub struct AcceptancePty {
    failure_stderr_path: PathBuf,
    pub master: OwnedFd,
    probe: Option<OwnedFd>,
    slave_path: std::ffi::CString,
    original: rustix::termios::Termios,
    pub shepherd: Shepherd,
    pub pid: u32,
    pub startup: Vec<u8>,
    deadline: Instant,
}

impl AcceptancePty {
    pub fn start(test_name: &str, profile: &super::terminal_acceptance::Profile, args: &[&str]) -> Self {
        Self::start_with_environment(test_name, profile, args, &[])
    }

    pub fn start_with_environment(
        test_name: &str,
        profile: &super::terminal_acceptance::Profile,
        args: &[&str],
        environment: &[(&str, &str)],
    ) -> Self {
        Self::start_with_watchdog(test_name, profile, args, environment, SCENARIO_WATCHDOG)
    }

    /// Like [`Self::start_with_environment`], for a scenario whose whole
    /// dance legitimately outlasts [`SCENARIO_WATCHDOG`]: the watchdog kills
    /// the shepherd's process group outright once `watchdog` elapses, which
    /// a driver would otherwise see as the TUI vanishing mid-scenario.
    pub fn start_with_watchdog(
        test_name: &str,
        profile: &super::terminal_acceptance::Profile,
        args: &[&str],
        environment: &[(&str, &str)],
        watchdog: Duration,
    ) -> Self {
        let deadline = Instant::now() + watchdog;
        let Pty { master, slave } = pty::open_pty().expect("a PTY is available");
        let probe = rustix::io::fcntl_dupfd_cloexec(&slave, 0).expect("the slave can be inspected");
        let original = rustix::termios::tcgetattr(&probe).expect("the slave has attributes");
        let slave_path = ptsname(&master, Vec::new()).expect("the master names its slave");
        let shepherd =
            spawn_shepherd_with_environment(test_name, profile.home(), slave, Some(args), environment, watchdog);
        let left = || deadline.saturating_duration_since(Instant::now());
        let pid = wait_for_sentinel(&shepherd.stderr_buffer, SPAWNED_SENTINEL, left())
            .unwrap_or_else(|| {
                shepherd.force_kill();
                panic!(
                    "the TUI was not handed the terminal: {}",
                    shepherd.stderr_buffer.lock().expect("stderr")
                );
            })
            .parse()
            .expect("the sentinel carries the native child PID");
        if !wait_for_raw_mode(&probe, left()) {
            let output = read_master_for(&master, Duration::from_millis(100));
            panic!(
                "the native TUI must own raw input: stderr={} terminal={}",
                shepherd.stderr_buffer.lock().expect("stderr"),
                String::from_utf8_lossy(&output)
            );
        }
        let startup = read_master_for(&master, Duration::from_millis(500));
        Self {
            failure_stderr_path: profile.home().join("acceptance-stderr.internal.trogonai.md"),
            master,
            probe: Some(probe),
            slave_path,
            original,
            shepherd,
            pid,
            startup,
            deadline,
        }
    }

    /// When the watchdog ends this scenario. A wait for the TUI to reach a
    /// state is a hang guard, not a latency claim, so it runs until this
    /// deadline instead of a per-step guess that a loaded machine misses.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// How much of the scenario's watchdog is left.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Drains the terminal until `done` holds, failing with `what` at the
    /// scenario's watchdog.
    pub fn wait_until(&self, what: &str, mut done: impl FnMut() -> bool) {
        while !done() {
            assert!(Instant::now() < self.deadline, "{what}");
            read_master_for(&self.master, Duration::from_millis(20));
        }
    }

    pub fn submit(&self, text: &str) {
        write_master(&self.master, text.as_bytes());
        write_master(&self.master, b"\r");
    }

    /// Waits for `needle` until the scenario's watchdog. A step that must
    /// happen within a real budget uses [`Self::until_within`] instead.
    pub fn until(&self, needle: &str) -> Vec<u8> {
        self.until_within(needle, self.remaining())
    }

    pub fn until_within(&self, needle: &str, budget: Duration) -> Vec<u8> {
        let bytes = read_master_until(&self.master, budget, |bytes| contains(bytes, needle.as_bytes()));
        assert!(
            contains(&bytes, needle.as_bytes()),
            "the TUI did not show {needle:?} within {budget:?}: {} stderr={}",
            String::from_utf8_lossy(&bytes),
            self.shepherd.stderr_buffer.lock().expect("stderr")
        );
        bytes
    }

    pub fn until_workflow(&mut self, needle: &str, workflow: &WorkflowWait) -> Vec<u8> {
        let mut bytes = Vec::new();
        while !contains(&bytes, needle.as_bytes()) {
            assert!(
                Instant::now() < workflow.deadline,
                "the workflow did not show {needle:?} within its scenario: {} stderr={}",
                String::from_utf8_lossy(&bytes),
                self.shepherd.stderr_buffer.lock().expect("stderr")
            );
            workflow.assert_live(self);
            let remaining = workflow.deadline.saturating_duration_since(Instant::now());
            bytes.extend(read_master_for(&self.master, remaining.min(Duration::from_millis(20))));
        }
        bytes
    }

    /// Sends the `/exit` shutdown gesture and waits, bounded by `budget`,
    /// for the shepherd to end. Returns how long that took, for a caller to
    /// assert against its own exit-bounded budget.
    ///
    /// Unlike [`Self::finish`] this does not assert the terminal was
    /// restored to its original state: a test using this is specifically
    /// about how long exit takes against a held peer, not about replaying
    /// every assertion `release_binary_pty.rs` already makes about a clean
    /// shutdown.
    pub fn exit_within(mut self, budget: Duration) -> Duration {
        assert!(
            self.shepherd
                .child
                .try_wait()
                .expect("the native child can be inspected")
                .is_none(),
            "the native TUI exited before the shutdown gesture: {}",
            self.shepherd.stderr_buffer.lock().expect("stderr")
        );
        // The wait below is bounded on its own; the margin covers the gesture.
        let wait = budget + Duration::from_secs(5);
        self.shepherd.hold_watchdog(wait + Duration::from_secs(1));
        let started = Instant::now();
        send_exit_gesture(&self.master);
        let status = self.shepherd.wait_for_exit_while_draining(&self.master, wait);
        let elapsed = started.elapsed();
        if status.is_none() {
            self.shepherd.force_kill();
        }
        assert!(
            status.is_some_and(|status| status.success()),
            "the TUI must exit normally within {budget:?}, took {elapsed:?}: {}",
            self.shepherd.stderr_buffer.lock().expect("stderr")
        );
        assert!(
            elapsed <= budget,
            "exit took {elapsed:?}, which exceeds the {budget:?} bound"
        );
        assert!(
            find_process_by_pid(self.pid).is_none(),
            "the native TUI child must be reaped"
        );
        drop(self.probe.take());
        elapsed
    }

    pub fn finish(mut self) {
        assert!(
            self.shepherd
                .child
                .try_wait()
                .expect("the native child can be inspected")
                .is_none(),
            "the native TUI exited before the shutdown gesture: {}",
            self.shepherd.stderr_buffer.lock().expect("stderr")
        );
        // A clean exit is checked here; how fast it is, only by the tests
        // that call `exit_within`. A scenario that reaches shutdown near its
        // watchdog still gets a full hang guard to exit.
        let wait = self.remaining().max(HANG_GUARD);
        self.shepherd.hold_watchdog(wait + Duration::from_secs(1));
        send_exit_gesture(&self.master);
        let status = self.shepherd.wait_for_exit_while_draining(&self.master, wait);
        if status.is_none() {
            self.shepherd.force_kill();
        }
        assert!(
            status.is_some_and(|status| status.success()),
            "the release TUI must exit normally: {}",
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

    /// SIGKILLs the real `trogonai` process, as a crash, and returns how long it
    /// took the shepherd's own wait to settle (not a meaningful "exit
    /// bound" by itself, but useful to log alongside the survivor checks a
    /// crash test runs afterward).
    pub fn crash(mut self) -> Duration {
        let started = Instant::now();
        let pid = rustix::process::Pid::from_raw(i32::try_from(self.pid).expect("a process id fits a pid"))
            .expect("a live process id");
        rustix::process::kill_process(pid, rustix::process::Signal::KILL).expect("the native TUI can be killed");
        let status = self.shepherd.wait_for_exit_while_draining(&self.master, HANG_GUARD);
        if status.is_none() {
            self.shepherd.force_kill();
        }
        assert!(
            wait_for_process_exit(self.pid, HANG_GUARD),
            "the killed native TUI must be gone"
        );
        started.elapsed()
    }
}

impl Drop for AcceptancePty {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let stderr = self
            .shepherd
            .stderr_buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let _ = std::fs::write(&self.failure_stderr_path, stderr.as_bytes());
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
pub fn acceptance_child_or_skip(test_name: &str) -> bool {
    if std::env::var_os(CHILD_MARKER_VAR).is_some() {
        exit_after_wait(become_shepherd_and_hand_off());
    }
    skip_if_unsupported(test_name)
}

pub fn tool_result(request: &serde_json::Value, id: &str) -> String {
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

pub fn find_process_by_pid(pid: u32) -> Option<u32> {
    let raw = rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)?;
    rustix::process::test_kill_process(raw).ok().map(|()| pid)
}

/// SIGKILLs a process this test started directly, for cleanup after a
/// scenario that deliberately left the terminal host unable to end it.
pub fn kill_process(pid: u32) {
    if let Some(raw) = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap_or(0)) {
        let _ = rustix::process::kill_process(raw, rustix::process::Signal::KILL);
    }
}

pub fn wait_for_owned_pid(path: &Path) -> u32 {
    let deadline = Instant::now() + HANG_GUARD;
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

pub fn terminal_host_pid(home: &Path) -> u32 {
    let text = std::fs::read_to_string(home.join(".trogonai-agent/terminal-host/host.json"))
        .expect("a started terminal host publishes itself");
    let host: serde_json::Value = serde_json::from_str(&text).expect("host.json is JSON");
    host["pid"]
        .as_str()
        .and_then(|pid| pid.parse().ok())
        .expect("host.json names its pid")
}

pub fn wait_for_process_exit(pid: u32, within: Duration) -> bool {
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
pub fn wait_for_heartbeat_to_stop(path: &Path) -> Instant {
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

/// Finds the one terminal record filed under any session directory and
/// returns the id named in its filename, for scenarios where the terminal
/// ends so quickly that the tool call which started it never reports a
/// `session_id` of its own.
pub fn only_terminal_session_id(home: &Path) -> String {
    let matches: Vec<String> = std::fs::read_dir(home.join(".trogonai-agent/sessions"))
        .expect("the profile files its sessions")
        .map(|owner| owner.expect("a session directory").path().join("terminal/state"))
        .filter(|state| state.is_dir())
        .flat_map(|state| {
            std::fs::read_dir(&state)
                .expect("a session's terminal state directory can be listed")
                .map(|entry| entry.expect("a terminal state entry").file_name())
        })
        .filter_map(|name| {
            let name = name.into_string().expect("a terminal record filename is text");
            name.strip_prefix("record-")
                .and_then(|rest| rest.strip_suffix(".json"))
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "exactly the one terminal this test drove must be on disk, found {matches:?}"
    );
    matches[0].clone()
}

pub fn terminal_record_lifecycle(home: &Path, session: &str) -> String {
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

#[test]
fn a_sentinel_whose_value_has_not_arrived_yet_is_not_returned_cut_off() {
    let buffer = Arc::new(Mutex::new(format!("{SPAWNED_SENTINEL}12")));
    assert_eq!(
        wait_for_sentinel(&buffer, SPAWNED_SENTINEL, Duration::from_millis(60)),
        None,
        "a line without its end may still be missing digits"
    );
    buffer.lock().expect("the buffer is not poisoned").push_str("345\n");
    assert_eq!(
        wait_for_sentinel(&buffer, SPAWNED_SENTINEL, Duration::from_millis(60)).as_deref(),
        Some("12345")
    );
}
