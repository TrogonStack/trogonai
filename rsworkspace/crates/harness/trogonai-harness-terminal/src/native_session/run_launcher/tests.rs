use std::collections::VecDeque;
use std::future::pending;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::future::FutureExt;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_listener::{PrivateConnection, PrivateListenerError, Received};
use trogonai_harness_host::process_lineage::ProcessId;
use trogonai_harness_host::standard_input::StandardInputError;
use trogonai_harness_host::standard_output::StandardOutputError;
use trogonai_harness_host::terminal_echo::NoTerminalEcho;

use super::*;
use crate::native_session::COMMAND_RELEASE_BYTE;

const NONCE: [u8; CONTROL_NONCE_LEN] = [7u8; CONTROL_NONCE_LEN];

fn frame(kind: u8) -> Vec<u8> {
    let mut bytes = vec![0u8; MARKER_FRAME_LEN];
    bytes[..CONTROL_NONCE_LEN].copy_from_slice(&NONCE);
    bytes[CONTROL_NONCE_LEN] = kind;
    bytes
}

fn config_with_queued_command() -> LauncherControlConfig {
    LauncherControlConfig {
        control_path: PathBuf::from("/run/trogonai/control.sock"),
        bootstrap_path: PathBuf::from("/var/lib/trogonai/bootstrap"),
        nonce: NONCE,
        command_path: Some(PathBuf::from("/var/lib/trogonai/command")),
        child_pid: 4242,
    }
}

fn config_with_no_command() -> LauncherControlConfig {
    LauncherControlConfig {
        command_path: None,
        ..config_with_queued_command()
    }
}

/// A future that is `Pending` exactly once, then `Ready`.
///
/// [`trogonai_harness_host::memory::FixedTimer::sleep`] never itself yields: its whole
/// body is `self.clock.advance(duration)`, with no internal await, so a
/// poll loop built on it runs to completion inside one `poll()` call and
/// a racing watcher never gets polled. Wrapping one sleep in this gives a
/// caller's poll loop exactly one real yield point, which is all
/// [`futures_util::future::select`] needs to poll the other side of a
/// race within the same cycle.
struct StepOnce {
    stepped: bool,
}

impl StepOnce {
    const fn new() -> Self {
        Self { stepped: false }
    }
}

impl Future for StepOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        if self.stepped {
            std::task::Poll::Ready(())
        } else {
            self.stepped = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

/// A [`Timer`] that yields once via [`StepOnce`] before delegating to a
/// [`FixedTimer`], so a poll loop built on it can be raced.
struct YieldingTimer {
    inner: FixedTimer,
}

#[async_trait]
impl Timer for YieldingTimer {
    async fn sleep(&self, duration: Duration) {
        StepOnce::new().await;
        self.inner.sleep(duration).await;
    }
}

/// [`ScriptedChild::terminated`] must be `Sync` for `ForegroundChild`'s
/// `Send`-bound async methods to produce `Send` futures, which a plain
/// `Cell<bool>` is not: an `AtomicBool` is this double's equivalent of
/// the interior mutability every other double in this module reaches
/// for with a `Cell`.
struct ScriptedChild {
    pid: i32,
    exited: Result<Option<ForegroundTerm>, ForegroundChildError>,
    terminated: std::sync::atomic::AtomicBool,
}

impl ScriptedChild {
    fn never_exits(pid: i32) -> Self {
        Self {
            pid,
            exited: Ok(None),
            terminated: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn already_exited(pid: i32, term: ForegroundTerm) -> Self {
        Self {
            pid,
            exited: Ok(Some(term)),
            terminated: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn terminated(&self) -> bool {
        self.terminated.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[async_trait]
impl ForegroundChild for ScriptedChild {
    fn pid(&self) -> ProcessId {
        ProcessId::new(self.pid).expect("a positive test pid")
    }

    async fn hand_terminal(&self) -> Result<(), ForegroundChildError> {
        unimplemented!("the control loop does not hand over the terminal")
    }

    async fn resume(&self) -> Result<(), ForegroundChildError> {
        unimplemented!("the control loop does not resume the child")
    }

    async fn wait(
        &mut self,
        _race: trogonai_harness_host::foreground_child::ForegroundRace,
    ) -> Result<ForegroundTerm, ForegroundChildError> {
        unimplemented!("these tests observe termination through try_wait, not wait")
    }

    async fn try_wait(&mut self) -> Result<Option<ForegroundTerm>, ForegroundChildError> {
        self.exited.clone()
    }

    async fn terminate(&mut self) {
        self.terminated.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

struct ScriptedConnection {
    frame: Vec<u8>,
}

#[async_trait]
impl PrivateConnection for ScriptedConnection {
    async fn receive_exact(&mut self, len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        assert_eq!(len, self.frame.len(), "the control loop always asks for one frame");
        Ok(self.frame.clone())
    }

    async fn receive(&mut self, _within: Duration) -> Result<Received, PrivateListenerError> {
        unimplemented!("the control loop never makes an open-ended read")
    }

    async fn respond(&mut self, _bytes: &[u8]) -> Result<(), PrivateListenerError> {
        Ok(())
    }
}

struct QueuedListener {
    connections: Mutex<VecDeque<ScriptedConnection>>,
}

impl QueuedListener {
    fn new(connections: Vec<ScriptedConnection>) -> Self {
        Self {
            connections: Mutex::new(connections.into()),
        }
    }
}

#[async_trait]
impl PrivateListener for QueuedListener {
    async fn accept(&self, _within: Duration) -> Result<Option<Box<dyn PrivateConnection>>, PrivateListenerError> {
        let connection = self.connections.lock().expect("never poisoned").pop_front();
        Ok(connection.map(|connection| Box::new(connection) as Box<dyn PrivateConnection>))
    }
}

struct PendingListener;

#[async_trait]
impl PrivateListener for PendingListener {
    async fn accept(&self, _within: Duration) -> Result<Option<Box<dyn PrivateConnection>>, PrivateListenerError> {
        pending().await
    }
}

#[derive(Default)]
struct RecordingOutput {
    written: Vec<u8>,
}

#[async_trait::async_trait(?Send)]
impl StandardOutput for RecordingOutput {
    async fn write(&mut self, bytes: &[u8]) -> Result<(), StandardOutputError> {
        self.written.extend_from_slice(bytes);
        Ok(())
    }
}

/// A [`StandardInput`] that hands back a fixed queue of reads and then
/// hangs forever, standing in for a host that stops writing to the
/// launcher's stdin without ever closing it.
struct ScriptedInput {
    reads: VecDeque<Result<u8, ()>>,
}

impl ScriptedInput {
    fn releasing_then_silent() -> Self {
        Self {
            reads: VecDeque::from([Ok(COMMAND_RELEASE_BYTE)]),
        }
    }
}

#[async_trait::async_trait(?Send)]
impl StandardInput for ScriptedInput {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        match self.reads.pop_front() {
            Some(Ok(byte)) => {
                buffer[0] = byte;
                Ok(1)
            }
            Some(Err(())) => Err(StandardInputError::Failed("closed".to_owned())),
            None => pending().await,
        }
    }
}

/// A [`StandardInput`] whose host has already closed its end.
struct ClosedInput;

#[async_trait::async_trait(?Send)]
impl StandardInput for ClosedInput {
    async fn read(&mut self, _buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        Ok(0)
    }
}

/// A [`StandardInput`] whose host never writes and never closes.
struct PendingInput;

#[async_trait::async_trait(?Send)]
impl StandardInput for PendingInput {
    async fn read(&mut self, _buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        pending().await
    }
}

#[test]
fn a_release_byte_updates_state_without_resolving_the_watchdog() {
    let state = WatchdogState::default();
    let mut input = ScriptedInput::releasing_then_silent();
    let outcome = watch_host_stdin(&mut input, &state).now_or_never();

    assert!(
        outcome.is_none(),
        "a release byte keeps the watchdog reading, it does not resolve it"
    );
    assert!(state.command_released.get());
    assert!(!state.host_closed.get());
}

#[test]
fn end_of_stream_resolves_the_watchdog_as_host_closed() {
    let state = WatchdogState::default();
    let mut input = ClosedInput;

    let outcome = block_on(watch_host_stdin(&mut input, &state));

    assert!(matches!(outcome, WatchdogOutcome::HostClosed));
    assert!(state.host_closed.get());
}

#[test]
fn a_read_error_resolves_the_watchdog_as_host_closed() {
    let state = WatchdogState::default();
    let mut input = ScriptedInput {
        reads: VecDeque::from([Err(())]),
    };

    let outcome = block_on(watch_host_stdin(&mut input, &state));

    assert!(matches!(outcome, WatchdogOutcome::HostClosed));
    assert!(state.host_closed.get());
}

#[test]
fn accept_marker_rejects_a_marker_that_does_not_apply_to_the_current_phase() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let clock = FixedClock::new();
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let listener = PendingListener;
    let seams = LauncherControlSeams {
        listener: &listener,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let config = config_with_queued_command();
    let mut phase = ControlPhase::AwaitingShell;
    let mut child = ScriptedChild::never_exits(1);
    let mut output = RecordingOutput::default();
    let state = WatchdogState::default();
    let mut watchdog_input = PendingInput;
    let watchdog = pin!(watch_host_stdin(&mut watchdog_input, &state));

    let accepted = block_on(accept_marker(
        &seams,
        &config,
        &mut phase,
        MarkerKind::CommandStarted,
        LauncherControlRuntime {
            child: &mut child,
            output: &mut output,
            watchdog,
            state: &state,
        },
    ));

    assert_eq!(Ok(false), accepted);
    assert_eq!(ControlPhase::AwaitingShell, phase);
    assert!(output.written.is_empty());
}

#[test]
fn accept_marker_shell_ready_writes_the_control_frame_and_advances_the_phase() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let clock = FixedClock::new();
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let listener = PendingListener;
    let seams = LauncherControlSeams {
        listener: &listener,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let config = config_with_queued_command();
    let mut phase = ControlPhase::AwaitingShell;
    let mut child = ScriptedChild::never_exits(1);
    let mut output = RecordingOutput::default();
    let state = WatchdogState::default();
    let mut watchdog_input = PendingInput;
    let watchdog = pin!(watch_host_stdin(&mut watchdog_input, &state));

    let accepted = block_on(accept_marker(
        &seams,
        &config,
        &mut phase,
        MarkerKind::ShellReady,
        LauncherControlRuntime {
            child: &mut child,
            output: &mut output,
            watchdog,
            state: &state,
        },
    ));

    assert_eq!(Ok(true), accepted);
    assert_eq!(ControlPhase::ShellReady, phase);
    assert_eq!(
        vec![ControlKind::ShellReady as u8, 0x92, 0x10, 0x00, 0x00],
        output.written
    );
}

#[test]
fn accept_marker_command_started_waits_for_release_then_advances() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let clock = FixedClock::new();
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let listener = PendingListener;
    let seams = LauncherControlSeams {
        listener: &listener,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let config = config_with_queued_command();
    let mut phase = ControlPhase::ShellReady;
    let mut child = ScriptedChild::never_exits(1);
    let mut output = RecordingOutput::default();
    let state = WatchdogState::default();
    let mut watchdog_input = ScriptedInput::releasing_then_silent();
    let watchdog = pin!(watch_host_stdin(&mut watchdog_input, &state));

    let accepted = block_on(accept_marker(
        &seams,
        &config,
        &mut phase,
        MarkerKind::CommandStarted,
        LauncherControlRuntime {
            child: &mut child,
            output: &mut output,
            watchdog,
            state: &state,
        },
    ));

    assert_eq!(Ok(true), accepted);
    assert_eq!(ControlPhase::CommandStarted, phase);
    assert!(state.command_released.get());
    assert!(!child.terminated());
    assert_eq!(
        vec![ControlKind::CommandStarted as u8, 0x92, 0x10, 0x00, 0x00],
        output.written
    );
}

#[test]
fn accept_marker_command_started_terminates_the_child_when_the_host_closes_first() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let clock = FixedClock::new();
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let listener = PendingListener;
    let seams = LauncherControlSeams {
        listener: &listener,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let config = config_with_queued_command();
    let mut phase = ControlPhase::ShellReady;
    let mut child = ScriptedChild::never_exits(1);
    let mut output = RecordingOutput::default();
    let state = WatchdogState::default();
    let mut watchdog_input = ClosedInput;
    let watchdog = pin!(watch_host_stdin(&mut watchdog_input, &state));

    let accepted = block_on(accept_marker(
        &seams,
        &config,
        &mut phase,
        MarkerKind::CommandStarted,
        LauncherControlRuntime {
            child: &mut child,
            output: &mut output,
            watchdog,
            state: &state,
        },
    ));

    assert_eq!(Err(LauncherControlFailed), accepted);
    assert_eq!(
        ControlPhase::ShellReady,
        phase,
        "the phase must not advance past a marker whose release was never confirmed"
    );
    assert!(child.terminated());
    assert!(state.host_closed.get());
}

#[test]
fn run_launcher_control_completes_the_handshake_when_no_command_is_queued() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let clock = FixedClock::new();
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let listener = QueuedListener::new(vec![ScriptedConnection { frame: frame(1) }]);
    let seams = LauncherControlSeams {
        listener: &listener,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let config = config_with_no_command();
    let mut child = ScriptedChild::never_exits(4321);
    let mut output = RecordingOutput::default();
    let mut stdin = PendingInput;

    let result = block_on(run_launcher_control(
        &seams,
        &config,
        &mut child,
        &mut output,
        &mut stdin,
    ));

    let outcome = result.expect("no marker frame ever races the child or the host");
    assert_eq!(ControlPhase::ShellReady, outcome.phase);
    assert!(outcome.watcher_term.is_none());
    assert!(!child.terminated());
}

#[test]
fn run_launcher_control_reports_the_childs_term_when_it_exits_before_any_marker() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let clock = FixedClock::new();
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let listener = PendingListener;
    let seams = LauncherControlSeams {
        listener: &listener,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let config = config_with_queued_command();
    let mut child = ScriptedChild::already_exited(1234, ForegroundTerm::Signaled(9));
    let mut output = RecordingOutput::default();
    let mut stdin = PendingInput;

    let result = block_on(run_launcher_control(
        &seams,
        &config,
        &mut child,
        &mut output,
        &mut stdin,
    ));

    let outcome = result.expect("a child that already exited is not a failed handshake");
    assert_eq!(ControlPhase::AwaitingShell, outcome.phase);
    assert_eq!(Some(Ok(ForegroundTerm::Signaled(9))), outcome.watcher_term);
}

#[test]
fn run_launcher_control_terminates_the_child_and_fails_when_the_host_closes_stdin_first() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let clock = FixedClock::new();
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let listener = PendingListener;
    let seams = LauncherControlSeams {
        listener: &listener,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let config = config_with_queued_command();
    let mut child = ScriptedChild::never_exits(1234);
    let mut output = RecordingOutput::default();
    let mut stdin = ClosedInput;

    let result = block_on(run_launcher_control(
        &seams,
        &config,
        &mut child,
        &mut output,
        &mut stdin,
    ));

    assert_eq!(Some(LauncherControlFailed), result.err());
    assert!(child.terminated());
}
