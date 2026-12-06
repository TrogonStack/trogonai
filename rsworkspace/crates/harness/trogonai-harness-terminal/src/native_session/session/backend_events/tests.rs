use super::super::ResidentTerminalHandle;
use std::num::NonZeroU64;
use std::sync::Arc;

use futures_executor::block_on;
use futures_util::FutureExt;
use trogonai_harness_host::Entropy;
use trogonai_harness_host::ProcessId;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::env::NoEnvironment;
use trogonai_harness_host::fs::NoFileSystem;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedTerminalHandle};
use trogonai_harness_host::private_file::NoPrivateFiles;
use trogonai_harness_host::private_listener::NoPrivateListeners;
use trogonai_harness_host::private_root::NoPrivateRoots;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process::{Command as HostCommand, ProcessError, ProcessOutput, ProcessSpawn};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};

use super::super::*;
use super::*;
use crate::attention::ActorRole;
use crate::authority::{AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
use crate::cursor::RawCursor;

use crate::{AuthorityText, TerminalLifetime, TransportRole};

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
}

fn session_id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

struct FixedEntropy(u8);

impl Entropy for FixedEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0);
    }
}

struct AlwaysAdmits;

impl ProfileCapacity for AlwaysAdmits {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _additional_bytes: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct SilentTracker;

impl WorkTracker for SilentTracker {
    fn update(&self, _live: bool) {}
}

fn a_grant() -> AuthorityGrant {
    let principal = Principal {
        profile_user: AuthorityText::new("p").expect("well-formed text"),
        durable_session_id: session_id("r-session"),
        workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
        cwd: AuthorityText::new("/workspace").expect("well-formed text"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    };
    AuthorityGrant::new(
        principal,
        ActorRole::Human,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a well-formed grant")
}

fn writable_capability() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::Writable,
    ))
    .expect("a private directory is one trogonai will keep state in")
}

fn create_input() -> CreateInput {
    CreateInput {
        session_id: session_id("r-session"),
        host_identity: "host-1".to_string(),
        shell: "/bin/sh".to_string(),
        cwd: "/workspace".to_string(),
        command: None,
        timeout_ms: None,
        backend: Backend::Native,
        dimensions: Dimensions::new(24, 80).expect("a well-formed size"),
        persistence: StartPersistence::new(a_grant(), HolderProof::new([7u8; 32]).expect("nonzero")),
        now_ms: at(0).as_millis(),
    }
}

fn a_durable_session() -> DurableSession {
    block_on(DurableSession::create(
        writable_capability(),
        create_input(),
        Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts")
}

fn a_session(durable: DurableSession, engine: Grid, screen_available: bool) -> Session {
    Session {
        lifecycle: Lifecycle::Running,
        live_counted: false,
        start_failure: None,
        child_pid: None,
        child_token: None,
        tracker: Box::new(SilentTracker),
        output_active: false,
        boundary: BoundaryState::Idle,
        backend_detaching: false,
        durable,
        engine,
        dimensions: Dimensions::new(2, 5).expect("a small terminal"),
        screen_available,
        shell_ready_seen: false,
        tmux_lifecycle_index: 0,
        recovered_start_identity: false,
        tmux_backend: None,
        tmux_capture: None,
        native_handle: None,
        term: None,
        input_quiesced: false,
        close_committed: false,
        close_gate: Default::default(),
        backend_started: false,
        child_released: false,
        command: None,
        command_start_cursor: None,
        startup_match: None,
        startup_match_seen: false,
        last_output_ms: at(0),
    }
}

/// A [`ProcessSpawn`] that panics if called.
///
/// [`drive_native_control`]'s tests below never give a session a tmux
/// backend, and [`Session::release_command_evaluation`] (the only path
/// from `drive_native_control` that could reach a
/// [`crate::tmux_session::BackendSeams`]'s own `processes`) returns
/// `false` immediately once `tmux_backend` is `None`, without touching
/// any of that bundle's fields. This stands in for the field only
/// because the type is required, never because it is called.
struct NeverSpawn;

#[async_trait::async_trait]
impl ProcessSpawn for NeverSpawn {
    async fn run(&self, _command: HostCommand) -> Result<ProcessOutput, ProcessError> {
        unimplemented!("drive_native_control's tests give no session a tmux backend")
    }
}

/// Drives `session` against seams that touch no tmux backend.
fn drive(session: &Rc<Mutex<Session>>) {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let no_files = NoFileSystem;
    let processes = UnavailableProcesses;
    let profile = AlwaysAdmits;
    let no_private_files = NoPrivateFiles;
    let never_spawn = NeverSpawn;
    let no_roots = NoPrivateRoots;
    let no_listeners = NoPrivateListeners;
    let no_environment = NoEnvironment;
    let tracer = Arc::new(Tracer::new(Arc::new(FixedClock::new())));
    let tmux = TmuxBackendSeams {
        files: &no_files,
        private_files: &no_private_files,
        processes: &never_spawn,
        background_processes: &processes,
        roots: &no_roots,
        listeners: &no_listeners,
        clock: &clock,
        timer: &timer,
        environment: &no_environment,
        tracer: &tracer,
    };

    block_on(drive_native_control(
        session, &timer, &clock, &processes, &profile, &tmux,
    ));
}

fn a_native_session(handle: ScriptedTerminalHandle) -> Session {
    let mut session = a_session(
        a_durable_session(),
        Grid::new(80, 24).expect("a well-formed grid"),
        true,
    );
    session.native_handle = Some(ResidentTerminalHandle::new(Box::new(handle)));
    session
}

#[test]
fn control_frame_for_lifecycle_maps_every_variant_to_its_wire_kind_and_value() {
    assert_eq!(
        ControlFrame {
            kind: ControlKind::Prepared,
            value: 0
        },
        control_frame_for_lifecycle(TerminalLifecycle::Prepared)
    );
    assert_eq!(
        ControlFrame {
            kind: ControlKind::ShellReady,
            value: 7
        },
        control_frame_for_lifecycle(TerminalLifecycle::ShellReady(
            ProcessId::new(7).expect("a positive pid")
        ))
    );
    assert_eq!(
        ControlFrame {
            kind: ControlKind::CommandStarted,
            value: 7
        },
        control_frame_for_lifecycle(TerminalLifecycle::CommandStarted(
            ProcessId::new(7).expect("a positive pid")
        ))
    );
    assert_eq!(
        ControlFrame {
            kind: ControlKind::StartupFailed,
            value: 1
        },
        control_frame_for_lifecycle(TerminalLifecycle::StartupFailed(
            TerminalStartupFailure::ShellUnavailable
        ))
    );
    assert_eq!(
        ControlFrame {
            kind: ControlKind::StartupFailed,
            value: 2
        },
        control_frame_for_lifecycle(TerminalLifecycle::StartupFailed(TerminalStartupFailure::ProfileFailed))
    );
    assert_eq!(
        ControlFrame {
            kind: ControlKind::StartupFailed,
            value: 3
        },
        control_frame_for_lifecycle(TerminalLifecycle::StartupFailed(TerminalStartupFailure::ControlFailed))
    );
}

#[test]
fn a_session_with_no_native_handle_is_left_untouched() {
    let session = Rc::new(Mutex::new(a_session(
        a_durable_session(),
        Grid::new(80, 24).expect("a well-formed grid"),
        true,
    )));

    drive(&session);

    let guard = block_on(session.lock());
    assert_eq!(Lifecycle::Running, guard.lifecycle);
}

#[test]
fn drive_native_control_appends_output_bytes_then_marks_the_session_lost_once_the_stream_ends() {
    let handle = ScriptedTerminalHandle::new().saying(TerminalEvent::Output(b"hello".to_vec()));
    let session = Rc::new(Mutex::new(a_native_session(handle)));

    drive(&session);

    let mut guard = block_on(session.lock());
    assert!(
        guard
            .durable
            .contains(
                b"hello",
                RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0),
            )
            .now_or_never()
            .and_then(Result::ok)
            .unwrap_or(false)
    );
    assert_eq!(Lifecycle::Lost, guard.lifecycle);
}

#[test]
fn drive_native_control_ends_the_session_through_set_term_without_marking_it_lost() {
    let handle = ScriptedTerminalHandle::new().saying(TerminalEvent::Ended(ExitStatus::Code(0)));
    let session = Rc::new(Mutex::new(a_native_session(handle)));

    drive(&session);

    let guard = block_on(session.lock());
    assert_eq!(Lifecycle::Exited, guard.lifecycle);
    assert_eq!(Some(ExitStatus::Code(0)), guard.term);
}

#[test]
fn drive_native_control_marks_a_session_lost_once_the_stream_ends_with_no_events() {
    let handle = ScriptedTerminalHandle::new();
    let session = Rc::new(Mutex::new(a_native_session(handle)));

    drive(&session);

    let guard = block_on(session.lock());
    assert_eq!(Lifecycle::Lost, guard.lifecycle);
    assert_eq!(Some(StructuredErrorCode::SessionLost), guard.start_failure);
}
