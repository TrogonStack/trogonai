use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::NoEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_file::MemoryPrivateFiles;
use trogonai_harness_host::private_listener::NoPrivateListeners;
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::process::{Command, ExitStatus, ProcessError, ProcessOutput};
use trogonai_harness_types::process_token::ProcessInstanceToken;

use super::*;

const IDENTITY: &str = "0123456789abcdef0123456789abcdef";

fn paths() -> Paths {
    Paths::init("/var/lib/trogonai", "/run/trogonai", IDENTITY).expect("a well-formed identity")
}

fn dimensions() -> Dimensions {
    Dimensions::new(24, 80).expect("well-formed dimensions")
}

fn manifest() -> ManifestWire {
    ManifestWire {
        schema_version: 1,
        backend_identity: IDENTITY.to_owned(),
        session_name: paths().session_name,
        pane_id: "%1".to_owned(),
        pane_pid: "4242".to_owned(),
        pane_process_token: "macos:0123456789abcdef0123456789abcdef:1700000000:1".to_owned(),
    }
}

fn backend(manifest: ManifestWire, pane_dead: bool) -> Backend {
    Backend {
        backend_identity: IDENTITY.to_owned(),
        executable: "/usr/bin/trogonai".to_owned(),
        paths: paths(),
        manifest,
        capture_server: None,
        pane_dead,
    }
}

struct Scripted {
    replies: Mutex<VecDeque<Result<ProcessOutput, ProcessError>>>,
}

impl Scripted {
    fn new(replies: Vec<Result<ProcessOutput, ProcessError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
        }
    }

    fn wrote(stdout: &str) -> Result<ProcessOutput, ProcessError> {
        Self::ended(ExitStatus::Code(0), stdout)
    }

    fn ended(status: ExitStatus, stdout: &str) -> Result<ProcessOutput, ProcessError> {
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status,
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }
}

#[async_trait]
impl ProcessSpawn for Scripted {
    async fn run(&self, _command: Command) -> Result<ProcessOutput, ProcessError> {
        self.replies
            .lock()
            .expect("not poisoned")
            .pop_front()
            .unwrap_or_else(|| Err(ProcessError::SpawnFailed("the script ran out".to_owned())))
    }
}

struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

fn empty_roots() -> MemoryPrivateRoots {
    MemoryPrivateRoots::new()
}

struct Fixture {
    files: MemoryFileSystem,
    private_files: MemoryPrivateFiles,
    processes: Scripted,
    background_processes: Capturing,
    roots: MemoryPrivateRoots,
    listeners: NoPrivateListeners,
    clock: FixedClock,
    timer: FixedTimer,
    environment: NoEnvironment,
    tracer: Arc<Tracer>,
}

impl Fixture {
    fn new(processes: Scripted) -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            files: MemoryFileSystem::new(),
            private_files: MemoryPrivateFiles::new(),
            processes,
            background_processes: Capturing(Err(BackgroundProcessError::Unsupported)),
            roots: empty_roots(),
            listeners: NoPrivateListeners,
            clock,
            timer,
            environment: NoEnvironment,
            tracer: Arc::new(Tracer::new(Arc::new(FixedClock::new()))),
        }
    }

    fn seams(&self) -> BackendSeams<'_> {
        BackendSeams {
            files: &self.files,
            private_files: &self.private_files,
            processes: &self.processes,
            background_processes: &self.background_processes,
            roots: &self.roots,
            listeners: &self.listeners,
            clock: &self.clock,
            timer: &self.timer,
            environment: &self.environment,
            tracer: &self.tracer,
        }
    }
}

#[test]
fn releasing_the_launcher_writes_the_release_signal_file() {
    let fixture = Fixture::new(Scripted::new(vec![]));
    let backend = backend(manifest(), false);
    block_on(backend.release(&fixture.seams())).expect("the signal file is writable");
    assert_eq!(
        Some(b"1".to_vec()),
        fixture.private_files.written(Path::new(&backend.paths.release))
    );
}

#[test]
fn releasing_a_queued_command_writes_the_command_release_signal_file() {
    let fixture = Fixture::new(Scripted::new(vec![]));
    let backend = backend(manifest(), false);
    block_on(backend.release_command(&fixture.seams())).expect("the signal file is writable");
    assert_eq!(
        Some(b"1".to_vec()),
        fixture.private_files.written(Path::new(&backend.paths.command_release))
    );
}

#[test]
fn writing_loads_a_named_buffer_and_pastes_it_into_the_target() {
    let fixture = Fixture::new(Scripted::new(vec![Scripted::wrote(""), Scripted::wrote("")]));
    let backend = backend(manifest(), false);
    block_on(backend.write(&fixture.seams(), b"hello", true)).expect("both invocations run");
}

#[test]
fn resizing_runs_resize_window_with_the_new_dimensions() {
    let fixture = Fixture::new(Scripted::new(vec![Scripted::wrote("")]));
    let backend = backend(manifest(), false);
    block_on(backend.resize(&fixture.seams(), dimensions())).expect("the invocation runs");
}

#[test]
fn a_pane_recorded_dead_reports_itself_dead() {
    assert!(backend(manifest(), true).pane_is_dead());
}

#[test]
fn a_pane_not_recorded_dead_reports_itself_alive() {
    assert!(!backend(manifest(), false).pane_is_dead());
}

#[test]
fn cleanup_checked_forwards_the_backends_own_manifest_as_evidence() {
    // No socket registered in the empty `MemoryPrivateRoots`: both
    // `owned_session_present` and `require_session_absent` resolve from
    // `private_socket_exists` alone, without ever running `tmux`.
    let mut fixture = Fixture::new(Scripted::new(vec![]));
    // The manifest's saved pane process must be confirmed gone before
    // cleanup can call the namespace absent.
    fixture.background_processes = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let backend = backend(manifest(), false);
    let result = block_on(backend.cleanup_checked(&fixture.seams()));
    assert!(result.is_ok());
}

#[test]
fn a_shell_identity_file_that_does_not_exist_is_reported_as_recovery_missing() {
    let fixture = Fixture::new(Scripted::new(vec![]));
    let backend = backend(manifest(), false);
    let result = block_on(backend.shell_identity(&fixture.seams()));
    assert!(matches!(result, Err(ShellIdentityError::Missing(_))));
}

#[test]
fn recovering_with_no_manifest_on_disk_fails_before_touching_tmux() {
    let fixture = Fixture::new(Scripted::new(vec![Scripted::wrote("tmux 3.2\n")]));
    let result = block_on(Backend::recover(
        &fixture.seams(),
        "/var/lib/trogonai",
        "/run/trogonai",
        IDENTITY,
        "/usr/bin/trogonai",
    ));
    assert!(matches!(result, Err(RecoverTmuxBackendError::Manifest(_))));
}

#[test]
fn a_capture_never_started_cannot_be_accepted() {
    let fixture = Fixture::new(Scripted::new(vec![]));
    let mut backend = backend(manifest(), false);
    let result = block_on(backend.accept_capture(&fixture.seams()));
    assert!(matches!(result, Err(AcceptCaptureError::NotStarted(_))));
}

#[test]
fn beginning_a_capture_reports_the_hosts_refusal_to_bind_local_sockets() {
    let fixture = Fixture::new(Scripted::new(vec![]));
    let mut backend = backend(manifest(), false);
    let result = block_on(backend.begin_capture(&fixture.seams()));
    assert!(matches!(
        result,
        Err(BeginCaptureError::Bind(PrivateListenerError::Unsupported))
    ));
}

#[test]
fn cleanup_owned_namespace_is_silent_when_nothing_is_there_to_recover() {
    let fixture = Fixture::new(Scripted::new(vec![]));
    block_on(cleanup_owned_namespace(
        &fixture.seams(),
        "/var/lib/trogonai",
        "/run/trogonai",
        IDENTITY,
    ));
}
