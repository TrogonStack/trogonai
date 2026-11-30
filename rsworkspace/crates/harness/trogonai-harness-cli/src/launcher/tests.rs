//! Unit tests for the `launcher` module.

use std::collections::VecDeque;
use std::future::{Future, pending};
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::foreground_child::ForegroundTerm;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_listener::{NoPrivateListeners, PrivateConnection, PrivateListenerError, Received};
use trogonai_harness_host::process_lineage::ProcessId;
use trogonai_harness_host::standard_input::StandardInputError;
use trogonai_harness_host::standard_output::StandardOutputError;
use trogonai_harness_host::terminal_echo::NoTerminalEcho;

use super::*;

const NONCE: [u8; 32] = [7u8; 32];

#[test]
fn process_dispatch_selects_only_the_exact_native_launcher_shape() {
    let flag = "--trogonai-internal-terminal-launcher".to_owned();
    assert!(is_requested(&["trogonai".to_owned(), flag.clone()]));
    assert!(!is_requested(&["trogonai".to_owned()]));
    assert!(!is_requested(&["trogonai".to_owned(), flag, "unexpected".to_owned()]));
}

pub fn config() -> LauncherRunConfig {
    LauncherRunConfig {
        control_path: PathBuf::from("/run/trogonai/control.sock"),
        control_nonce: NONCE,
        bootstrap_path: PathBuf::from("/var/lib/trogonai/bootstrap"),
        command_path: None,
        dimensions: TerminalSize::new(24, 80),
        command: Command::new("true"),
    }
}

/// A future that is `Pending` exactly once, then `Ready`, so a race
/// built on it gets one real yield point: adapted from
/// `trogonai_harness_terminal::native_session::run_launcher`'s own test module, needed
/// here for the same reason, [`FixedTimer::sleep`] never yields on its
/// own.
struct StepOnce {
    stepped: bool,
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

struct YieldingTimer {
    inner: FixedTimer,
}

#[async_trait]
impl Timer for YieldingTimer {
    async fn sleep(&self, duration: Duration) {
        StepOnce { stepped: false }.await;
        self.inner.sleep(duration).await;
    }
}

fn yielding_timer() -> YieldingTimer {
    YieldingTimer {
        inner: FixedTimer::on(FixedClock::new()),
    }
}

/// A [`ForegroundChild`] whose [`hand_terminal`](ForegroundChild::hand_terminal)
/// and [`resume`](ForegroundChild::resume) actually succeed or fail as
/// scripted, unlike the same-named double in
/// `trogonai_harness_terminal::native_session::run_launcher`'s own tests, which never
/// needs either because its control loop never calls them: this
/// composition does.
struct ScriptedChild {
    pid: i32,
    hand_terminal: Result<(), ForegroundChildError>,
    resume: Result<(), ForegroundChildError>,
    exited: Result<Option<ForegroundTerm>, ForegroundChildError>,
    waited: Result<ForegroundTerm, ForegroundChildError>,
    terminated: AtomicBool,
}

impl ScriptedChild {
    fn ready(pid: i32) -> Self {
        Self {
            pid,
            hand_terminal: Ok(()),
            resume: Ok(()),
            exited: Ok(None),
            waited: Ok(ForegroundTerm::Exited(0)),
            terminated: AtomicBool::new(false),
        }
    }

    fn already_exited(pid: i32, term: ForegroundTerm) -> Self {
        Self {
            exited: Ok(Some(term)),
            ..Self::ready(pid)
        }
    }

    fn refusing_handoff(pid: i32) -> Self {
        Self {
            hand_terminal: Err(ForegroundChildError::HandoffFailed),
            ..Self::ready(pid)
        }
    }

    fn terminated(&self) -> bool {
        self.terminated.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl ForegroundChild for ScriptedChild {
    fn pid(&self) -> ProcessId {
        ProcessId::new(self.pid).expect("a positive test pid")
    }

    async fn hand_terminal(&self) -> Result<(), ForegroundChildError> {
        self.hand_terminal.clone()
    }

    async fn resume(&self) -> Result<(), ForegroundChildError> {
        self.resume.clone()
    }

    async fn wait(
        &mut self,
        race: trogonai_harness_host::foreground_child::ForegroundRace,
    ) -> Result<ForegroundTerm, ForegroundChildError> {
        assert_eq!(
            ForegroundRace::ReadOrWrite,
            race,
            "native_session's launcher races the handoff on either side"
        );
        self.waited.clone()
    }

    async fn try_wait(&mut self) -> Result<Option<ForegroundTerm>, ForegroundChildError> {
        self.exited.clone()
    }

    async fn terminate(&mut self) {
        self.terminated.store(true, Ordering::Relaxed);
    }
}

struct ScriptedConnection {
    frame: Vec<u8>,
}

#[async_trait]
impl PrivateConnection for ScriptedConnection {
    async fn receive_exact(&mut self, len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        assert_eq!(len, self.frame.len(), "the control loop asks for one frame");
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
    frames: Vec<(u8, u32)>,
}

#[async_trait::async_trait(?Send)]
impl StandardOutput for RecordingOutput {
    async fn write(&mut self, bytes: &[u8]) -> Result<(), StandardOutputError> {
        assert_eq!(5, bytes.len(), "a control frame is one kind byte and a u32");
        let value = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        self.frames.push((bytes[0], value));
        Ok(())
    }
}

fn launcher_config() -> LauncherConfig {
    LauncherConfig {
        argv: vec!["/bin/sh".to_owned()],
        cwd: "/work".to_owned(),
        dimensions: trogonai_harness_terminal::render::Dimensions::new(24, 80).expect("24x80 is valid"),
        control_path: "/run/trogonai/control.sock".to_owned(),
        control_nonce: "a".repeat(32),
        bootstrap_path: "/var/lib/trogonai/bootstrap".to_owned(),
        bootstrap: "#!/bin/sh\n".to_owned(),
        command_path: None,
        command: None,
    }
}

/// A [`StandardInput`] serving `bytes` as a stream, never returning more
/// than `max_per_read` bytes from one call to [`StandardInput::read`] (or
/// however much of `buffer` fits, whichever is smaller) so a test can
/// force `read_stdin_exact`'s loop to actually loop, without the double
/// itself ever violating `read`'s own contract of never writing past the
/// buffer it was given. An exhausted stream reports end of stream, like
/// [`ClosedInput`].
struct ScriptedInput {
    bytes: VecDeque<u8>,
    max_per_read: usize,
}

impl ScriptedInput {
    fn new(bytes: Vec<u8>) -> Self {
        Self::chunked(bytes, usize::MAX)
    }

    fn chunked(bytes: Vec<u8>, max_per_read: usize) -> Self {
        Self {
            bytes: bytes.into(),
            max_per_read,
        }
    }
}

#[async_trait::async_trait(?Send)]
impl StandardInput for ScriptedInput {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        let len = buffer.len().min(self.max_per_read).min(self.bytes.len());
        for slot in &mut buffer[..len] {
            *slot = self.bytes.pop_front().expect("len already bounds this");
        }
        Ok(len)
    }
}

fn wire_bytes(config: &LauncherConfig) -> Vec<u8> {
    let json = serde_json::to_vec(config).expect("serializable");
    let mut bytes = u32::try_from(json.len())
        .expect("test payloads fit in a u32")
        .to_le_bytes()
        .to_vec();
    bytes.extend(json);
    bytes
}

#[test]
fn read_launcher_config_accepts_a_length_prefixed_payload_split_across_reads() {
    let config = launcher_config();
    let bytes = wire_bytes(&config);
    let mut stdin = ScriptedInput::chunked(bytes, 3);

    let result = block_on(read_launcher_config(&mut stdin)).expect("a valid configuration");

    assert_eq!(config, result);
}

#[test]
fn read_launcher_config_reports_truncated_when_stdin_closes_mid_length_prefix() {
    let mut stdin = ScriptedInput::new(vec![0, 1]);

    let result = block_on(read_launcher_config(&mut stdin));

    assert!(matches!(result, Err(ReadLauncherConfigError::Truncated)));
}

#[test]
fn read_launcher_config_reports_truncated_when_stdin_closes_mid_payload() {
    let config = launcher_config();
    let bytes = wire_bytes(&config);
    let mut stdin = ScriptedInput::new(bytes[..bytes.len() - 1].to_vec());

    let result = block_on(read_launcher_config(&mut stdin));

    assert!(matches!(result, Err(ReadLauncherConfigError::Truncated)));
}

#[test]
fn read_launcher_config_rejects_a_zero_length_prefix() {
    let mut stdin = ScriptedInput::new(0u32.to_le_bytes().to_vec());

    let result = block_on(read_launcher_config(&mut stdin));

    assert!(matches!(result, Err(ReadLauncherConfigError::TooLarge)));
}

#[test]
fn read_launcher_config_rejects_a_length_prefix_over_the_limit() {
    let over_limit = u32::try_from(MAX_LAUNCHER_CONFIG_BYTES + 1).expect("fits in a u32");
    let mut stdin = ScriptedInput::new(over_limit.to_le_bytes().to_vec());

    let result = block_on(read_launcher_config(&mut stdin));

    assert!(matches!(result, Err(ReadLauncherConfigError::TooLarge)));
}

#[test]
fn read_launcher_config_reports_malformed_json_as_such() {
    let mut bytes = 3u32.to_le_bytes().to_vec();
    bytes.extend(b"{{{");
    let mut stdin = ScriptedInput::new(bytes);

    let result = block_on(read_launcher_config(&mut stdin));

    assert!(matches!(result, Err(ReadLauncherConfigError::Malformed(_))));
}

#[test]
fn read_launcher_config_rejects_a_structurally_invalid_configuration() {
    let mut config = launcher_config();
    config.argv.clear();
    let mut stdin = ScriptedInput::new(wire_bytes(&config));

    let result = block_on(read_launcher_config(&mut stdin));

    assert!(matches!(result, Err(ReadLauncherConfigError::Invalid(_))));
}

#[test]
fn write_launcher_config_files_writes_the_bootstrap_and_queued_command_and_folds_the_rest() {
    let files = trogonai_harness_host::private_file::MemoryPrivateFiles::new();
    let mut config = launcher_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    config.command = Some("echo hi".to_owned());

    let run_config = block_on(write_launcher_config_files(&files, &config)).expect("both files are new");

    assert_eq!(
        Some(config.bootstrap.as_bytes().to_vec()),
        files.written(std::path::Path::new(&config.bootstrap_path))
    );
    assert_eq!(
        Some(b"echo hi".to_vec()),
        files.written(std::path::Path::new("/var/lib/trogonai/command"))
    );
    assert_eq!(PathBuf::from(&config.control_path), run_config.control_path);
    assert_eq!([b'a'; 32], run_config.control_nonce);
    assert_eq!(
        Some(PathBuf::from("/var/lib/trogonai/command")),
        run_config.command_path
    );
    assert_eq!(TerminalSize::new(24, 80), run_config.dimensions);
}

#[test]
fn write_launcher_config_files_does_not_write_a_queued_command_when_none_is_present() {
    let files = trogonai_harness_host::private_file::MemoryPrivateFiles::new();
    let config = launcher_config();

    let run_config = block_on(write_launcher_config_files(&files, &config)).expect("the bootstrap file is new");

    assert_eq!(None, run_config.command_path);
}

#[test]
fn write_launcher_config_files_propagates_a_bootstrap_write_failure() {
    let files = trogonai_harness_host::private_file::MemoryPrivateFiles::new();
    let config = launcher_config();
    block_on(write_private_launcher_file(
        &files,
        std::path::Path::new(&config.bootstrap_path),
        b"already here",
    ))
    .expect("first write");

    let result = block_on(write_launcher_config_files(&files, &config));

    assert!(result.is_err(), "a bootstrap file already there is refused");
}

struct ClosedInput;

#[async_trait::async_trait(?Send)]
impl StandardInput for ClosedInput {
    async fn read(&mut self, _buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        Ok(0)
    }
}

struct PendingInput;

#[async_trait::async_trait(?Send)]
impl StandardInput for PendingInput {
    async fn read(&mut self, _buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        pending().await
    }
}

#[test]
fn a_launcher_reports_no_frame_when_the_control_socket_cannot_be_bound() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let timer = yielding_timer();
    let seams = LauncherRunSeams {
        listeners: &NoPrivateListeners,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let mut output = RecordingOutput::default();
    let mut stdin = PendingInput;

    let result = block_on(run_launcher(&seams, &config(), &mut output, &mut stdin));

    assert!(matches!(
        result,
        Err(LauncherRunError::ControlBind(PrivateListenerError::Unsupported))
    ));
    assert!(output.frames.is_empty());
}

#[test]
fn a_prepared_launcher_propagates_a_handoff_failure_without_reporting_it() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let timer = yielding_timer();
    let seams = LauncherRunSeams {
        listeners: &NoPrivateListeners,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let listener = PendingListener;
    let mut child = ScriptedChild::refusing_handoff(4242);
    let mut output = RecordingOutput::default();
    let mut stdin = PendingInput;

    let result = block_on(run_prepared_launcher(
        &seams,
        &config(),
        &listener,
        &mut child,
        &mut output,
        &mut stdin,
    ));

    assert!(matches!(
        result,
        Err(LauncherRunError::HandoffFailed(ForegroundChildError::HandoffFailed))
    ));
    assert!(child.terminated());
    assert!(
        output.frames.is_empty(),
        "a handoff failure propagates instead of being reported as a spawn failure"
    );
}

#[test]
fn a_prepared_launcher_reports_startup_failed_when_the_child_exits_before_any_marker() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let timer = yielding_timer();
    let seams = LauncherRunSeams {
        listeners: &NoPrivateListeners,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let listener = PendingListener;
    let mut child = ScriptedChild::already_exited(4242, ForegroundTerm::Signaled(9));
    let mut output = RecordingOutput::default();
    let mut stdin = PendingInput;

    let result = block_on(run_prepared_launcher(
        &seams,
        &config(),
        &listener,
        &mut child,
        &mut output,
        &mut stdin,
    ));

    result.expect("an untrusted term is reported, not propagated as an error");
    assert_eq!(
        vec![
            (ControlKind::Prepared as u8, 0),
            (ControlKind::StartupFailed as u8, StartupFailure::ProfileFailed as u32),
        ],
        output.frames,
    );
}

#[test]
fn a_prepared_launcher_reports_startup_failed_when_the_host_closes_stdin_first() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let timer = yielding_timer();
    let seams = LauncherRunSeams {
        listeners: &NoPrivateListeners,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let listener = PendingListener;
    let mut child = ScriptedChild::ready(4242);
    let mut output = RecordingOutput::default();
    let mut stdin = ClosedInput;
    let mut config = config();
    config.command_path = Some(PathBuf::from("/var/lib/trogonai/command"));

    let result = block_on(run_prepared_launcher(
        &seams,
        &config,
        &listener,
        &mut child,
        &mut output,
        &mut stdin,
    ));

    result.expect("a failed handshake is reported, not propagated as an error");
    assert_eq!(
        vec![
            (ControlKind::Prepared as u8, 0),
            (ControlKind::StartupFailed as u8, StartupFailure::ControlFailed as u32),
        ],
        output.frames,
    );
    assert!(child.terminated());
}

#[test]
fn a_prepared_launcher_succeeds_when_the_shell_reports_ready_with_no_queued_command() {
    let files = MemoryFileSystem::new();
    let echo = NoTerminalEcho;
    let timer = yielding_timer();
    let seams = LauncherRunSeams {
        listeners: &NoPrivateListeners,
        files: &files,
        echo: &echo,
        timer: &timer,
    };
    let mut shell_ready_marker = NONCE.to_vec();
    shell_ready_marker.push(1);
    let listener = QueuedListener::new(vec![ScriptedConnection {
        frame: shell_ready_marker,
    }]);
    let mut child = ScriptedChild::ready(4242);
    let mut output = RecordingOutput::default();
    let mut stdin = PendingInput;

    let result = block_on(run_prepared_launcher(
        &seams,
        &config(),
        &listener,
        &mut child,
        &mut output,
        &mut stdin,
    ));

    result.expect("a shell ready with no queued command is a trusted terminal");
    assert_eq!(
        vec![
            (ControlKind::Prepared as u8, 0),
            (ControlKind::ShellReady as u8, 4242),
            (ControlKind::CommandExited as u8, 0),
        ],
        output.frames,
        "accept_marker reports ShellReady itself, with the child's pid as \
             its value, on top of the Prepared and StartupFailed frames this \
             composition reports, and the trusted terminal's own launched \
             command is then waited on and its term reported",
    );
    assert!(!child.terminated());
}
