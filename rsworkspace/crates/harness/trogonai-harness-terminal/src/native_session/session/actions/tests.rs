use std::pin::Pin;
use std::sync::Arc;
use trogonai_harness_host::cancel::CancelToken;

use futures_executor::block_on;
use trogonai_harness_host::Entropy;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedTerminalHandle};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process_lineage::NoProcessLineage;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};
use trogonai_harness_types::SessionId;

use crate::attention::ActorRole;
use crate::authority::{AuthorityGeneration, AuthorityGrant, HolderProof, Principal, ProcessOwner};
use crate::engine::Grid;
use crate::input::{NamedKey, WritePayload};
use crate::render::Dimensions;
use crate::store::Options;
use crate::store::durable_session::{CreateInput, DurableSession};
use crate::{AuthorityText, TerminalLifetime, TransportRole};

use super::super::super::work_tracker::WorkTracker;
use super::super::BoundaryState;
use super::*;
use crate::operation::{PollStep, Step, TerminalBackend};
use futures_util::FutureExt;
use futures_util::StreamExt;
use std::sync::Mutex as SyncMutex;
use trogonai_harness_host::clock::Clock;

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
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

struct CatalogAlwaysAdmits;

#[async_trait::async_trait(?Send)]
impl OwnerCatalogVerifier for CatalogAlwaysAdmits {
    async fn verify_owner_catalog_claim(
        &self,
        _claim: &crate::authority::OwnerCatalogAuthorityClaim,
    ) -> Result<(), StoreError> {
        Ok(())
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
        backend: crate::shell::Backend::Native,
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

fn a_claim() -> AuthorityClaim {
    let grant = a_grant();
    AuthorityClaim {
        principal: grant.principal().clone(),
        actor: grant.actor(),
        generation: grant.generation(),
        proof: HolderProof::new([7u8; 32]).expect("nonzero"),
        process_owner: Some(a_process_owner()),
    }
}

fn a_process_owner() -> ProcessOwner {
    ProcessOwner::new(7, "linux:0123456789abcdef0123456789abcdef:7").expect("a well-formed process owner")
}

/// Acquires the write lease `claim` is entitled to, the prerequisite
/// every `WriteIntent::Use` and `WriteIntent::Revoke` test below assumes,
/// since [`Session::write_action`] authorizes a use or a revoke against
/// whatever lease is already held rather than granting one implicitly.
fn acquire_a_write_lease(session: &mut Session, claim: &AuthorityClaim, fixture: &TmuxBackendFixture) {
    block_on(session.write_action(
        WriteIntent::Acquire,
        claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        &fixture.seams(),
        at(0),
    ))
    .expect("acquiring the write lease this claim is entitled to succeeds");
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
        backend: crate::shell::Backend::Native,
        dimensions: Dimensions::new(24, 80).expect("a well-formed size"),
        persistence: crate::request::StartPersistence::new(a_grant(), HolderProof::new([7u8; 32]).expect("nonzero")),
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

fn a_session(durable: DurableSession, lifecycle: Lifecycle) -> Session {
    Session {
        lifecycle,
        live_counted: false,
        start_failure: None,
        child_pid: None,
        child_token: None,
        tracker: Box::new(SilentTracker),
        output_active: false,
        boundary: BoundaryState::Idle,
        backend_detaching: false,
        durable,
        engine: Grid::new(5, 2).expect("a small grid"),
        dimensions: Dimensions::new(2, 5).expect("a small terminal"),
        screen_available: true,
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

/// A background-process double reporting that whatever process a
/// caller asks about is simply gone, the answer
/// [`trogonai_harness_host::background_process::UnavailableProcesses`] (which answers
/// "cannot say") cannot give: needed by the one test exercising cleanup
/// of an already-exited tmux backend, since `require_saved_pane_process_absent`
/// (tmux_session/ownership.rs) only accepts a saved pane's process as
/// confirmed gone when its token lookup reports the process missing, not
/// merely unavailable.
struct NoSuchProcess;

impl trogonai_harness_host::background_process::BackgroundProcesses for NoSuchProcess {
    fn capture_token(
        &self,
        _pid: &str,
    ) -> Result<
        trogonai_harness_types::process_token::ProcessInstanceToken,
        trogonai_harness_host::background_process::BackgroundProcessError,
    > {
        Err(trogonai_harness_host::background_process::BackgroundProcessError::ProcessNotFound)
    }
}

struct RefusingProcessSpawn;

#[async_trait::async_trait]
impl trogonai_harness_host::process::ProcessSpawn for RefusingProcessSpawn {
    async fn run(
        &self,
        _command: trogonai_harness_host::process::Command,
    ) -> Result<trogonai_harness_host::process::ProcessOutput, trogonai_harness_host::process::ProcessError> {
        Err(trogonai_harness_host::process::ProcessError::SpawnFailed(String::from(
            "this fixture never spawns",
        )))
    }
}

/// A process spawn double for the one test that exercises a tmux
/// backend's own subprocess dispatch (`TmuxBackend::resize`, which
/// genuinely runs `tmux resize-window`): succeeds unconditionally, since
/// that test is about `resize_action`'s own dispatch, not about tmux's
/// process exit behavior.
struct SucceedingProcessSpawn;

#[async_trait::async_trait]
impl trogonai_harness_host::process::ProcessSpawn for SucceedingProcessSpawn {
    async fn run(
        &self,
        _command: trogonai_harness_host::process::Command,
    ) -> Result<trogonai_harness_host::process::ProcessOutput, trogonai_harness_host::process::ProcessError> {
        Ok(trogonai_harness_host::process::ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::process::ExitStatus::Code(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
}

struct TmuxBackendFixture {
    files: trogonai_harness_host::memory::MemoryFileSystem,
    private_files: trogonai_harness_host::private_file::MemoryPrivateFiles,
    processes: RefusingProcessSpawn,
    background_processes: UnavailableProcesses,
    roots: trogonai_harness_host::private_root::memory::MemoryPrivateRoots,
    listeners: trogonai_harness_host::private_listener::NoPrivateListeners,
    clock: FixedClock,
    timer: FixedTimer,
    environment: trogonai_harness_host::NoEnvironment,
    tracer: Arc<trogonai_harness_host::trace::Tracer>,
}

impl TmuxBackendFixture {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            files: trogonai_harness_host::memory::MemoryFileSystem::new(),
            private_files: trogonai_harness_host::private_file::MemoryPrivateFiles::new(),
            processes: RefusingProcessSpawn,
            background_processes: UnavailableProcesses,
            roots: trogonai_harness_host::private_root::memory::MemoryPrivateRoots::new(),
            listeners: trogonai_harness_host::private_listener::NoPrivateListeners,
            clock,
            timer,
            environment: trogonai_harness_host::NoEnvironment,
            tracer: Arc::new(trogonai_harness_host::trace::Tracer::new(Arc::new(FixedClock::new()))),
        }
    }

    fn seams(&self) -> TmuxBackendSeams<'_> {
        TmuxBackendSeams {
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

const TMUX_BACKEND_IDENTITY: &str = "0123456789abcdef0123456789abcdef";

fn a_tmux_backend() -> crate::tmux_session::Backend {
    crate::tmux_session::Backend::for_tests(
        String::from(TMUX_BACKEND_IDENTITY),
        String::from("/usr/bin/trogonai"),
        crate::tmux_session::Paths::init("/durable", "/transport", TMUX_BACKEND_IDENTITY)
            .expect("a well-formed backend identity"),
        crate::tmux_session::ManifestWire {
            schema_version: 1,
            backend_identity: String::from(TMUX_BACKEND_IDENTITY),
            session_name: String::from("trogonai-backend-1"),
            pane_id: String::from("%1"),
            pane_pid: String::from("4242"),
            pane_process_token: String::from("macos:0123456789abcdef0123456789abcdef:1700000000:1"),
        },
        false,
    )
}

#[test]
fn write_action_delivers_a_use_payload_through_the_tmux_backend() {
    let mut session = a_session(a_durable_session(), Lifecycle::Running);
    session.tmux_backend = Some(a_tmux_backend());
    let fixture = TmuxBackendFixture::new();
    let claim = a_claim();
    acquire_a_write_lease(&mut session, &claim, &fixture);

    // A tmux-backed `Use` write genuinely spawns `tmux send-keys`
    // (unlike acquiring the lease itself), which the fixture's default
    // `RefusingProcessSpawn` cannot back; a real success requires a
    // process double that succeeds, same as the resize dispatch below.
    let processes = SucceedingProcessSpawn;
    let tmux_seams = TmuxBackendSeams {
        processes: &processes,
        ..fixture.seams()
    };

    let result = block_on(session.write_action(
        WriteIntent::Use(WritePayload::Text(String::from("hi"))),
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        &tmux_seams,
        at(1),
    ))
    .expect("an authorized write against a tmux-backed session succeeds");

    assert_eq!(2, result.accepted_bytes());
    assert!(!session.input_quiesced);
}

#[test]
fn write_action_delivers_a_use_payload_through_the_native_handle() {
    let mut session = a_session(a_durable_session(), Lifecycle::Running);
    session.native_handle = Some(super::super::ResidentTerminalHandle::new(Box::new(
        ScriptedTerminalHandle::new(),
    )));
    let fixture = TmuxBackendFixture::new();
    let claim = a_claim();
    acquire_a_write_lease(&mut session, &claim, &fixture);

    let result = block_on(session.write_action(
        WriteIntent::Use(WritePayload::Text(String::from("hi"))),
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        &fixture.seams(),
        at(1),
    ))
    .expect("an authorized write against a native-backed session succeeds");

    assert_eq!(2, result.accepted_bytes());
    assert!(!session.input_quiesced);
}

#[test]
fn write_action_revoke_quiesces_input_and_a_later_write_is_refused() {
    let mut session = a_session(a_durable_session(), Lifecycle::Running);
    session.tmux_backend = Some(a_tmux_backend());
    let fixture = TmuxBackendFixture::new();
    let claim = a_claim();
    acquire_a_write_lease(&mut session, &claim, &fixture);

    block_on(session.write_action(
        WriteIntent::Revoke,
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        &fixture.seams(),
        at(1),
    ))
    .expect("revoking a claim's own lease succeeds");
    assert!(session.input_quiesced);

    let refused = block_on(session.write_action(
        WriteIntent::Use(WritePayload::Text(String::from("hi"))),
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        &fixture.seams(),
        at(2),
    ))
    .expect_err("a session whose lease was just revoked refuses further writes");

    // So the same claim's later `Use` fails at authority resolution, not at the write-lease
    // check.
    assert!(matches!(refused, WriteActionError::Store(StoreError::AuthorityRevoked)));
}

#[test]
fn inspect_action_reports_the_sessions_shell_cwd_and_command() {
    let mut session = a_session(a_durable_session(), Lifecycle::Running);
    session.command = Some(String::from("bash"));
    let claim = a_claim();

    let result = block_on(session.inspect_action(&claim, &CatalogAlwaysAdmits, &UnavailableProcesses, at(1)))
        .expect("an authorized inspect succeeds without a monitor owner");

    assert_eq!("/bin/sh", result.shell.as_str());
    assert_eq!("/workspace", result.cwd.as_str());
    assert_eq!(
        Some("bash"),
        result.command.as_ref().map(crate::text::CommandText::as_str)
    );
}

#[test]
fn resize_action_dispatches_the_new_size_through_the_tmux_backend() {
    let mut session = a_session(a_durable_session(), Lifecycle::Running);
    session.tmux_backend = Some(a_tmux_backend());
    let fixture = TmuxBackendFixture::new();
    let claim = a_claim();
    let dimensions = Dimensions::new(30, 100).expect("a well-formed size");
    let processes = SucceedingProcessSpawn;
    let tmux_seams = TmuxBackendSeams {
        processes: &processes,
        ..fixture.seams()
    };

    let result = block_on(session.resize_action(
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        dimensions,
        &tmux_seams,
        &AlwaysAdmits,
        at(1),
    ))
    .expect("an authorized resize against a tmux-backed session succeeds");

    assert_eq!(dimensions, result.dimensions);
    assert_eq!(dimensions, session.dimensions);
}

#[test]
fn resize_action_dispatches_the_new_size_through_the_native_handle() {
    let mut session = a_session(a_durable_session(), Lifecycle::Running);
    session.native_handle = Some(super::super::ResidentTerminalHandle::new(Box::new(
        ScriptedTerminalHandle::new(),
    )));
    let fixture = TmuxBackendFixture::new();
    let claim = a_claim();
    let dimensions = Dimensions::new(30, 100).expect("a well-formed size");

    let result = block_on(session.resize_action(
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        dimensions,
        &fixture.seams(),
        &AlwaysAdmits,
        at(1),
    ))
    .expect("an authorized resize against a native-backed session succeeds");

    assert_eq!(dimensions, result.dimensions);
    assert_eq!(dimensions, session.dimensions);
}

#[test]
fn signal_action_refuses_a_session_with_no_recorded_child() {
    let mut session = a_session(a_durable_session(), Lifecycle::Running);
    let claim = a_claim();

    let error = block_on(session.signal_action(
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        &NoProcessLineage,
        Signal::Terminate,
        at(1),
    ))
    .expect_err("a session with no recorded child cannot be signalled");

    assert!(matches!(
        error,
        SignalActionError::ProcessIdentityUnavailable(ProcessIdentityUnavailable)
    ));
}

#[test]
fn close_action_cleans_up_an_already_exited_tmux_backend() {
    let mut session = a_session(a_durable_session(), Lifecycle::Exited);
    session.tmux_backend = Some(a_tmux_backend());
    let fixture = TmuxBackendFixture::new();
    let claim = a_claim();
    let background_processes = NoSuchProcess;
    let tmux_seams = TmuxBackendSeams {
        background_processes: &background_processes,
        ..fixture.seams()
    };

    let session = std::rc::Rc::new(futures_util::lock::Mutex::new(session));
    let result = block_on(Session::close_action(
        &session,
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        &NoProcessLineage,
        ClosePolicy::Force,
        &fixture.clock,
        &fixture.timer,
        &tmux_seams,
        at(1),
    ))
    .expect("closing an already-exited tmux-backed session succeeds");

    let session = block_on(session.lock());
    assert_eq!(ClosePolicy::Force, result.policy);
    assert_eq!(Lifecycle::Closed, session.lifecycle);
    assert!(session.input_quiesced);
    assert!(session.close_committed);
}
struct CloseOrderTimer(FixedClock);

#[async_trait::async_trait]
impl Timer for CloseOrderTimer {
    async fn sleep(&self, duration: Duration) {
        let mut yielded = false;
        futures_util::future::poll_fn(|cx| {
            if yielded {
                std::task::Poll::Ready(())
            } else {
                yielded = true;
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }
        })
        .await;
        self.0.advance(duration);
    }
}

struct CloseOrderProcesses;

impl BackgroundProcesses for CloseOrderProcesses {
    fn capture_token(
        &self,
        _: &str,
    ) -> Result<
        trogonai_harness_types::ProcessInstanceToken,
        trogonai_harness_host::background_process::BackgroundProcessError,
    > {
        Ok("linux:0123456789abcdef0123456789abcdef:7".parse().expect("token"))
    }
}

struct CloseOrderLineage {
    events: futures_channel::mpsc::UnboundedSender<
        Result<
            trogonai_harness_host::terminal_session::TerminalEvent,
            trogonai_harness_host::terminal_session::TerminalSessionError,
        >,
    >,
    deliver_ended: bool,
    killed: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl trogonai_harness_host::ProcessLineage for CloseOrderLineage {
    async fn table(
        &self,
    ) -> Result<
        Vec<trogonai_harness_host::process_lineage::ProcessEntry>,
        trogonai_harness_host::process_lineage::LineageError,
    > {
        Ok(Vec::new())
    }
    async fn process_group(
        &self,
        _: trogonai_harness_host::ProcessId,
    ) -> trogonai_harness_host::process_lineage::ProcessGroupState {
        trogonai_harness_host::process_lineage::ProcessGroupState::Unavailable
    }
    async fn signal(
        &self,
        _: trogonai_harness_host::ProcessId,
        _: trogonai_harness_host::Signal,
    ) -> Result<(), trogonai_harness_host::SignalError> {
        panic!("no descendants")
    }
    async fn signal_group(
        &self,
        _: trogonai_harness_host::ProcessId,
        signal: trogonai_harness_host::Signal,
    ) -> Result<(), trogonai_harness_host::SignalError> {
        assert_eq!(signal, trogonai_harness_host::Signal::Kill);
        assert!(!self.killed.swap(true, std::sync::atomic::Ordering::SeqCst));
        if self.deliver_ended {
            self.events
                .unbounded_send(Ok(trogonai_harness_host::terminal_session::TerminalEvent::Ended(
                    trogonai_harness_host::process::ExitStatus::Signal(9),
                )))
                .expect("event consumer remains alive");
        }
        Ok(())
    }
    fn own_pid(&self) -> Option<trogonai_harness_host::ProcessId> {
        None
    }
}

struct CloseOrderHandle(std::sync::Mutex<Option<trogonai_harness_host::terminal_session::TerminalEvents>>);

#[async_trait::async_trait]
impl trogonai_harness_host::terminal_session::TerminalHandle for CloseOrderHandle {
    async fn close_input(&self) -> Result<(), trogonai_harness_host::terminal_session::TerminalSessionError> {
        panic!("no input close")
    }
    fn events(&mut self) -> Option<trogonai_harness_host::terminal_session::TerminalEvents> {
        self.0.lock().expect("event stream").take()
    }
    async fn write(&self, _: &[u8]) -> Result<(), trogonai_harness_host::terminal_session::TerminalSessionError> {
        panic!("close does not write terminal input")
    }
    async fn resize(
        &self,
        _: trogonai_harness_host::terminal_session::TerminalSize,
    ) -> Result<(), trogonai_harness_host::terminal_session::TerminalSessionError> {
        panic!("no resize")
    }
    async fn signal(
        &self,
        _: trogonai_harness_host::terminal_session::TerminalSignal,
    ) -> Result<(), trogonai_harness_host::terminal_session::TerminalSessionError> {
        panic!("use lineage")
    }
    async fn close(&self, _: Duration) {
        panic!("close uses durable session action")
    }
}

#[derive(Clone, Copy)]
enum CloseCompanion {
    None,
    Duplicate,
    Dropped,
    Cancelled,
}

fn force_close_order(
    deliver_ended: bool,
    companion: CloseCompanion,
) -> (
    Duration,
    Option<Duration>,
    Option<trogonai_harness_host::process::ExitStatus>,
) {
    let mut resident = a_session(a_durable_session(), Lifecycle::Running);
    resident.child_pid = trogonai_harness_host::ProcessId::new(7);
    resident.child_token = Some("linux:0123456789abcdef0123456789abcdef:7".parse().expect("token"));
    let clock: &'static FixedClock = Box::leak(Box::new(FixedClock::new()));
    let timer: &'static CloseOrderTimer = Box::leak(Box::new(CloseOrderTimer(clock.clone())));
    let observed = Arc::new(SyncMutex::new(None));
    let receipt = Arc::clone(&observed);
    let receipt_clock = clock.clone();
    let (sender, receiver) = futures_channel::mpsc::unbounded();
    resident.native_handle = Some(super::super::ResidentTerminalHandle::new(Box::new(CloseOrderHandle(
        std::sync::Mutex::new(Some(Box::pin(receiver.inspect(move |_| {
            *receipt.lock().expect("receipt") = Some(receipt_clock.elapsed());
        })))),
    ))));
    let session = std::rc::Rc::new(futures_util::lock::Mutex::new(resident));
    let lineage: &'static CloseOrderLineage = Box::leak(Box::new(CloseOrderLineage {
        events: sender,
        deliver_ended,
        killed: std::sync::atomic::AtomicBool::new(false),
    }));
    let fixture = TmuxBackendFixture::new();
    let claim = a_claim();
    let processes: &'static CloseOrderProcesses = &CloseOrderProcesses;
    let tmux = fixture.seams();
    let (elapsed, term, outcome) = block_on(async {
        let driver =
            super::super::backend_events::drive_native_control(&session, timer, clock, processes, &AlwaysAdmits, &tmux);
        // Poll the consumer first so it takes the stream before Close locks the session.
        futures_util::pin_mut!(driver);
        assert!(driver.as_mut().now_or_never().is_none());
        let close = async {
            let mut seams = super::super::super::registry::test_seams();
            seams.clock = clock;
            seams.timer = timer;
            let mut registry = super::super::super::supported_registry::close_test_registry(
                std::rc::Rc::clone(&session),
                seams,
                &CatalogAlwaysAdmits,
                processes,
                lineage,
            )
            .await;
            let request = crate::request::ActionRequest::Close(crate::request::CloseRequest {
                session_id: session_id("r-session"),
                authority: Some(claim),
                policy: ClosePolicy::Force,
            });
            let cancel = CancelToken::new();
            type NativeRegistry = super::super::super::supported_registry::SupportedHostRegistry<'static>;
            let step = registry.begin_authorized(&request, &cancel).await.expect("dispatch");
            if matches!(companion, CloseCompanion::Cancelled) {
                cancel.cancel();
            }
            let outcome = match step {
                Step::Done(outcome) => outcome,
                Step::Pending(mut pending) => {
                    if matches!(companion, CloseCompanion::Duplicate | CloseCompanion::Dropped) {
                        let Step::Pending(mut duplicate) = registry
                            .begin_authorized(&request, &cancel)
                            .await
                            .expect("duplicate dispatch")
                        else {
                            panic!("the duplicate joins pending dispatch")
                        };
                        if matches!(companion, CloseCompanion::Dropped) {
                            drop(duplicate);
                        } else {
                            let (first, second) = futures_util::future::join(
                                NativeRegistry::poll_pending(&mut pending, &cancel),
                                NativeRegistry::poll_pending(&mut duplicate, &cancel),
                            )
                            .await;
                            let (PollStep::Done(first), PollStep::Done(second)) = (first, second) else {
                                panic!("close polling completes its own future")
                            };
                            let first = registry.finish_authorized(pending, first).await.expect("first finish");
                            let second = registry
                                .finish_authorized(duplicate, second)
                                .await
                                .expect("duplicate finish");
                            assert!(
                                matches!(second, crate::result::ActionOutcome::Failure(_)),
                                "a serialized duplicate cannot reuse revoked authority: {second:?}"
                            );
                            return (clock.elapsed(), session.lock().await.term, first);
                        }
                    }
                    loop {
                        match NativeRegistry::poll_pending(&mut pending, &cancel).await {
                            PollStep::Done(polled) => {
                                break registry.finish_authorized(pending, polled).await.expect("finish");
                            }
                            PollStep::Continue => timer.sleep(Duration::from_millis(5)).await,
                        }
                    }
                }
            };
            assert!(
                matches!(
                    outcome,
                    crate::result::ActionOutcome::Success(crate::result::ActionResult::Close(_))
                ),
                "{outcome:?}"
            );
            (clock.elapsed(), session.lock().await.term, outcome)
        };
        futures_util::pin_mut!(close);
        match futures_util::future::select(close, driver).await {
            futures_util::future::Either::Left((result, _)) => result,
            futures_util::future::Either::Right(_) => panic!("event stream remains open"),
        }
    });
    assert!(
        matches!(
            outcome,
            crate::result::ActionOutcome::Success(crate::result::ActionResult::Close(_))
        ),
        "{outcome:?}"
    );
    assert!(lineage.killed.load(std::sync::atomic::Ordering::SeqCst));
    let dequeued = *observed.lock().expect("receipt");
    (elapsed, dequeued, term)
}

#[test]
fn force_close_applies_an_available_ended_event_before_its_fallback_ceiling() {
    let (closed, dequeued, term) = force_close_order(true, CloseCompanion::None);
    let dequeued = dequeued.expect("actual native consumer received Ended");
    let ceiling = Duration::from_millis(800);
    assert!(dequeued < ceiling, "Ended was available before fallback");
    assert!(
        closed < ceiling,
        "Close excluded the available Ended consumer until fallback"
    );
    assert_eq!(term, Some(trogonai_harness_host::process::ExitStatus::Signal(9)));
}

#[test]
fn duplicate_close_is_serialized_without_excluding_ended() {
    let (closed, _, term) = force_close_order(true, CloseCompanion::Duplicate);
    assert!(closed < Duration::from_millis(800));
    assert_eq!(term, Some(trogonai_harness_host::process::ExitStatus::Signal(9)));
}

#[test]
fn dropping_an_unpolled_close_does_not_block_the_accepted_close() {
    let (_, _, term) = force_close_order(true, CloseCompanion::Dropped);
    assert_eq!(term, Some(trogonai_harness_host::process::ExitStatus::Signal(9)));
}

#[test]
fn cancelling_an_admitted_close_still_finishes_its_durable_close() {
    let (_, _, term) = force_close_order(true, CloseCompanion::Cancelled);
    assert_eq!(term, Some(trogonai_harness_host::process::ExitStatus::Signal(9)));
}

#[test]
fn force_close_without_ended_retains_the_fallback_ceiling() {
    let (closed, dequeued, term) = force_close_order(false, CloseCompanion::None);
    assert_eq!(closed, Duration::from_millis(800));
    assert_eq!(dequeued, None);
    assert_eq!(term, None);
}

/// Answers tmux as a live pane in application cursor-key mode, and records what it is given to type.
#[derive(Default)]
struct ApplicationCursorPane {
    typed: SyncMutex<Vec<Vec<u8>>>,
    inspected: SyncMutex<u32>,
}

#[async_trait::async_trait]
impl trogonai_harness_host::process::ProcessSpawn for ApplicationCursorPane {
    async fn run(
        &self,
        command: trogonai_harness_host::process::Command,
    ) -> Result<trogonai_harness_host::process::ProcessOutput, trogonai_harness_host::process::ProcessError> {
        let mut stdout = Vec::new();
        if command.args.iter().any(|arg| arg == "display-message") {
            *self.inspected.lock().expect("not poisoned") += 1;
            stdout =
                format!("trogonai-{TMUX_BACKEND_IDENTITY}|terminal|%1|4242|0||80|24|0|0|1|block|0|0|0|1|0|0|0|0|1|0\n")
                    .into_bytes();
        }
        if let Some(bytes) = command.stdin {
            self.typed.lock().expect("not poisoned").push(bytes);
        }
        Ok(trogonai_harness_host::process::ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: trogonai_harness_host::process::ExitStatus::Code(0),
            stdout,
            stderr: Vec::new(),
        })
    }
}

#[test]
fn write_action_sends_arrows_in_the_mode_the_tmux_pane_is_in() {
    let mut session = a_session(a_durable_session(), Lifecycle::Running);
    session.tmux_backend = Some(a_tmux_backend());
    let fixture = TmuxBackendFixture::new();
    let claim = a_claim();
    acquire_a_write_lease(&mut session, &claim, &fixture);
    let processes = ApplicationCursorPane::default();
    let tmux_seams = TmuxBackendSeams {
        processes: &processes,
        ..fixture.seams()
    };

    for (keys, inspected) in [
        (vec![NamedKey::Enter], 0),
        (vec![NamedKey::ArrowDown, NamedKey::Enter], 1),
    ] {
        block_on(session.write_action(
            WriteIntent::Use(WritePayload::Keys(keys)),
            &claim,
            &CatalogAlwaysAdmits,
            &UnavailableProcesses,
            &tmux_seams,
            at(1),
        ))
        .expect("an authorized write against a tmux-backed session succeeds");
        assert_eq!(inspected, *processes.inspected.lock().expect("not poisoned"));
    }

    assert_eq!(
        vec![b"\r".to_vec(), b"\x1bOB\r".to_vec()],
        *processes.typed.lock().expect("not poisoned")
    );
}

#[test]
fn write_action_sends_arrows_in_the_mode_the_native_program_asked_for() {
    for (application, expected) in [(false, b"\x1b[A"), (true, b"\x1bOA")] {
        let mut session = a_session(a_durable_session(), Lifecycle::Running);
        session.engine.application_cursor_keys = application;
        let handle = ScriptedTerminalHandle::new();
        session.native_handle = Some(super::super::ResidentTerminalHandle::new(Box::new(handle.clone())));
        let fixture = TmuxBackendFixture::new();
        let claim = a_claim();
        acquire_a_write_lease(&mut session, &claim, &fixture);

        block_on(session.write_action(
            WriteIntent::Use(WritePayload::Keys(vec![NamedKey::ArrowUp])),
            &claim,
            &CatalogAlwaysAdmits,
            &UnavailableProcesses,
            &fixture.seams(),
            at(1),
        ))
        .expect("an authorized write against a native-backed session succeeds");

        assert_eq!(vec![expected.to_vec()], handle.written());
    }
}
