use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_file::MemoryPrivateFiles;
use trogonai_harness_host::process::{ExitStatus, ProcessOutput};
use trogonai_harness_types::process_token::ProcessInstanceToken;

use super::*;
use crate::tmux_session::{CONTROL_NONCE_LEN, MARKER_FRAME_LEN};

const NONCE: &str = "01234567890123456789012345678901";
const WRONG_NONCE: &str = "10123456789012345678901234567890";

fn frame(nonce: &str, kind: u8) -> [u8; MARKER_FRAME_LEN] {
    let mut bytes = [0u8; MARKER_FRAME_LEN];
    bytes[..CONTROL_NONCE_LEN].copy_from_slice(nonce.as_bytes());
    bytes[CONTROL_NONCE_LEN] = kind;
    bytes
}

fn sample_config() -> LauncherConfig {
    LauncherConfig {
        argv: vec!["tmux".to_owned()],
        cwd: "/home/trogonai".to_owned(),
        control_path: "/run/trogonai/control.sock".to_owned(),
        control_nonce: NONCE.to_owned(),
        bootstrap_path: "/var/lib/trogonai/bootstrap".to_owned(),
        bootstrap: "#!/bin/sh\n".to_owned(),
        command_path: None,
        command: None,
        interactive_source: Some("login shell".to_owned()),
        tmux_socket: "/run/trogonai/tmux.sock".to_owned(),
        tmux_target: "trogonai-0123456789abcdef0123456789abcdef:terminal.0".to_owned(),
        lifecycle_path: "/var/lib/trogonai/lifecycle.bin".to_owned(),
        shell_identity_path: "/var/lib/trogonai/shell-identity.json".to_owned(),
        manifest_ready_path: "/var/lib/trogonai/manifest-ready".to_owned(),
        release_path: "/var/lib/trogonai/release".to_owned(),
        command_release_path: "/var/lib/trogonai/command-release".to_owned(),
    }
}

fn seams<'a>(
    files: &'a MemoryFileSystem,
    private_files: &'a MemoryPrivateFiles,
    processes: &'a dyn BackgroundProcesses,
    timer: &'a FixedTimer,
) -> FileSeams<'a> {
    FileSeams {
        files,
        private_files,
        processes,
        timer,
    }
}

struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

fn working_token() -> ProcessInstanceToken {
    "macos:0123456789abcdef0123456789abcdef:1700000000:1"
        .parse()
        .expect("a well-formed token")
}

struct Scripted {
    replies: Mutex<VecDeque<Result<ProcessOutput, ProcessError>>>,
    commands: Mutex<Vec<Command>>,
}

impl Scripted {
    fn new(replies: Vec<Result<ProcessOutput, ProcessError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            commands: Mutex::new(Vec::new()),
        }
    }

    fn ended(status: ExitStatus) -> Result<ProcessOutput, ProcessError> {
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }

    fn commands_run(&self) -> Vec<Command> {
        self.commands.lock().expect("never poisoned").clone()
    }
}

#[async_trait]
impl ProcessSpawn for Scripted {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.commands.lock().expect("never poisoned").push(command);
        self.replies
            .lock()
            .expect("never poisoned")
            .pop_front()
            .unwrap_or_else(|| Err(ProcessError::SpawnFailed("the script ran out".to_owned())))
    }
}

#[test]
fn write_tmux_buffer_loads_then_pastes_on_success() {
    let processes = Scripted::new(vec![
        Scripted::ended(ExitStatus::Code(0)),
        Scripted::ended(ExitStatus::Code(0)),
    ]);

    let result = block_on(write_tmux_buffer(
        &processes,
        "/run/trogonai/tmux.sock",
        "trogonai-session:0.0",
        "startup",
        b"echo hi\n",
        true,
    ));

    assert!(result.is_ok());
    let commands = processes.commands_run();
    assert_eq!(2, commands.len());
    assert_eq!(Some(b"echo hi\n".to_vec()), commands[0].stdin);
    assert!(commands[0].args.contains(&"load-buffer".to_owned()));
    assert!(commands[1].args.contains(&"paste-buffer".to_owned()));
    assert!(commands[1].args.contains(&"-p".to_owned()));
}

#[test]
fn write_tmux_buffer_reports_unavailable_when_tmux_is_not_found() {
    let processes = Scripted::new(vec![Err(ProcessError::NotFound("tmux".to_owned()))]);

    let result = block_on(write_tmux_buffer(
        &processes,
        "/run/trogonai/tmux.sock",
        "trogonai-session:0.0",
        "startup",
        b"echo hi\n",
        false,
    ));

    assert!(matches!(
        result,
        Err(WriteTmuxBufferError::Command(TmuxCommandError::Unavailable(_)))
    ));
}

#[test]
fn write_tmux_buffer_fails_when_the_load_exits_nonzero() {
    let processes = Scripted::new(vec![Scripted::ended(ExitStatus::Code(1))]);

    let result = block_on(write_tmux_buffer(
        &processes,
        "/run/trogonai/tmux.sock",
        "trogonai-session:0.0",
        "startup",
        b"echo hi\n",
        false,
    ));

    assert!(matches!(
        result,
        Err(WriteTmuxBufferError::Command(TmuxCommandError::Failed(_)))
    ));
    assert_eq!(1, processes.commands_run().len());
}

#[test]
fn write_tmux_buffer_deletes_the_buffer_when_the_paste_fails() {
    let processes = Scripted::new(vec![
        Scripted::ended(ExitStatus::Code(0)),
        Scripted::ended(ExitStatus::Code(1)),
        Scripted::ended(ExitStatus::Code(0)),
    ]);

    let result = block_on(write_tmux_buffer(
        &processes,
        "/run/trogonai/tmux.sock",
        "trogonai-session:0.0",
        "startup",
        b"echo hi\n",
        false,
    ));

    assert!(matches!(
        result,
        Err(WriteTmuxBufferError::Command(TmuxCommandError::Failed(_)))
    ));
    let commands = processes.commands_run();
    assert_eq!(3, commands.len());
    assert!(commands[2].args.contains(&"delete-buffer".to_owned()));
}

#[test]
fn decode_marker_frame_reads_a_matching_shell_ready_frame() {
    assert_eq!(
        Some(MarkerKind::ShellReady),
        decode_marker_frame(&frame(NONCE, 1), NONCE)
    );
}

#[test]
fn decode_marker_frame_reads_a_matching_command_started_frame() {
    assert_eq!(
        Some(MarkerKind::CommandStarted),
        decode_marker_frame(&frame(NONCE, 2), NONCE)
    );
}

#[test]
fn decode_marker_frame_rejects_a_mismatched_nonce() {
    assert_eq!(None, decode_marker_frame(&frame(NONCE, 1), "not-the-nonce"));
}

#[test]
fn decode_marker_frame_rejects_an_unknown_kind_byte() {
    assert_eq!(None, decode_marker_frame(&frame(NONCE, 9), NONCE));
}

#[test]
fn accept_marker_records_a_ready_shell_and_advances_the_phase() {
    let files = MemoryFileSystem::new().with_file("/var/lib/trogonai/bootstrap", "#!/bin/sh\n");
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();

    let outcome = block_on(accept_marker(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &sample_config(),
        4242,
        ControlPhase::AwaitingShell,
        MarkerKind::ShellReady,
        &cancel,
    ))
    .expect("recording a ready shell succeeds");

    assert_eq!(AcceptOutcome::Advanced(ControlPhase::ShellReady), outcome);
    assert!(!block_on(files.exists(Path::new("/var/lib/trogonai/bootstrap"))));
    assert!(
        private_files
            .written(Path::new("/var/lib/trogonai/shell-identity.json"))
            .is_some()
    );
    assert!(
        private_files
            .written(Path::new("/var/lib/trogonai/lifecycle.bin"))
            .is_some()
    );
}

#[test]
fn accept_marker_rejects_shell_ready_outside_the_awaiting_phase() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();

    let outcome = block_on(accept_marker(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &sample_config(),
        4242,
        ControlPhase::ShellReady,
        MarkerKind::ShellReady,
        &cancel,
    ))
    .expect("a rejection is not an error");

    assert_eq!(AcceptOutcome::Rejected, outcome);
}

#[test]
fn accept_marker_reports_the_shell_identity_error() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Err(BackgroundProcessError::SpawnFailed));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();

    let result = block_on(accept_marker(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &sample_config(),
        4242,
        ControlPhase::AwaitingShell,
        MarkerKind::ShellReady,
        &cancel,
    ));

    assert!(matches!(result, Err(AcceptMarkerError::ShellIdentity(_))));
}

#[test]
fn accept_marker_rejects_command_started_with_no_queued_command() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();

    let outcome = block_on(accept_marker(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &sample_config(),
        4242,
        ControlPhase::ShellReady,
        MarkerKind::CommandStarted,
        &cancel,
    ))
    .expect("a rejection is not an error");

    assert_eq!(AcceptOutcome::Rejected, outcome);
}

#[test]
fn accept_marker_rejects_command_started_before_the_shell_is_ready() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let mut config = sample_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());

    let outcome = block_on(accept_marker(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &config,
        4242,
        ControlPhase::AwaitingShell,
        MarkerKind::CommandStarted,
        &cancel,
    ))
    .expect("a rejection is not an error");

    assert_eq!(AcceptOutcome::Rejected, outcome);
}

#[test]
fn accept_marker_records_a_started_command_once_it_is_released() {
    let mut config = sample_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    let files = MemoryFileSystem::new()
        .with_file("/var/lib/trogonai/command", "")
        .with_file(config.command_release_path.as_str(), "");
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();

    let outcome = block_on(accept_marker(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &config,
        4242,
        ControlPhase::ShellReady,
        MarkerKind::CommandStarted,
        &cancel,
    ))
    .expect("the release signal is already there");

    assert_eq!(AcceptOutcome::Advanced(ControlPhase::CommandStarted), outcome);
    assert!(!block_on(files.exists(Path::new("/var/lib/trogonai/command"))));
}

#[test]
fn accept_marker_reports_a_cancelled_wait_for_the_command_release() {
    let mut config = sample_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    let files = MemoryFileSystem::new().with_file("/var/lib/trogonai/command", "");
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = block_on(accept_marker(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &config,
        4242,
        ControlPhase::ShellReady,
        MarkerKind::CommandStarted,
        &cancel,
    ));

    assert!(matches!(
        result,
        Err(AcceptMarkerError::Signal(WaitForSignalError::Cancelled(_)))
    ));
}

#[test]
fn handle_marker_frame_closes_on_a_mismatched_nonce() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let mut phase = ControlPhase::AwaitingShell;

    let outcome = block_on(handle_marker_frame(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &sample_config(),
        4242,
        &mut phase,
        &frame(WRONG_NONCE, 1),
        &cancel,
    ))
    .expect("a bad frame is not an error");

    assert_eq!(FrameOutcome::Closed, outcome);
    assert_eq!(ControlPhase::AwaitingShell, phase);
}

#[test]
fn handle_marker_frame_finishes_when_no_command_is_queued() {
    let files = MemoryFileSystem::new().with_file("/var/lib/trogonai/bootstrap", "#!/bin/sh\n");
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let mut phase = ControlPhase::AwaitingShell;
    let config = sample_config();

    let outcome = block_on(handle_marker_frame(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &config,
        4242,
        &mut phase,
        &frame(NONCE, 1),
        &cancel,
    ))
    .expect("a shell ready frame is accepted");

    assert_eq!(FrameOutcome::Acknowledged { finished: true }, outcome);
    assert_eq!(ControlPhase::ShellReady, phase);
}

#[test]
fn handle_marker_frame_does_not_finish_when_a_command_is_still_queued() {
    let files = MemoryFileSystem::new().with_file("/var/lib/trogonai/bootstrap", "#!/bin/sh\n");
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let mut phase = ControlPhase::AwaitingShell;
    let mut config = sample_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());

    let outcome = block_on(handle_marker_frame(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &config,
        4242,
        &mut phase,
        &frame(NONCE, 1),
        &cancel,
    ))
    .expect("a shell ready frame is accepted");

    assert_eq!(FrameOutcome::Acknowledged { finished: false }, outcome);
    assert_eq!(ControlPhase::ShellReady, phase);
}

#[test]
fn handle_marker_frame_finishes_once_the_command_starts() {
    let mut config = sample_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    let files = MemoryFileSystem::new()
        .with_file("/var/lib/trogonai/command", "")
        .with_file(config.command_release_path.as_str(), "");
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let mut phase = ControlPhase::ShellReady;

    let outcome = block_on(handle_marker_frame(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &config,
        4242,
        &mut phase,
        &frame(NONCE, 2),
        &cancel,
    ))
    .expect("a command started frame is accepted");

    assert_eq!(FrameOutcome::Acknowledged { finished: true }, outcome);
    assert_eq!(ControlPhase::CommandStarted, phase);
}

#[test]
fn handle_marker_frame_closes_a_frame_the_phase_does_not_accept() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(working_token()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let mut phase = ControlPhase::AwaitingShell;

    let outcome = block_on(handle_marker_frame(
        &seams,
        &clock,
        &trogonai_harness_host::NoEnvironment,
        &sample_config(),
        4242,
        &mut phase,
        &frame(NONCE, 2),
        &cancel,
    ))
    .expect("a rejected frame is not an error");

    assert_eq!(FrameOutcome::Closed, outcome);
    assert_eq!(ControlPhase::AwaitingShell, phase);
}
