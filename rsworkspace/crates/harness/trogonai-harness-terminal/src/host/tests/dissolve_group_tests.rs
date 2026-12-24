use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Mutex as StdMutex;
use std::task::{Context, Poll};

use trogonai_harness_host::NoPrivateListeners;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy};
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_types::SessionId;

use crate::attention::ActorRole;
use crate::authority::{AuthorityClaim, AuthorityGeneration, HolderProof, Principal, TerminalLifetime, TransportRole};
use crate::lifecycle::Action;
use crate::request::InspectRequest;
use crate::text::AuthorityText;

use super::*;
use crate::authority::AllowedControls;
use crate::request::{StartPersistence, StartRequest, StartTarget, StartWait};
use crate::shell::ShellSpec;
use crate::text::AbsolutePath;
use futures_util::FutureExt as _;

/// A timer whose sleep yields control back to the executor exactly
/// once before resolving.
///
/// [`cancellation`] polls a flag in a `while !flag { timer.sleep(..).await }`
/// loop with no waker of its own. [`NoopTimer`]'s sleep resolves
/// without ever suspending, so that loop would spin forever inside a
/// single poll rather than ever giving a raced read its turn to run.
/// Yielding once is enough: whichever side wins gets to run within
/// the same poll cycle this sleep first returns pending in, and a
/// side that is still pending after that gets a real wake once this
/// sleep resolves on its second poll.
struct YieldingTimer;

#[async_trait]
impl Timer for YieldingTimer {
    async fn sleep(&self, _duration: Duration) {
        YieldOnce(false).await;
    }
}

struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// One scripted answer to a [`PrivateConnection::receive_exact`] call.
enum ScriptedRead {
    /// Answers at once.
    Done(Result<Vec<u8>, PrivateListenerError>),
    /// Never resolves.
    ///
    /// Queued right after a request's admission so that request's
    /// future gets a turn to run on [`Connection::futures`] before
    /// the read that was scripted to follow it is taken off the
    /// queue: without this, the raced read always resolves within
    /// the same poll the admitted request's future would have needed
    /// to be tried in, and the request never runs at all.
    Hangs,
    /// Cancels `stopping`, as a real client's socket breaking
    /// mid-read never could, then never resolves, exactly like
    /// [`Self::Hangs`].
    CancelsThenHangs,
}

struct ScriptedTransport {
    reads: VecDeque<ScriptedRead>,
    sent: Arc<StdMutex<Vec<Vec<u8>>>>,
    peer: PeerOwner,
    stopping: CancelToken,
}

impl ScriptedTransport {
    fn new(reads: Vec<ScriptedRead>, stopping: CancelToken) -> (Self, Arc<StdMutex<Vec<Vec<u8>>>>) {
        let sent = Arc::new(StdMutex::new(Vec::new()));
        (
            Self {
                reads: reads.into(),
                sent: Arc::clone(&sent),
                peer: PeerOwner {
                    uid: UserId::new(501),
                    pid: ProcessId::new(1),
                },
                stopping,
            },
            sent,
        )
    }
}

#[async_trait]
impl PrivateConnection for ScriptedTransport {
    async fn receive_exact(&mut self, _len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        match self.reads.pop_front() {
            Some(ScriptedRead::Done(result)) => result,
            Some(ScriptedRead::Hangs) => std::future::pending().await,
            Some(ScriptedRead::CancelsThenHangs) => {
                self.stopping.cancel();
                std::future::pending().await
            }
            None => Err(PrivateListenerError::Failed(String::from("no more scripted reads"))),
        }
    }

    async fn receive(&mut self, _within: Duration) -> Result<Received, PrivateListenerError> {
        Err(PrivateListenerError::Failed(String::from(
            "this test double never relays",
        )))
    }

    async fn respond(&mut self, bytes: &[u8]) -> Result<(), PrivateListenerError> {
        self.sent
            .lock()
            .expect("test double is not poisoned")
            .push(bytes.to_vec());
        Ok(())
    }

    fn peer_owner(&self) -> Result<PeerOwner, PrivateListenerError> {
        Ok(self.peer)
    }
}

fn split(frame: &[u8]) -> Vec<ScriptedRead> {
    let (header, payload) = frame.split_at(HEADER_LEN);
    vec![
        ScriptedRead::Done(Ok(header.to_vec())),
        ScriptedRead::Done(Ok(payload.to_vec())),
    ]
}

fn closed() -> ScriptedRead {
    ScriptedRead::Done(Err(PrivateListenerError::Failed(String::from(
        "closed after the script ran out",
    ))))
}

fn client_hello() -> ProtocolHello {
    ProtocolHello::new(
        ProtocolRange::LOCAL,
        ProtocolCapabilities::KNOWN,
        ProtocolCapabilities::from_bits(0),
    )
    .expect("a client's own hello is always internally consistent")
}

fn client_hello_frame() -> Vec<u8> {
    encode_frame(
        CURRENT_PROTOCOL_REVISION,
        ProtocolCapabilities::from_bits(0),
        None,
        &MessagePayload::Hello(client_hello()),
    )
    .expect("a hello frame encodes")
}

fn request_frame(correlation_id: u64, request: ActionRequest) -> Vec<u8> {
    let required = request.required_capabilities();
    encode_frame(
        CURRENT_PROTOCOL_REVISION,
        required,
        Some(correlation(correlation_id)),
        &MessagePayload::Request(Box::new(request)),
    )
    .expect("a request frame encodes")
}

fn test_config() -> Config {
    Config {
        process_provider: Arc::new(UnavailableProcesses),
        hello: client_hello(),
        idle_grace_ms: 30_000,
    }
}

struct Fixture {
    current_process: FakeCurrentProcess,
    environment: MapEnvironment,
    files: MemoryFileSystem,
    process_lineage: FakeProcessLineage,
    process_provider: CapturingProcesses,
    roots: MemoryPrivateRoots,
    listeners: NoPrivateListeners,
    clock: FixedClock,
    timer: YieldingTimer,
    entropy: FixedEntropy,
    file_descriptor_limit: NoFileDescriptorLimit,
    tracer: Tracer,
}

impl Fixture {
    fn new() -> Self {
        Self {
            current_process: FakeCurrentProcess(UserId::new(501)),
            environment: MapEnvironment::new(),
            files: MemoryFileSystem::new(),
            process_lineage: FakeProcessLineage(ProcessId::new(1)),
            process_provider: CapturingProcesses(Ok("linux:0123456789abcdef0123456789abcdef:1"
                .parse()
                .expect("a well formed token"))),
            roots: MemoryPrivateRoots::new(),
            listeners: NoPrivateListeners,
            clock: FixedClock::new(),
            timer: YieldingTimer,
            entropy: FixedEntropy::zeroed(),
            file_descriptor_limit: NoFileDescriptorLimit,
            tracer: Tracer::disabled(),
        }
    }

    fn runtime(&self) -> HostRuntime<'_> {
        HostRuntime {
            roots: &self.roots,
            current_process: &self.current_process,
            environment: &self.environment,
            files: &self.files,
            process_lineage: &self.process_lineage,
            process_provider: &self.process_provider,
            listeners: &self.listeners,
            clock: &self.clock,
            timer: &self.timer,
            entropy: &self.entropy,
            file_descriptor_limit: &self.file_descriptor_limit,
            tracer: &self.tracer,
            queued_sessions: RefCell::new(Vec::new()),
            queued_sessions_waker: AtomicWaker::new(),
            owned_terminals: RefCell::new(Vec::new()),
            owner_leases: RefCell::new(Vec::new()),
        }
    }
}

fn unsupported_host_failure(action: Action) -> ActionOutcome {
    ActionOutcome::Failure(StructuredError {
        action,
        code: StructuredErrorCode::UnsupportedHost,
        session_id: None,
        retryable: false,
    })
}

fn decode_response(frame: &[u8]) -> (CorrelationId, ActionOutcome) {
    let message = decode_frame(frame).expect("a sent frame decodes");
    let correlation_id = message
        .envelope()
        .kind()
        .correlation_id()
        .expect("a response carries a correlation id");
    let MessagePayload::Response(outcome) = message.payload() else {
        panic!("a sent response frame carries a Response payload");
    };
    (correlation_id, (**outcome).clone())
}

/// A request that shows its authority, so it reaches
/// [`UnsupportedRegistry::begin_authorized`] rather than being
/// turned away by [`ActionRequest::shows_authority`] first.
fn inspect_request() -> ActionRequest {
    ActionRequest::Inspect(InspectRequest {
        session_id: SessionId::new("r-terminal").expect("a session name"),
        authority: Some(a_claim()),
    })
}

#[test]
fn a_request_is_served_and_answered_once() {
    let fixture = Fixture::new();
    let config = test_config();
    let state = HostState::new(Duration::from_millis(30_000));
    let registry = Mutex::new(UnsupportedRegistry);
    let runtime = fixture.runtime();

    let mut reads = split(&client_hello_frame());
    reads.extend(split(&request_frame(1, inspect_request())));
    reads.push(ScriptedRead::Hangs);
    reads.push(closed());
    let (transport, sent) = ScriptedTransport::new(reads, state.stopping().clone());

    futures_executor::block_on(handle_client(Box::new(transport), &config, &state, &registry, &runtime))
        .expect("a well formed session ends cleanly once its peer closes");

    let sent = sent.lock().expect("test double is not poisoned");
    assert_eq!(sent.len(), 2, "a hello reply and one response");
    let (correlation_id, outcome) = decode_response(&sent[1]);
    assert_eq!(correlation_id, correlation(1));
    assert_eq!(outcome, unsupported_host_failure(Action::Inspect));
}

/// The request for correlation id 2 after the duplicate is the discriminator: it is
/// well formed and would be admitted and answered if the connection were (incorrectly)
/// still being served, so its presence, unread, is what tells a regression back to
/// "drop the message and keep going" apart from this test passing for an unrelated
/// reason.
#[test]
fn a_duplicate_correlation_id_ends_the_connection_without_a_second_answer() {
    let fixture = Fixture::new();
    let config = test_config();
    let state = HostState::new(Duration::from_millis(30_000));
    let registry = Mutex::new(UnsupportedRegistry);
    let runtime = fixture.runtime();

    let mut reads = split(&client_hello_frame());
    reads.extend(split(&request_frame(1, inspect_request())));
    reads.push(ScriptedRead::Hangs);
    reads.extend(split(&request_frame(1, inspect_request())));
    reads.extend(split(&request_frame(2, inspect_request())));
    reads.push(ScriptedRead::Hangs);
    reads.push(closed());
    let (transport, sent) = ScriptedTransport::new(reads, state.stopping().clone());

    futures_executor::block_on(handle_client(Box::new(transport), &config, &state, &registry, &runtime))
        .expect("a protocol violation ends the connection cleanly, not with an error");

    let sent = sent.lock().expect("test double is not poisoned");
    assert_eq!(
        sent.len(),
        2,
        "the connection ends on the duplicate id before the well formed \
                 request after it is ever read, so only the hello reply and \
                 request 1's own answer are sent"
    );
    let (correlation_id, outcome) = decode_response(&sent[1]);
    assert_eq!(correlation_id, correlation(1));
    assert_eq!(outcome, unsupported_host_failure(Action::Inspect));
}

#[test]
fn stopping_mid_read_ends_the_connection_without_answering_the_handshake() {
    let fixture = Fixture::new();
    let config = test_config();
    let state = HostState::new(Duration::from_millis(30_000));
    let registry = Mutex::new(UnsupportedRegistry);
    let runtime = fixture.runtime();

    let frame = client_hello_frame();
    let (header, _payload) = frame.split_at(HEADER_LEN);
    let reads = vec![ScriptedRead::Done(Ok(header.to_vec())), ScriptedRead::CancelsThenHangs];
    let (transport, sent) = ScriptedTransport::new(reads, state.stopping().clone());

    futures_executor::block_on(handle_client(Box::new(transport), &config, &state, &registry, &runtime))
        .expect("a host that decided to stop mid-frame closes cleanly rather than hanging");

    assert!(state.is_stopping());
    assert!(
        sent.lock().expect("test double is not poisoned").is_empty(),
        "the handshake never got far enough to answer"
    );
}

fn a_principal() -> Principal {
    Principal {
        profile_user: AuthorityText::new("profile-user").expect("a profile"),
        durable_session_id: SessionId::new("terminal-owner").expect("a session name"),
        workspace_root: AuthorityText::new("/workspace").expect("a workspace"),
        cwd: AuthorityText::new("/workspace/project").expect("a directory"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    }
}

fn a_claim() -> AuthorityClaim {
    AuthorityClaim {
        principal: a_principal(),
        actor: ActorRole::Agent,
        generation: AuthorityGeneration::first(),
        proof: HolderProof::new([7; 32]).expect("bytes nobody else can guess"),
        process_owner: None,
    }
}

#[test]
fn an_unreceived_start_only_carries_cleanup_its_exact_grant_allows() {
    let terminal = SessionId::new("the-exact-started-terminal").unwrap();
    for controls in [AllowedControls::READ, AllowedControls::full()] {
        let grant = crate::authority::AuthorityGrant::new(
            a_principal(),
            ActorRole::Human,
            controls,
            AuthorityGeneration::first(),
            Vec::new(),
        )
        .unwrap();
        let proof = HolderProof::new([7; 32]).unwrap();
        let start = StartRequest::new(
            AbsolutePath::new("/workspace/project").unwrap(),
            StartTarget::Shell {
                wait: Some(StartWait::Started),
            },
            ShellSpec::UserLogin,
            Backend::Native,
            None,
            None,
            Some(StartPersistence::new(grant.clone(), proof)),
        )
        .unwrap();
        let cleanup = unreceived_start_cleanup(&start, &terminal);
        if controls.allows(Action::Close) {
            let cleanup = cleanup.expect("the original grant allows exact cleanup");
            assert_eq!(cleanup.session_id, terminal);
            let claim = cleanup.authority.unwrap();
            assert_eq!(claim.principal, *grant.principal());
            assert_eq!(claim.actor, grant.actor());
            assert_eq!(claim.generation, grant.generation());
            assert_eq!(claim.proof, proof);
        } else {
            assert!(cleanup.is_none(), "read-only authority must not be promoted to Close");
        }
    }
}

#[test]
fn a_cancelled_requests_claim_is_persisted_without_running_its_action() {
    let fixture = Fixture::new();
    let state = HostState::new(Duration::from_millis(30_000));
    let registry = Mutex::new(UnsupportedRegistry);
    let runtime = fixture.runtime();

    let cancel = CancelToken::new();
    cancel.cancel();
    let task = RequestTask {
        correlation_id: correlation(1),
        request: ActionRequest::Inspect(InspectRequest {
            session_id: SessionId::new("r-terminal").expect("a session name"),
            authority: Some(a_claim()),
        }),
        rejection: None,
        cancel,
        ordered_ticket: None,
    };

    let result = futures_executor::block_on(task.run(&state, &registry, &runtime));

    assert!(matches!(result, TaskResult::Silent));
}

/// A [`Registry`] whose [`Registry::cancel_authorized`] always fails,
/// proving [`RequestTask::persist_cancellation`] traces the failure
/// rather than swallowing it. Its [`TerminalBackend::begin_authorized`]
/// is never called by these tests but has to exist for the bound
/// [`RequestTask::run`] carries; it answers the same way
/// [`UnsupportedRegistry`] does.
struct FailingCancelRegistry;

#[derive(Debug, thiserror::Error)]
#[error("a test asked cancellation persistence to fail")]
struct FailingCancelError;

#[async_trait(?Send)]
impl TerminalBackend for FailingCancelRegistry {
    type Error = MissingTerminalAuthorityError;
    type Pending = std::convert::Infallible;
    type Polled = std::convert::Infallible;

    async fn begin_authorized(
        &mut self,
        request: &ActionRequest,
        _cancelled: &CancelToken,
    ) -> Result<Step<Self::Pending>, Self::Error> {
        Ok(Step::Done(ActionOutcome::Failure(StructuredError {
            action: request.action(),
            code: StructuredErrorCode::UnsupportedHost,
            session_id: None,
            retryable: false,
        })))
    }

    async fn poll_pending(_pending: &mut Self::Pending, _cancelled: &CancelToken) -> PollStep<Self::Polled> {
        unreachable!("this test never begins a pending action")
    }

    fn finish_authorized<'life0, 'async_trait>(
        &'life0 mut self,
        pending: Self::Pending,
        _polled: Self::Polled,
    ) -> futures_util::future::LocalBoxFuture<'async_trait, Result<ActionOutcome, Self::Error>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        match pending {}
    }
}

#[async_trait(?Send)]
impl Registry for FailingCancelRegistry {
    type CancelError = FailingCancelError;

    async fn cancel_authorized(
        &mut self,
        _session_id: &SessionId,
        _claim: &AuthorityClaim,
    ) -> Result<(), Self::CancelError> {
        Err(FailingCancelError)
    }
}

#[test]
fn a_failed_cancellation_persistence_is_traced() {
    let mut fixture = Fixture::new();
    let sink = Arc::new(CapturingTraceSink::new());
    fixture.tracer = Tracer::disabled().with_sink(sink.clone());
    let state = HostState::new(Duration::from_millis(30_000));
    let registry = Mutex::new(FailingCancelRegistry);
    let runtime = fixture.runtime();

    let cancel = CancelToken::new();
    cancel.cancel();
    let task = RequestTask {
        correlation_id: correlation(1),
        request: ActionRequest::Inspect(InspectRequest {
            session_id: SessionId::new("r-terminal").expect("a session name"),
            authority: Some(a_claim()),
        }),
        rejection: None,
        cancel,
        ordered_ticket: None,
    };

    let result = futures_executor::block_on(task.run(&state, &registry, &runtime));

    assert!(matches!(result, TaskResult::Silent));
    let lines = sink.lines();
    assert_eq!(lines.len(), 1, "exactly the one failed cancellation is traced");
    assert!(lines[0].contains("terminal_host"));
    assert!(lines[0].contains("cancellation persistence failed"));
    assert!(lines[0].contains("r-terminal"));
}

/// A listener whose accept never resolves, so a test driving
/// [`accept_loop`] only ever leaves it by way of its task set, never
/// by way of a connection arriving.
struct NeverAccepts;

#[async_trait]
impl PrivateListener for NeverAccepts {
    async fn accept(&self, _within: Duration) -> Result<Option<Box<dyn PrivateConnection>>, PrivateListenerError> {
        std::future::pending().await
    }
}

#[test]
fn a_queued_session_future_is_polled_to_completion_by_the_accept_loop() {
    let polled = Cell::new(false);
    let fixture = Fixture::new();
    let config = test_config();
    let state = HostState::new(Duration::ZERO);
    let registry = Mutex::new(UnsupportedRegistry);
    let runtime = fixture.runtime();
    let listener = NeverAccepts;

    runtime.drive(Box::pin(async {
        polled.set(true);
    }));

    futures_executor::block_on(accept_loop(&config, &state, &registry, &runtime, &listener))
        .expect("a host idle from the start stops cleanly with nothing to accept");

    assert!(
        polled.get(),
        "accept_loop must drain and poll a queued session future before returning"
    );
}

/// A listener that fails every accept, the way one whose endpoint has
/// been removed under it does.
struct FailsToAccept;

#[async_trait]
impl PrivateListener for FailsToAccept {
    async fn accept(&self, _within: Duration) -> Result<Option<Box<dyn PrivateConnection>>, PrivateListenerError> {
        Err(PrivateListenerError::Failed("the endpoint is gone".to_owned()))
    }
}

#[test]
fn a_listener_that_stops_accepting_ends_the_host_as_a_failure() {
    let fixture = Fixture::new();
    let config = test_config();
    let state = HostState::new(Duration::from_secs(60));
    let registry = Mutex::new(UnsupportedRegistry);
    let runtime = fixture.runtime();

    let outcome = futures_executor::block_on(accept_loop(&config, &state, &registry, &runtime, &FailsToAccept));

    assert!(matches!(outcome, Err(RunError::AcceptFailed)));
}

#[test]
fn a_stopping_host_does_not_wait_forever_for_a_blocked_terminal_driver() {
    let fixture = Fixture::new();
    let config = test_config();
    let state = HostState::new(Duration::from_secs(60));
    let registry = Mutex::new(UnsupportedRegistry);
    let runtime = fixture.runtime();
    runtime.drive(Box::pin(std::future::pending()));
    let mut stopped = Box::pin(accept_loop(&config, &state, &registry, &runtime, &FailsToAccept));
    let outcome = (0..20).find_map(|_| stopped.as_mut().now_or_never());
    assert!(
        outcome.is_some(),
        "host shutdown must bound a terminal driver that cannot finish"
    );
    assert!(outcome.expect("a bounded host shutdown").is_err());
}

#[test]
fn native_control_receipts_close_without_waiting_for_the_registry_lock() {
    let fixture = Fixture::new();
    let config = test_config();
    let state = HostState::new(Duration::from_secs(60));
    let registry = Mutex::new(UnsupportedRegistry);
    let held = futures_executor::block_on(registry.lock());
    let runtime = fixture.runtime();
    let handle = Arc::new(trogonai_harness_host::memory::ScriptedTerminalHandle::new());
    runtime.own_terminal(&SessionId::new("owned-terminal").expect("a session id"), handle.clone());
    runtime.drive(Box::pin(std::future::pending()));
    let mut stopped = Box::pin(accept_loop(&config, &state, &registry, &runtime, &FailsToAccept));
    let outcome = (0..20).find_map(|_| stopped.as_mut().now_or_never());
    assert!(outcome.is_some_and(|outcome| matches!(outcome, Err(RunError::ShutdownIncomplete))));
    assert!(
        handle.closed().is_some(),
        "pinned native controls must close while the registry remains locked"
    );
    drop(stopped);
    drop(held);
}

#[test]
fn an_old_drive_cannot_release_a_replacement_terminal_receipt() {
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    let session = SessionId::new("owned-terminal").expect("a session id");
    let previous: Arc<dyn trogonai_harness_host::TerminalHandle> =
        Arc::new(trogonai_harness_host::memory::ScriptedTerminalHandle::new());
    let replacement: Arc<dyn trogonai_harness_host::TerminalHandle> =
        Arc::new(trogonai_harness_host::memory::ScriptedTerminalHandle::new());
    runtime.own_terminal(&session, Arc::clone(&previous));
    runtime.own_terminal(&session, Arc::clone(&replacement));
    runtime.release_terminal(&session, &previous);
    let owned = runtime.owned_terminals.borrow();
    assert_eq!(owned.len(), 1);
    assert!(Arc::ptr_eq(&owned[0].1, &replacement));
}

const OWNER_TOKEN: &str = "linux:0123456789abcdef0123456789abcdef:1";

fn owner_presence_fixture(presence: Result<ProcessInstanceToken, BackgroundProcessError>) -> Fixture {
    let mut fixture = Fixture::new();
    fixture.process_provider = CapturingProcesses(presence);
    fixture
}

fn leased_terminal(runtime: &HostRuntime<'_>, name: &str) -> SessionId {
    let session = SessionId::new(name).expect("a session id");
    runtime.own_terminal(
        &session,
        Arc::new(trogonai_harness_host::memory::ScriptedTerminalHandle::new()),
    );
    runtime.lease_to_owner(
        session.clone(),
        ProcessOwner::new(4242, OWNER_TOKEN).expect("a process owner"),
    );
    session
}

#[test]
fn a_terminal_whose_starting_process_is_gone_is_taken_for_ending() {
    let fixture = owner_presence_fixture(Err(BackgroundProcessError::ProcessNotFound));
    let runtime = fixture.runtime();
    let session = leased_terminal(&runtime, "departed-owner");

    let departed = runtime.take_departed_owner_terminals();

    assert_eq!(departed.len(), 1);
    assert_eq!(departed[0].0, session);
    assert!(runtime.owner_leases.borrow().is_empty());
    assert!(runtime.take_departed_owner_terminals().is_empty());
}

#[test]
fn a_terminal_whose_starting_process_was_replaced_is_taken_for_ending() {
    let fixture = owner_presence_fixture(Ok("linux:fedcba9876543210fedcba9876543210:1"
        .parse()
        .expect("a well formed token")));
    let runtime = fixture.runtime();
    let session = leased_terminal(&runtime, "reused-pid-owner");

    let departed = runtime.take_departed_owner_terminals();

    assert_eq!(departed.len(), 1);
    assert_eq!(departed[0].0, session);
}

#[test]
fn a_terminal_whose_starting_process_is_alive_stays_leased() {
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    leased_terminal(&runtime, "live-owner");

    assert!(runtime.take_departed_owner_terminals().is_empty());
    assert_eq!(runtime.owner_leases.borrow().len(), 1);
}

#[test]
fn an_unidentifiable_starting_process_is_not_treated_as_gone() {
    let fixture = owner_presence_fixture(Err(BackgroundProcessError::Unsupported));
    let runtime = fixture.runtime();
    leased_terminal(&runtime, "unverifiable-owner");

    assert!(runtime.take_departed_owner_terminals().is_empty());
    assert_eq!(runtime.owner_leases.borrow().len(), 1);
}

#[test]
fn a_forced_missing_presence_ends_the_terminal_even_though_the_owner_is_alive() {
    let mut fixture = Fixture::new();
    fixture.environment = MapEnvironment::new().with("TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE", "missing");
    let runtime = fixture.runtime();
    let session = leased_terminal(&runtime, "forced-missing-owner");

    let departed = runtime.take_departed_owner_terminals();

    assert_eq!(departed.len(), 1);
    assert_eq!(departed[0].0, session);
    assert!(runtime.owner_leases.borrow().is_empty());
}

#[test]
fn a_forced_unavailable_presence_keeps_the_lease_without_ending_anything() {
    let mut fixture = owner_presence_fixture(Err(BackgroundProcessError::ProcessNotFound));
    fixture.environment = MapEnvironment::new().with("TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE", "unavailable");
    let runtime = fixture.runtime();
    leased_terminal(&runtime, "forced-unavailable-owner");

    assert!(runtime.take_departed_owner_terminals().is_empty());
    assert_eq!(runtime.owner_leases.borrow().len(), 1);
}

#[test]
fn a_released_terminal_drops_its_lease_without_ending_anything() {
    let fixture = owner_presence_fixture(Err(BackgroundProcessError::ProcessNotFound));
    let runtime = fixture.runtime();
    let session = leased_terminal(&runtime, "released-terminal");
    let handle = Arc::clone(&runtime.owned_terminals.borrow()[0].1);
    runtime.release_terminal(&session, &handle);

    assert!(runtime.take_departed_owner_terminals().is_empty());
    assert!(runtime.owner_leases.borrow().is_empty());
}

#[test]
fn a_restarted_terminal_is_leased_to_its_latest_starter_only() {
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    let session = leased_terminal(&runtime, "restarted-terminal");
    runtime.lease_to_owner(session, ProcessOwner::new(4343, OWNER_TOKEN).expect("a process owner"));

    let leases = runtime.owner_leases.borrow();
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0].owner.pid(), 4343);
}

struct BlockedTerminalControl {
    delegate: trogonai_harness_host::memory::ScriptedTerminalHandle,
    block_signal: bool,
}

#[async_trait]
impl trogonai_harness_host::TerminalHandle for BlockedTerminalControl {
    fn events(&mut self) -> Option<trogonai_harness_host::TerminalEvents> {
        self.delegate.events()
    }

    async fn write(&self, bytes: &[u8]) -> Result<(), trogonai_harness_host::TerminalSessionError> {
        self.delegate.write(bytes).await
    }

    async fn close_input(&self) -> Result<(), trogonai_harness_host::TerminalSessionError> {
        self.delegate.close_input().await
    }

    async fn resize(
        &self,
        size: trogonai_harness_host::TerminalSize,
    ) -> Result<(), trogonai_harness_host::TerminalSessionError> {
        self.delegate.resize(size).await
    }

    async fn signal(
        &self,
        signal: trogonai_harness_host::TerminalSignal,
    ) -> Result<(), trogonai_harness_host::TerminalSessionError> {
        if self.block_signal {
            std::future::pending().await
        } else {
            self.delegate.signal(signal).await
        }
    }

    async fn close(&self, _grace: Duration) {
        std::future::pending().await
    }
}

#[test]
fn blocked_native_controls_do_not_prevent_other_owned_terminals_from_closing() {
    for block_signal in [true, false] {
        let fixture = Fixture::new();
        let config = test_config();
        let state = HostState::new(Duration::from_secs(60));
        let registry = Mutex::new(UnsupportedRegistry);
        let runtime = fixture.runtime();
        runtime.own_terminal(
            &SessionId::new("blocked-control").expect("a session id"),
            Arc::new(BlockedTerminalControl {
                delegate: trogonai_harness_host::memory::ScriptedTerminalHandle::new(),
                block_signal,
            }),
        );
        let other = Arc::new(trogonai_harness_host::memory::ScriptedTerminalHandle::new());
        runtime.own_terminal(&SessionId::new("other-control").expect("a session id"), other.clone());
        let mut stopped = Box::pin(accept_loop(&config, &state, &registry, &runtime, &FailsToAccept));
        let outcome = (0..20).find_map(|_| stopped.as_mut().now_or_never());
        assert!(
            outcome.is_some_and(|outcome| matches!(outcome, Err(RunError::ShutdownIncomplete))),
            "a blocked control must produce a bounded cleanup failure"
        );
        assert!(
            other.closed().is_some(),
            "every owned control must be polled before joining"
        );
    }
}

#[test]
fn a_test_requested_accept_failure_ends_the_host_as_a_failure_too() {
    let mut fixture = Fixture::new();
    fixture.environment =
        MapEnvironment::new().with("TROGONAI_AGENT_TERMINAL_TEST_ACCEPT_FAILURE_PATH", "/fail-accept");
    let config = test_config();
    let state = HostState::new(Duration::from_secs(60));
    let registry = Mutex::new(UnsupportedRegistry);

    let outcome = futures_executor::block_on(async {
        fixture
            .files
            .write(Path::new("/fail-accept"), b"")
            .await
            .expect("a marker a test leaves behind");
        let runtime = fixture.runtime();
        accept_loop(&config, &state, &registry, &runtime, &NeverAccepts).await
    });

    assert!(matches!(outcome, Err(RunError::AcceptFailed)));
}

/// An error richer than [`MissingTerminalAuthorityError`], so a test can
/// show the host is not secretly pinned to that one type.
#[derive(Debug)]
enum RichBackendError {
    Authority(MissingTerminalAuthorityError),
    #[allow(dead_code, reason = "never constructed by this test's own registry")]
    Backend(String),
}

impl From<MissingTerminalAuthorityError> for RichBackendError {
    fn from(error: MissingTerminalAuthorityError) -> Self {
        Self::Authority(error)
    }
}

/// A registry whose [`TerminalBackend::Error`] is [`RichBackendError`]
/// rather than [`MissingTerminalAuthorityError`] itself, so a test can show
/// `R: Registry + TerminalBackend` no longer requires the latter.
struct RichErrorRegistry;

#[async_trait(?Send)]
impl Registry for RichErrorRegistry {
    type CancelError = std::convert::Infallible;

    async fn cancel_authorized(
        &mut self,
        _session_id: &SessionId,
        _claim: &AuthorityClaim,
    ) -> Result<(), Self::CancelError> {
        Ok(())
    }
}

#[async_trait(?Send)]
impl TerminalBackend for RichErrorRegistry {
    type Error = RichBackendError;
    type Pending = std::convert::Infallible;
    type Polled = std::convert::Infallible;

    async fn begin_authorized(
        &mut self,
        request: &ActionRequest,
        _cancelled: &CancelToken,
    ) -> Result<Step<Self::Pending>, Self::Error> {
        Ok(Step::Done(ActionOutcome::Failure(StructuredError {
            action: request.action(),
            code: StructuredErrorCode::UnsupportedHost,
            session_id: None,
            retryable: false,
        })))
    }

    async fn poll_pending(_pending: &mut Self::Pending, _cancelled: &CancelToken) -> PollStep<Self::Polled> {
        unreachable!("this test never begins a pending action")
    }

    fn finish_authorized<'life0, 'async_trait>(
        &'life0 mut self,
        pending: Self::Pending,
        _polled: Self::Polled,
    ) -> futures_util::future::LocalBoxFuture<'async_trait, Result<ActionOutcome, Self::Error>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        match pending {}
    }
}

#[test]
fn a_host_generic_over_a_richer_backend_error_type_runs_one_request() {
    let fixture = Fixture::new();
    let config = test_config();
    let state = HostState::new(Duration::from_millis(30_000));
    let registry = Mutex::new(RichErrorRegistry);
    let runtime = fixture.runtime();

    let mut reads = split(&client_hello_frame());
    reads.extend(split(&request_frame(1, inspect_request())));
    reads.push(ScriptedRead::Hangs);
    reads.push(closed());
    let (transport, sent) = ScriptedTransport::new(reads, state.stopping().clone());

    futures_executor::block_on(handle_client(Box::new(transport), &config, &state, &registry, &runtime))
        .expect("a well formed session ends cleanly once its peer closes");

    let sent = sent.lock().expect("test double is not poisoned");
    assert_eq!(sent.len(), 2, "a hello reply and one response");
    let (correlation_id, outcome) = decode_response(&sent[1]);
    assert_eq!(correlation_id, correlation(1));
    assert_eq!(outcome, unsupported_host_failure(Action::Inspect));
}
