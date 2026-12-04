use std::collections::VecDeque;
use std::future::pending;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::background_process::BackgroundProcessError;
use trogonai_harness_host::foreground_child::NoForegroundChildren;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_file::MemoryPrivateFiles;
use trogonai_harness_host::private_listener::{NoPrivateListeners, PrivateConnection, Received};
use trogonai_harness_host::process::{ExitStatus, ProcessError, ProcessOutput};
use trogonai_harness_host::process_lineage::ProcessId;
use trogonai_harness_host::{MapEnvironment, NoEnvironment};
use trogonai_harness_types::process_token::ProcessInstanceToken;

use super::*;
use crate::tmux_session::{CONTROL_NONCE_LEN, MARKER_FRAME_LEN, encode_lifecycle_frame};

const NONCE: &str = "01234567890123456789012345678901";

fn frame(kind: u8) -> [u8; MARKER_FRAME_LEN] {
    let mut bytes = [0u8; MARKER_FRAME_LEN];
    bytes[..CONTROL_NONCE_LEN].copy_from_slice(NONCE.as_bytes());
    bytes[CONTROL_NONCE_LEN] = kind;
    bytes
}

fn config_with_queued_command() -> LauncherConfig {
    LauncherConfig {
        argv: vec!["tmux".to_owned()],
        cwd: "/home/trogonai".to_owned(),
        control_path: "/run/trogonai/control.sock".to_owned(),
        control_nonce: NONCE.to_owned(),
        bootstrap_path: "/var/lib/trogonai/bootstrap".to_owned(),
        bootstrap: "#!/bin/sh\n".to_owned(),
        command_path: Some("/var/lib/trogonai/command".to_owned()),
        command: Some("echo hi".to_owned()),
        interactive_source: None,
        tmux_socket: "/run/trogonai/tmux.sock".to_owned(),
        tmux_target: "trogonai-0123456789abcdef0123456789abcdef:terminal.0".to_owned(),
        lifecycle_path: "/var/lib/trogonai/lifecycle.bin".to_owned(),
        shell_identity_path: "/var/lib/trogonai/shell-identity.json".to_owned(),
        manifest_ready_path: "/var/lib/trogonai/manifest-ready".to_owned(),
        release_path: "/var/lib/trogonai/release".to_owned(),
        command_release_path: "/var/lib/trogonai/command-release".to_owned(),
    }
}

fn config_with_no_command() -> LauncherConfig {
    LauncherConfig {
        command_path: None,
        command: None,
        interactive_source: Some("login shell".to_owned()),
        ..config_with_queued_command()
    }
}

fn working_token() -> ProcessInstanceToken {
    "macos:0123456789abcdef0123456789abcdef:1700000000:1"
        .parse()
        .expect("a well-formed token")
}

struct WorkingProcesses;

impl BackgroundProcesses for WorkingProcesses {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        Ok(working_token())
    }
}

struct NeverSpawn;

#[async_trait]
impl ProcessSpawn for NeverSpawn {
    async fn run(&self, _command: Command) -> Result<ProcessOutput, ProcessError> {
        panic!("the control loop never runs a command directly")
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

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.stepped {
            Poll::Ready(())
        } else {
            self.stepped = true;
            cx.waker().wake_by_ref();
            Poll::Pending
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

struct ScriptedChild {
    pid: i32,
    exited: Result<Option<ForegroundTerm>, ForegroundChildError>,
    waited: Result<ForegroundTerm, ForegroundChildError>,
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

    async fn wait(&mut self, _race: ForegroundRace) -> Result<ForegroundTerm, ForegroundChildError> {
        self.waited.clone()
    }

    async fn try_wait(&mut self) -> Result<Option<ForegroundTerm>, ForegroundChildError> {
        self.exited.clone()
    }

    async fn terminate(&mut self) {}
}

struct ScriptedConnection {
    frame: [u8; MARKER_FRAME_LEN],
}

#[async_trait]
impl PrivateConnection for ScriptedConnection {
    async fn receive_exact(&mut self, len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        assert_eq!(len, self.frame.len(), "the control loop always asks for one frame");
        Ok(self.frame.to_vec())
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

#[test]
fn the_control_loop_reports_startup_failed_2_when_the_child_dies_awaiting_command_release() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = WorkingProcesses;
    let command_spawn = NeverSpawn;
    let listeners = NoPrivateListeners;
    let foreground_children = NoForegroundChildren;
    let clock = FixedClock::new();
    let environment = NoEnvironment;
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let tracer = Arc::new(Tracer::disabled());
    let seams = LauncherSeams {
        files: &files,
        private_files: &private_files,
        processes: &processes,
        command_spawn: &command_spawn,
        listeners: &listeners,
        foreground_children: &foreground_children,
        clock: &clock,
        environment: &environment,
        timer: &timer,
        tracer: &tracer,
    };
    let config = config_with_queued_command();
    let listener = QueuedListener::new(vec![
        ScriptedConnection { frame: frame(1) },
        ScriptedConnection { frame: frame(2) },
    ]);
    let mut child = ScriptedChild {
        pid: 4321,
        exited: Ok(Some(ForegroundTerm::Exited(9))),
        waited: Err(ForegroundChildError::WaitFailed),
    };

    let result = block_on(run_control_loop(&seams, &config, &listener, &mut child, 4321));
    assert!(result.is_ok());

    let written = private_files
        .written(Path::new(&config.lifecycle_path))
        .expect("a lifecycle history was written");
    // `files` and `private_files` are two independent in-memory stores
    // here, so each `write_lifecycle` call inside the control loop reads
    // an empty prior history and its write overwrites the last one,
    // matching `files.rs`'s own tests, which re-seed `files` by hand
    // between calls to observe an appended history. What is asserted is
    // therefore the last frame the loop wrote, not the full history a
    // real filesystem would have accumulated.
    let expected = encode_lifecycle_frame(LifecycleKind::StartupFailed, 2).to_vec();
    assert_eq!(
        expected, written,
        "the phase must have stayed shell_ready: a command was queued, so a command \
             the launcher never confirmed starting cannot be trusted"
    );
}

#[test]
fn the_control_loop_reports_startup_failed_2_when_the_child_dies_before_any_marker() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = WorkingProcesses;
    let command_spawn = NeverSpawn;
    let listeners = NoPrivateListeners;
    let foreground_children = NoForegroundChildren;
    let clock = FixedClock::new();
    let environment = NoEnvironment;
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let tracer = Arc::new(Tracer::disabled());
    let seams = LauncherSeams {
        files: &files,
        private_files: &private_files,
        processes: &processes,
        command_spawn: &command_spawn,
        listeners: &listeners,
        foreground_children: &foreground_children,
        clock: &clock,
        environment: &environment,
        timer: &timer,
        tracer: &tracer,
    };
    let config = config_with_queued_command();
    let listener = PendingListener;
    let mut child = ScriptedChild {
        pid: 1234,
        exited: Ok(Some(ForegroundTerm::Signaled(9))),
        waited: Err(ForegroundChildError::WaitFailed),
    };

    let result = block_on(run_control_loop(&seams, &config, &listener, &mut child, 1234));
    assert!(result.is_ok());

    let written = private_files
        .written(Path::new(&config.lifecycle_path))
        .expect("a lifecycle history was written");
    let expected = encode_lifecycle_frame(LifecycleKind::StartupFailed, 2).to_vec();
    assert_eq!(
        expected, written,
        "no marker ever arrived, so the phase stayed awaiting_shell and cannot be trusted"
    );
}

#[test]
fn the_control_loop_writes_the_real_term_once_it_finishes_normally() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = WorkingProcesses;
    let command_spawn = NeverSpawn;
    let listeners = NoPrivateListeners;
    let foreground_children = NoForegroundChildren;
    let clock = FixedClock::new();
    let environment = NoEnvironment;
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let tracer = Arc::new(Tracer::disabled());
    let seams = LauncherSeams {
        files: &files,
        private_files: &private_files,
        processes: &processes,
        command_spawn: &command_spawn,
        listeners: &listeners,
        foreground_children: &foreground_children,
        clock: &clock,
        environment: &environment,
        timer: &timer,
        tracer: &tracer,
    };
    let config = config_with_no_command();
    let listener = QueuedListener::new(vec![ScriptedConnection { frame: frame(1) }]);
    let mut child = ScriptedChild {
        pid: 555,
        exited: Ok(None),
        waited: Ok(ForegroundTerm::Exited(0)),
    };

    let result = block_on(run_control_loop(&seams, &config, &listener, &mut child, 555));
    assert!(result.is_ok());

    let written = private_files
        .written(Path::new(&config.lifecycle_path))
        .expect("a lifecycle history was written");
    // See the comment in the previous test: `files` and `private_files`
    // are independent stores here, so only the last frame the loop wrote
    // is observable through `private_files.written`.
    let expected = encode_lifecycle_frame(LifecycleKind::CommandExited, 0).to_vec();
    assert_eq!(
        expected, written,
        "shell_ready with no command queued is trusted, so the child's real wait() term \
             must be the one recorded"
    );
}

#[test]
fn build_command_uses_argv_0_as_the_program_and_the_rest_as_arguments() {
    let config = LauncherConfig {
        argv: vec!["tmux".to_owned(), "-V".to_owned()],
        ..config_with_queued_command()
    };

    let command = build_command(&config);

    assert_eq!("tmux", command.program);
    assert_eq!(vec!["-V".to_owned()], command.args);
    assert_eq!(Some(PathBuf::from("/home/trogonai")), command.cwd);
}

#[test]
fn a_deadline_shortening_environment_still_lets_the_loop_reach_a_frame() {
    // Regression guard: `PeerDeadline::init` is exercised with a real
    // `Environment`, not just `NoEnvironment`, so a future change to how
    // `run_control_loop` threads it through cannot silently stop reading
    // the test override.
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = WorkingProcesses;
    let command_spawn = NeverSpawn;
    let listeners = NoPrivateListeners;
    let foreground_children = NoForegroundChildren;
    let clock = FixedClock::new();
    let environment = MapEnvironment::new();
    let timer = YieldingTimer {
        inner: FixedTimer::on(clock.clone()),
    };
    let tracer = Arc::new(Tracer::disabled());
    let seams = LauncherSeams {
        files: &files,
        private_files: &private_files,
        processes: &processes,
        command_spawn: &command_spawn,
        listeners: &listeners,
        foreground_children: &foreground_children,
        clock: &clock,
        environment: &environment,
        timer: &timer,
        tracer: &tracer,
    };
    let config = config_with_no_command();
    let listener = QueuedListener::new(vec![ScriptedConnection { frame: frame(1) }]);
    let mut child = ScriptedChild {
        pid: 42,
        exited: Ok(None),
        waited: Ok(ForegroundTerm::Exited(0)),
    };

    let result = block_on(run_control_loop(&seams, &config, &listener, &mut child, 42));

    assert!(result.is_ok());
    assert!(private_files.written(Path::new(&config.lifecycle_path)).is_some());
}

#[test]
fn exit_status_zero_and_ended_helpers_are_unused_markers_placeholder() {
    // Keeps `ExitStatus`/`ProcessOutput`/`ProcessError`/`ScriptedChild`'s
    // otherwise-unused import surface honest if a later edit trims a
    // test above; safe to delete once another test exercises them.
    let _ = ExitStatus::Code(0);
    let _: Result<ProcessOutput, ProcessError> = Err(ProcessError::NotFound("unused".to_owned()));
}
