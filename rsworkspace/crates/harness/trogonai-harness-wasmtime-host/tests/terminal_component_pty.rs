//! The terminal component running through the production native host on a real PTY.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

mod support;

use async_trait::async_trait;
use futures_util::stream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::fd::OwnedFd;
use rustix::termios::LocalModes;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_host::terminal_session::TerminalSize;
use trogonai_harness_host_native::pty::{self, Pty};
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeBootstrapOptions, NativeCapabilityOptions, NativeTerminal,
    StoreSelection, native_host_state, run_terminal_with_state,
};

/// Ends a wait on a child that hangs. Every wait returns as soon as the child is ready
/// or gone, and starting one takes over a second of CPU to compile the component, so a
/// tighter bound would measure how busy the machine is.
const HANG_LIMIT: Duration = Duration::from_secs(300);
const STARTUP_DIAGNOSTIC_ENV: &str = "TROGONAI_AGENT_TERMINAL_STARTUP_DIAGNOSTIC";
const COMMAND_HELPER_ENV: &str = "TROGONAI_AGENT_TERMINAL_COMMAND_HELPER";
const COMMAND_SECRET_ENV: &str = "TROGONAI_AGENT_TERMINAL_TEST_SECRET";
const COMMAND_SECRET: &str = "TEST_REDACTION_VALUE";

#[derive(Default)]
struct CommandProvider {
    requests: std::sync::Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl HostProviderBackend for CommandProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model id")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let mut requests = self.requests.lock().expect("provider requests");
        requests.push(request);
        assert_eq!(
            requests.len(),
            1,
            "cancelling a command must not ask the provider again"
        );
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new("terminal-command").expect("tool call id"),
                    ToolName::new("workspace_execute").expect("tool name"),
                    r#"{"command":"printf '%s\\n' \"$$\" > command-running.pid; printf 'API_KEY='; sleep 1; printf '%s\\n%s%s%s\\n' \"$TROGONAI_AGENT_TERMINAL_TEST_SECRET\" 'BEFORE_' 'EXIT_' 'OUTPUT'; exec sleep 30"}"#.to_owned(),
                )],
                finish_reason: Some(FinishReason::ToolCalls),
                ..Default::default()
            },
        )))])))
    }
}

fn drain_available(master: &OwnedFd) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match rustix::io::read(master, &mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                collected.extend_from_slice(&chunk[..count]);
                if collected.len() >= 8192 {
                    break;
                }
            }
            Err(errno)
                if errno == rustix::io::Errno::AGAIN
                    || errno == rustix::io::Errno::WOULDBLOCK
                    || errno == rustix::io::Errno::INTR =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    collected
}

fn startup_report(child: &mut ChildGuard, master: &OwnedFd) -> String {
    let status = child.exited();
    let bytes = drain_available(master);
    child.remember_output(&bytes);
    let start = child.1.len().saturating_sub(2048);
    #[cfg(target_os = "linux")]
    let work = linux_startup_work_tests::report(child.0.id());
    #[cfg(not(target_os = "linux"))]
    let work = "unavailable on this platform";
    format!(
        "try_wait={status:?} last_startup_stage={:?} pty_observed_tail={} host_work={work}",
        child.2,
        String::from_utf8_lossy(&child.1[start..])
    )
}

struct TempHome(PathBuf);

static TEMP_HOME_ORDINAL: AtomicU64 = AtomicU64::new(0);

impl TempHome {
    fn create() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the system clock is after 1970")
            .as_nanos();
        let ordinal = TEMP_HOME_ORDINAL.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "trogonai-wasmtime-terminal-pty-{}-{stamp}-{ordinal}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("the test home can be created");
        Self(path.canonicalize().expect("the test home was just created"))
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Child, Vec<u8>, Option<String>);

impl ChildGuard {
    fn remember_output(&mut self, bytes: &[u8]) {
        self.1.extend_from_slice(bytes);
        for line in self.1.split(|byte| *byte == b'\n') {
            if line.starts_with(b"trogonai-terminal-startup ") {
                self.2 = Some(String::from_utf8_lossy(&line[..line.len().min(256)]).into_owned());
            }
        }
        let excess = self.1.len().saturating_sub(8192);
        self.1.drain(..excess);
    }

    fn exited(&mut self) -> Option<std::process::ExitStatus> {
        self.0.try_wait().expect("the child can be polled")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.exited().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn write_master(master: &OwnedFd, bytes: &[u8]) {
    let mut offset = 0;
    while offset < bytes.len() {
        match rustix::io::write(master, &bytes[offset..]) {
            Ok(count) => offset += count,
            Err(rustix::io::Errno::INTR) => {}
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("writing to the PTY failed: {error}"),
        }
    }
}

/// Reads until `done` accepts what the child painted, or the child is gone.
fn read_until(master: &OwnedFd, child: &mut ChildGuard, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let deadline = Instant::now() + HANG_LIMIT;
    let mut collected = Vec::new();
    let mut chunk = [0_u8; 4096];
    while Instant::now() < deadline && !done(&collected) {
        match rustix::io::read(master, &mut chunk) {
            Ok(0) => break,
            Ok(count) => collected.extend_from_slice(&chunk[..count]),
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                if child.exited().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    collected
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn process_is_alive(pid: i32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn wait_for_process_exit(pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !process_is_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    !process_is_alive(pid)
}

fn wait_for_raw_mode(probe: &OwnedFd, child: &mut ChildGuard, master: &OwnedFd) -> bool {
    let deadline = Instant::now() + HANG_LIMIT;
    while Instant::now() < deadline {
        child.remember_output(&drain_available(master));
        if rustix::termios::tcgetattr(probe).is_ok_and(|attrs| !attrs.local_modes.contains(LocalModes::ICANON)) {
            return true;
        }
        if child.exited().is_some() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn wait_for_exit_while_draining(child: &mut ChildGuard, master: &OwnedFd) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + HANG_LIMIT;
    let mut chunk = [0_u8; 4096];
    while Instant::now() < deadline {
        if let Some(status) = child.exited() {
            return Some(status);
        }
        match rustix::io::read(master, &mut chunk) {
            Ok(count) => child.remember_output(&chunk[..count]),
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {}
        }
    }
    None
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
fn a_retained_component_slave_prevents_hangup_until_its_last_reference_is_closed() {
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    let probe = rustix::io::dup(&slave).expect("the test can retain a slave reference");
    drop(slave);
    let mut chunk = [0_u8; 1];
    let held = rustix::io::read(&master, &mut chunk);
    assert_eq!(held, Err(rustix::io::Errno::AGAIN));
    assert!(!pty_read_is_terminal_end(held));
    drop(probe);
    assert!(
        wait_for_eof(&master),
        "the PTY master did not reach EIO or EOF after the last slave reference closed"
    );
    assert!(!pty_read_is_terminal_end(Err(rustix::io::Errno::BADF)));
}

fn wait_for_eof(master: &OwnedFd) -> bool {
    let deadline = Instant::now() + HANG_LIMIT;
    let mut chunk = [0_u8; 4096];
    while Instant::now() < deadline {
        let read = rustix::io::read(master, &mut chunk);
        if pty_read_is_terminal_end(read) {
            return true;
        }
        match read {
            Ok(_) => {}
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return false,
        }
    }
    false
}

fn spawn_host(
    component: &std::path::Path,
    home: &TempHome,
    slave: OwnedFd,
    configuration: Option<&str>,
    provider_component: Option<&std::path::Path>,
    native: bool,
) -> ChildGuard {
    let stdin = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let stdout = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let mut command = Command::new(host_executable());
    command.args(["terminal", component.to_str().expect("the component path is UTF-8")]);
    if native {
        command.args([
            "--native",
            "--session-store",
            "memory",
            "--oauth-store",
            "memory",
            "--config-store",
            "memory",
            "--prompt-history",
            "memory",
            "--result-store",
            "memory",
        ]);
    }
    if let Some(configuration) = configuration {
        command.args(["--configuration", configuration]);
    }
    if let Some(provider_component) = provider_component {
        command.args([
            "--provider-component",
            provider_component
                .to_str()
                .expect("the provider component path is UTF-8"),
        ]);
    }
    let child = command
        .env("HOME", &home.0)
        .env("TERM", "xterm-256color")
        .env(STARTUP_DIAGNOSTIC_ENV, "1")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(slave))
        .spawn()
        .expect("the component host can be spawned");
    ChildGuard(child, Vec::new(), None)
}

fn run_command_helper() {
    let mut options = NativeBootstrapOptions::default();
    options.session_store = StoreSelection::Memory;
    options.oauth_store = StoreSelection::Memory;
    options.config_store = StoreSelection::Memory;
    options.prompt_history = StoreSelection::Memory;
    options.result_store = StoreSelection::Memory;
    options.workspace_execute = true;
    options.terminal = true;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the command helper runtime can start");
    let provider = Arc::new(CommandProvider::default());
    let error = runtime.block_on(async {
        let state = native_host_state(options)
            .await
            .expect("the production native workspace executor can start")
            .with_provider_service(support::host_provider_service(provider.clone()));
        run_terminal_with_state(support::required_component("trogonai-term.wasm"), state, None).await
    });
    error.expect("the cancelled command terminal exits cleanly");
    assert_eq!(provider.requests.lock().expect("provider requests").len(), 1);
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn terminal_component_cooperates_with_the_native_host_over_a_real_pty() {
    let component = support::required_component("trogonai-term.wasm");
    let home = TempHome::create();
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    pty::resize_fd(&slave, TerminalSize::new(24, 80)).expect("the PTY can be sized");
    let probe = rustix::io::dup(&slave).expect("the PTY slave can be retained for inspection");
    let original = rustix::termios::tcgetattr(&probe).expect("the PTY has terminal attributes");
    let mut child = spawn_host(&component, &home, slave, None, None, true);

    if !wait_for_raw_mode(&probe, &mut child, &master) {
        panic!(
            "the component never asked the production host to enter raw mode; {}",
            startup_report(&mut child, &master)
        );
    }
    // Wraps at 80 columns, so only a frame laid out for the resized terminal paints it whole.
    let draft = format!("wasm-terminal-pty-input{}end-of-wide-draft", "-".repeat(60));
    write_master(&master, draft.as_bytes());
    let painted = read_until(&master, &mut child, |bytes| {
        contains(bytes, b"wasm-terminal-pty-input") && contains(bytes, b"end-of-wide-draft")
    });
    assert!(
        contains(&painted, b"end-of-wide-draft"),
        "input did not reach a component-rendered frame: {:?}",
        String::from_utf8_lossy(&painted)
    );
    assert!(
        !contains(&painted, draft.as_bytes()),
        "the draft was not wrapped at 80 columns"
    );

    pty::resize_fd(&master, TerminalSize::new(50, 132)).expect("the PTY can be resized");
    let resized = read_until(&master, &mut child, |bytes| contains(bytes, draft.as_bytes()));
    assert!(
        contains(&resized, draft.as_bytes()),
        "resize did not produce a new component frame: {:?}",
        String::from_utf8_lossy(&resized)
    );

    write_master(&master, &[0x03]);
    const EXIT_HINT: &[u8] = b"press ctrl+c again to exit";
    let cancelled = read_until(&master, &mut child, |bytes| contains(bytes, EXIT_HINT));
    assert!(
        contains(&cancelled, EXIT_HINT),
        "cancellation did not repaint the terminal: {:?}",
        String::from_utf8_lossy(&cancelled)
    );
    assert!(
        child.exited().is_none(),
        "the first Ctrl-C exited instead of cancelling the active draft"
    );

    write_master(&master, &[0x04]);
    let status = wait_for_exit_while_draining(&mut child, &master)
        .expect("Ctrl-D on an empty draft should end the component host");
    assert!(status.success(), "the component host exited with {status}");

    let restored = rustix::termios::tcgetattr(&probe).expect("the PTY remains inspectable");
    assert_eq!(restored.local_modes, original.local_modes);
    assert_eq!(restored.input_modes, original.input_modes);
    assert_eq!(restored.control_modes, original.control_modes);

    drop(probe);
    assert!(
        wait_for_eof(&master),
        "the PTY master did not reach EOF after the component host exited"
    );
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn terminal_component_answers_a_prompt_through_a_provider_component_on_a_real_pty() {
    provider_prompt_on_pty(true);
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires the terminal and reference provider components"
)]
#[test]
fn isolated_terminal_answers_through_the_provider_on_inherited_stdio() {
    provider_prompt_on_pty(false);
}

fn provider_prompt_on_pty(native: bool) {
    let component = support::required_component("trogonai-term.wasm");
    let provider = support::required_component("trogonai-reference-provider.wasm");
    let home = TempHome::create();
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    pty::resize_fd(&slave, TerminalSize::new(24, 80)).expect("the PTY can be sized");
    let probe = rustix::io::dup(&slave).expect("the PTY slave can be retained for inspection");
    let mut child = spawn_host(
        &component,
        &home,
        slave,
        Some(r#"{"model":"reference/offline"}"#),
        Some(&provider),
        native,
    );

    if !wait_for_raw_mode(&probe, &mut child, &master) {
        panic!(
            "the component never asked the production host to enter raw mode; {}",
            startup_report(&mut child, &master)
        );
    }
    write_master(&master, b"hello\r");
    let reply = read_until(&master, &mut child, |bytes| contains(bytes, b"offline reference"));
    assert!(
        contains(&reply, b"offline reference"),
        "the provider component's reply never reached the terminal: {:?}",
        String::from_utf8_lossy(&reply)
    );

    write_master(&master, &[0x04]);
    let status = wait_for_exit_while_draining(&mut child, &master)
        .expect("Ctrl-D on an empty draft should end the component host");
    assert!(status.success(), "the component host exited with {status}");
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn terminal_component_streams_redacted_command_output_before_exit_and_cancels_it() {
    if std::env::var_os(COMMAND_HELPER_ENV).is_some() {
        run_command_helper();
        return;
    }

    let home = TempHome::create();
    let profile = TempHome::create();
    let workspace = TempHome::create();
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    pty::resize_fd(&slave, TerminalSize::new(24, 80)).expect("the PTY can be sized");
    let probe = rustix::io::dup(&slave).expect("the PTY can be retained for inspection");
    let stdin = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let stdout = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().expect("the test executable has a path"))
            .args([
                "--exact",
                "terminal_component_streams_redacted_command_output_before_exit_and_cancels_it",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(COMMAND_HELPER_ENV, "1")
            .env(COMMAND_SECRET_ENV, COMMAND_SECRET)
            .env("HOME", &home.0)
            .env("TROGONAI_AGENT_HOME", &profile.0)
            .env("TERM", "xterm-256color")
            .current_dir(&workspace.0)
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(slave))
            .spawn()
            .expect("the command helper can be spawned"),
        Vec::new(),
        None,
    );

    if !wait_for_raw_mode(&probe, &mut child, &master) {
        panic!(
            "the component never asked the production host to enter raw mode; {}",
            startup_report(&mut child, &master)
        );
    }
    write_master(&master, b"/model rust/test1\r");
    let model = read_until(&master, &mut child, |bytes| contains(bytes, b"model: rust/test1"));
    assert!(contains(&model, b"model: rust/test1"), "the model was not selected");
    write_master(&master, b"run the command\r");
    let approval = read_until(&master, &mut child, |bytes| contains(bytes, b"1. Confirm"));
    assert!(
        contains(&approval, b"1. Confirm"),
        "the command approval did not appear"
    );
    write_master(&master, b"1");
    let streamed = read_until(&master, &mut child, |bytes| {
        contains(bytes, b"[redacted]") && contains(bytes, b"BEFORE_EXIT_OUTPUT")
    });
    assert!(
        contains(&streamed, b"[redacted]"),
        "the command output was not streamed before the process exited: {:?}",
        String::from_utf8_lossy(&streamed)
    );
    assert!(
        !contains(&streamed, COMMAND_SECRET.as_bytes()),
        "the command output leaked its fixture value: {:?}",
        String::from_utf8_lossy(&streamed)
    );
    assert!(contains(&streamed, b"BEFORE_EXIT_OUTPUT"));
    let command_pid = std::fs::read_to_string(workspace.0.join("command-running.pid"))
        .expect("the command wrote its PID")
        .trim()
        .parse::<i32>()
        .expect("the command PID is numeric");
    assert!(
        process_is_alive(command_pid),
        "the command exited before both split output chunks were observed"
    );

    write_master(&master, &[0x03]);
    let cancelled = read_until(&master, &mut child, |bytes| contains(bytes, b"cancelled"));
    assert!(
        contains(&cancelled, b"cancelled"),
        "cancelling the running command did not repaint the terminal: {:?}",
        String::from_utf8_lossy(&cancelled)
    );
    assert!(!contains(&cancelled, COMMAND_SECRET.as_bytes()));
    assert!(
        child.exited().is_none(),
        "cancelling the command exited the terminal guest"
    );
    assert!(
        wait_for_process_exit(command_pid),
        "cancelling the command did not reap PID {command_pid}"
    );

    write_master(&master, &[0x04]);
    let status = wait_for_exit_while_draining(&mut child, &master).expect("the terminal helper should exit");
    assert!(status.success(), "the command helper exited with {status}");
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn terminal_component_leaves_the_terminal_cooked_when_startup_fails() {
    let component = support::required_component("trogonai-term.wasm");
    let home = TempHome::create();
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    let probe = rustix::io::dup(&slave).expect("the PTY slave can be retained for inspection");
    let original = rustix::termios::tcgetattr(&probe).expect("the PTY has terminal attributes");
    let mut child = spawn_host(&component, &home, slave, Some("not-json"), None, true);

    let status = wait_for_exit_while_draining(&mut child, &master).unwrap_or_else(|| {
        panic!(
            "invalid startup configuration should stop the component host; {}",
            startup_report(&mut child, &master)
        )
    });
    assert!(!status.success(), "invalid startup configuration was accepted");
    eprintln!("invalid startup: {}", startup_report(&mut child, &master));

    let after = rustix::termios::tcgetattr(&probe).expect("the PTY remains inspectable");
    assert_eq!(after.local_modes, original.local_modes);
    assert_eq!(after.input_modes, original.input_modes);
    assert_eq!(after.control_modes, original.control_modes);
}

const INTERRUPTION_HELPER: &str = "TROGONAI_AGENT_TERMINAL_INTERRUPTION_HELPER";
const INTERRUPTION_SENTINEL: &str = "TROGONAI_AGENT_TERMINAL_INTERRUPTION_SENTINEL";

fn run_interruption_helper() {
    let component = PathBuf::from(std::env::var_os(INTERRUPTION_HELPER).expect("the helper receives a component path"));
    let sentinel = PathBuf::from(std::env::var_os(INTERRUPTION_SENTINEL).expect("the helper receives a sentinel path"));
    let capabilities = NativeCapabilityOptions::default().with_terminal(Arc::new(NativeTerminal::new()));
    let state = HostState::native(HostStores::in_memory(), capabilities);
    let interruption = state.interruption();
    let watcher = std::thread::spawn(move || {
        let deadline = Instant::now() + HANG_LIMIT;
        while !sentinel.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        interruption.interrupt();
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the helper runtime can start");
    let error = runtime
        .block_on(run_terminal_with_state(component, state, None))
        .expect_err("the host interruption should stop the terminal guest");
    watcher.join().expect("the interruption watcher did not panic");
    assert!(
        format!("{error:#}").contains("the host interrupted the guest"),
        "unexpected interruption error: {error:#}"
    );
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn terminal_component_restores_the_terminal_after_host_interruption() {
    if std::env::var_os(INTERRUPTION_HELPER).is_some() {
        run_interruption_helper();
        return;
    }

    let component = support::required_component("trogonai-term.wasm");
    let home = TempHome::create();
    let sentinel = home.0.join("interrupt");
    let Pty { master, slave } = pty::open_pty().expect("this host supports PTYs");
    pty::resize_fd(&slave, TerminalSize::new(24, 80)).expect("the PTY can be sized");
    let probe = rustix::io::dup(&slave).expect("the PTY slave can be retained for inspection");
    let original = rustix::termios::tcgetattr(&probe).expect("the PTY has terminal attributes");
    let stdin = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let stdout = rustix::io::dup(&slave).expect("the PTY slave can be duplicated");
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().expect("the test executable has a path"))
            .args([
                "--exact",
                "terminal_component_restores_the_terminal_after_host_interruption",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(INTERRUPTION_HELPER, &component)
            .env(INTERRUPTION_SENTINEL, &sentinel)
            .env(STARTUP_DIAGNOSTIC_ENV, "1")
            .env("HOME", &home.0)
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(slave))
            .spawn()
            .expect("the interruption helper can be spawned"),
        Vec::new(),
        None,
    );

    if !wait_for_raw_mode(&probe, &mut child, &master) {
        panic!(
            "the component never asked the production host to enter raw mode; {}",
            startup_report(&mut child, &master)
        );
    }
    std::fs::write(&sentinel, []).expect("the interruption sentinel can be created");
    let status = wait_for_exit_while_draining(&mut child, &master).expect("the interrupted component host should exit");
    assert!(status.success(), "the interruption helper exited with {status}");

    let restored = rustix::termios::tcgetattr(&probe).expect("the PTY remains inspectable");
    assert_eq!(restored.local_modes, original.local_modes);
    assert_eq!(restored.input_modes, original.input_modes);
    assert_eq!(restored.control_modes, original.control_modes);
}

#[cfg(target_os = "linux")]
#[path = "support/linux_startup_work_tests.rs"]
mod linux_startup_work_tests;

/// Bazel bakes the binary in as a path relative to the runfiles root, so it is
/// made absolute from the starting directory before any child changes its own.
fn host_executable() -> std::path::PathBuf {
    std::path::absolute(env!("CARGO_BIN_EXE_trogonai-harness-wasmtime-host")).expect("the host binary path resolves")
}
