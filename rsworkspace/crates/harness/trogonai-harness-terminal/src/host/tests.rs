use std::num::NonZeroU64;

use async_trait::async_trait;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process_lineage::{
    LineageError, NoProcessLineage, ProcessEntry, ProcessGroupState, ProcessId, Signal, SignalError,
};
use trogonai_harness_host::{FileDescriptorLimitError, NoFileDescriptorLimit, PeerOwner, Received};

use super::*;

struct FakeCurrentProcess(UserId);

#[async_trait]
impl CurrentProcess for FakeCurrentProcess {
    fn user(&self) -> Result<UserId, CurrentProcessError> {
        Ok(self.0)
    }
}

struct FakeProcessLineage(Option<ProcessId>);

#[async_trait]
impl ProcessLineage for FakeProcessLineage {
    async fn table(&self) -> Result<Vec<ProcessEntry>, LineageError> {
        Err(LineageError::Unsupported)
    }

    async fn process_group(&self, _pid: ProcessId) -> ProcessGroupState {
        ProcessGroupState::Unavailable
    }

    async fn signal(&self, _pid: ProcessId, _signal: Signal) -> Result<(), SignalError> {
        Err(SignalError::Refused(String::from("this test double signals nothing")))
    }

    async fn signal_group(&self, _pid: ProcessId, _signal: Signal) -> Result<(), SignalError> {
        Err(SignalError::Refused(String::from("this test double signals nothing")))
    }

    fn own_pid(&self) -> Option<ProcessId> {
        self.0
    }
}

struct CapturingProcesses(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for CapturingProcesses {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

#[test]
fn hidden_host_mode_is_exact_and_remains_private() {
    assert!(is_internal_mode_raw(&["trogonai", INTERNAL_MODE]));
    assert!(!is_internal_mode_raw(&["trogonai", "terminal-host"]));
    assert!(!is_internal_mode_raw(&["trogonai", INTERNAL_MODE, "extra"]));
}

#[test]
fn a_short_home_resolves_to_the_profile_socket() {
    let selection = resolve_endpoint_selection(
        trogonai_harness_host::OperatingSystem::MacOs,
        Path::new("/Homes/fake"),
        501,
    )
    .expect("a short home fits under the sockaddr_un limit");

    assert!(!selection.uses_fallback);
    assert_eq!(selection.transport_root, selection.authority_root);
    assert_eq!(
        selection.endpoint_path,
        Path::new("/Homes/fake/.trogonai-agent/terminal-host/host.sock")
    );
}

#[test]
fn a_home_too_long_for_the_profile_socket_falls_back_to_a_hashed_runtime_dir() {
    let long_home = format!("/Homes/{}", "a".repeat(200));
    let selection = resolve_endpoint_selection(
        trogonai_harness_host::OperatingSystem::MacOs,
        Path::new(&long_home),
        501,
    )
    .expect("the fallback path is short enough");

    assert!(selection.uses_fallback);
    assert!(
        selection
            .transport_root
            .to_string_lossy()
            .starts_with("/private/tmp/trogonai-terminal-501-")
    );
    assert_ne!(selection.transport_root, selection.authority_root);
}

#[test]
fn the_same_home_always_hashes_to_the_same_fallback_name() {
    let long_home = format!("/Homes/{}", "a".repeat(200));
    let first = resolve_endpoint_selection(
        trogonai_harness_host::OperatingSystem::MacOs,
        Path::new(&long_home),
        501,
    )
    .expect("fallback resolves");
    let second = resolve_endpoint_selection(
        trogonai_harness_host::OperatingSystem::MacOs,
        Path::new(&long_home),
        501,
    )
    .expect("fallback resolves");

    assert_eq!(first.transport_root, second.transport_root);
}

#[test]
fn a_platform_with_no_runtime_base_cannot_resolve_an_endpoint() {
    let long_home = format!("/Homes/{}", "a".repeat(200));
    let error = resolve_endpoint_selection(
        trogonai_harness_host::OperatingSystem::Windows,
        Path::new(&long_home),
        501,
    )
    .expect_err("windows has no native endpoint path limit");

    assert_eq!(error, EndpointPathError::Unsupported);
}

#[test]
fn a_private_runtime_dir_must_be_a_directory() {
    let stat = Stat {
        kind: FileKind::File,
        links: 1,
        mode: Mode::PRIVATE_DIR,
        size: 0,
        inode: 0,
        device: 0,
        modified_ns: 0,
        changed_ns: 0,
        owner: Some(UserId::new(501)),
    };

    assert_eq!(
        validate_private_runtime_dir(&stat, UserId::new(501)).unwrap_err(),
        RuntimeDirError::Unsafe
    );
}

#[test]
fn a_private_runtime_dir_with_no_known_owner_cannot_be_trusted() {
    let stat = Stat {
        kind: FileKind::Directory,
        links: 1,
        mode: Mode::PRIVATE_DIR,
        size: 0,
        inode: 0,
        device: 0,
        modified_ns: 0,
        changed_ns: 0,
        owner: None,
    };

    assert_eq!(
        validate_private_runtime_dir(&stat, UserId::new(501)).unwrap_err(),
        RuntimeDirError::OwnershipUnavailable
    );
}

#[test]
fn a_private_runtime_dir_owned_by_someone_else_is_refused() {
    let stat = Stat {
        kind: FileKind::Directory,
        links: 1,
        mode: Mode::PRIVATE_DIR,
        size: 0,
        inode: 0,
        device: 0,
        modified_ns: 0,
        changed_ns: 0,
        owner: Some(UserId::new(502)),
    };

    assert_eq!(
        validate_private_runtime_dir(&stat, UserId::new(501)).unwrap_err(),
        RuntimeDirError::OwnerMismatch
    );
}

#[test]
fn a_private_runtime_dir_writable_by_others_is_refused() {
    let stat = Stat {
        kind: FileKind::Directory,
        links: 1,
        mode: Mode::new(0o755),
        size: 0,
        inode: 0,
        device: 0,
        modified_ns: 0,
        changed_ns: 0,
        owner: Some(UserId::new(501)),
    };

    assert_eq!(
        validate_private_runtime_dir(&stat, UserId::new(501)).unwrap_err(),
        RuntimeDirError::PermissionsUnsupported
    );
}

#[test]
fn a_private_owner_only_directory_validates() {
    let stat = Stat {
        kind: FileKind::Directory,
        links: 1,
        mode: Mode::PRIVATE_DIR,
        size: 0,
        inode: 0,
        device: 0,
        modified_ns: 0,
        changed_ns: 0,
        owner: Some(UserId::new(501)),
    };

    validate_private_runtime_dir(&stat, UserId::new(501)).expect("owner-only directory validates");
}

#[test]
fn a_configuration_with_nothing_set_falls_back_to_this_builds_own_protocol_range() {
    let config = Config::from_environment(Arc::new(UnavailableProcesses), &MapEnvironment::default())
        .expect("defaults are internally consistent");

    assert_eq!(config.hello.range(), ProtocolRange::LOCAL);
    assert_eq!(config.idle_grace_ms, DEFAULT_IDLE_GRACE_MS);
}

#[test]
fn an_idle_grace_of_zero_is_refused() {
    let environment = MapEnvironment::default().with("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "0");

    let error =
        Config::from_environment(Arc::new(UnavailableProcesses), &environment).expect_err("zero is not a grace period");

    assert!(matches!(error, ConfigError::InvalidIdleGrace));
}

#[test]
fn a_protocol_range_running_backwards_is_refused() {
    let environment = MapEnvironment::default()
        .with("TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_MIN", "9")
        .with("TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_CURRENT", "1");

    let error = Config::from_environment(Arc::new(UnavailableProcesses), &environment).expect_err("9 is newer than 1");

    assert!(matches!(error, ConfigError::Range(_)));
}

#[test]
fn identity_evidence_is_absent_when_nothing_was_ever_written() {
    let host_dir = MemoryPrivateDir::new();

    let evidence = futures_executor::block_on(identity_evidence(host_dir.as_ref(), &UnavailableProcesses));

    assert_eq!(evidence, IdentityEvidence::Absent);
}

#[test]
fn identity_evidence_is_unverifiable_over_garbage() {
    let host_dir = MemoryPrivateDir::new();
    host_dir.put_file(IDENTITY_NAME, &b"not json"[..], Mode::PRIVATE_FILE);

    let evidence = futures_executor::block_on(identity_evidence(host_dir.as_ref(), &UnavailableProcesses));

    assert_eq!(evidence, IdentityEvidence::Unverifiable);
}

#[test]
fn identity_evidence_is_unverifiable_when_nothing_can_capture_a_token() {
    let host_dir = MemoryPrivateDir::new();
    let record = IdentityRecord {
        pid: "123".to_owned(),
        process_token: "linux:0123456789abcdef0123456789abcdef:456".to_owned(),
        instance: "abc".to_owned(),
        protocol_minimum: 1,
        protocol_current: 1,
    };
    host_dir.put_file(
        IDENTITY_NAME,
        serde_json::to_vec(&record).expect("serializes"),
        Mode::PRIVATE_FILE,
    );

    let evidence = futures_executor::block_on(identity_evidence(host_dir.as_ref(), &UnavailableProcesses));

    assert_eq!(evidence, IdentityEvidence::Unverifiable);
}

#[test]
fn cleanup_removes_a_dead_identity_file_but_leaves_a_hardlinked_one() {
    let host_dir = MemoryPrivateDir::new();
    host_dir.put_file(IDENTITY_NAME, &b"{}"[..], Mode::PRIVATE_FILE);

    futures_executor::block_on(cleanup_identity(host_dir.as_ref()));

    assert_eq!(host_dir.read(IDENTITY_NAME), None);
}

#[test]
fn cleanup_endpoint_leaves_a_plain_file_alone() {
    let host_dir = MemoryPrivateDir::new();
    host_dir.put_file(ENDPOINT_NAME, &b"not a socket"[..], Mode::PRIVATE_FILE);

    futures_executor::block_on(cleanup_endpoint(host_dir.as_ref()));

    assert!(host_dir.read(ENDPOINT_NAME).is_some());
}

#[test]
fn cleanup_endpoint_removes_a_socket_shaped_leftover() {
    let host_dir = MemoryPrivateDir::new();
    host_dir.put_socket(ENDPOINT_NAME, Mode::PRIVATE_FILE);

    futures_executor::block_on(cleanup_endpoint(host_dir.as_ref()));

    assert!(!host_dir.names().contains(&ENDPOINT_NAME.to_owned()));
}

#[test]
fn verify_endpoint_permissions_refuses_a_plain_file_even_at_the_right_mode() {
    let host_dir = MemoryPrivateDir::new();
    host_dir.put_file(ENDPOINT_NAME, &b"not a socket"[..], Mode::PRIVATE_FILE);

    let error = futures_executor::block_on(verify_endpoint_permissions(host_dir.as_ref()))
        .expect_err("a plain file is never socket-shaped");

    assert!(matches!(error, EndpointPermissionsError::Unsupported));
}

#[test]
fn verify_endpoint_permissions_refuses_a_socket_shaped_leaf_open_to_others() {
    let host_dir = MemoryPrivateDir::new();
    host_dir.put_socket(ENDPOINT_NAME, Mode::new(0o777));

    let error = futures_executor::block_on(verify_endpoint_permissions(host_dir.as_ref()))
        .expect_err("a socket open to others is never confirmed");

    assert!(matches!(error, EndpointPermissionsError::Unsupported));
}

#[test]
fn verify_endpoint_permissions_refuses_a_missing_endpoint() {
    let host_dir = MemoryPrivateDir::new();

    let error =
        futures_executor::block_on(verify_endpoint_permissions(host_dir.as_ref())).expect_err("nothing is there");

    assert!(matches!(error, EndpointPermissionsError::Unsupported));
}

#[test]
fn paths_open_creates_the_profile_directories_and_uses_no_fallback() {
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root("/Homes/fake", Arc::clone(&home) as Arc<dyn PrivateDirHandle>);
    let current_process = FakeCurrentProcess(UserId::new(501));

    let paths = futures_executor::block_on(Paths::open(&roots, &current_process, Path::new("/Homes/fake")))
        .expect("a short home with a registered root opens cleanly");

    assert_eq!(
        paths.endpoint_path,
        Path::new("/Homes/fake/.trogonai-agent/terminal-host/host.sock")
    );
    assert_eq!(paths.authority_root_path, paths.transport_root_path);
    assert!(paths.transport_dir.is_none());
    assert!(Arc::ptr_eq(paths.endpoint_dir(), &paths.host_dir));
    let host_dir_in_tree = home
        .dir(Profile::DIR_NAME)
        .and_then(|trogonai_dir| trogonai_dir.dir(HOST_DIR_NAME))
        .expect("terminal-host was created under .trogonai-agent");
    assert_eq!(
        futures_executor::block_on(host_dir_in_tree.stat())
            .expect("the new directory can describe itself")
            .mode,
        Mode::PRIVATE_DIR
    );
}

#[test]
fn paths_open_propagates_a_current_process_error() {
    let error = futures_executor::block_on(Paths::open(
        &trogonai_harness_host::NoPrivateRoots,
        &trogonai_harness_host::NoCurrentProcess,
        Path::new("/Homes/fake"),
    ))
    .err()
    .expect("a host with no notion of an account cannot open paths");

    assert!(matches!(
        error,
        PathsError::CurrentProcess(CurrentProcessError::Unsupported)
    ));
}

#[test]
fn paths_open_propagates_a_root_error_when_home_was_never_registered() {
    let roots = MemoryPrivateRoots::new();
    let current_process = FakeCurrentProcess(UserId::new(501));

    let error = futures_executor::block_on(Paths::open(&roots, &current_process, Path::new("/Homes/fake")))
        .err()
        .expect("nothing was registered at this home");

    assert!(matches!(error, PathsError::Root(_)));
}

#[test]
fn paths_open_propagates_the_runtime_directory_ownership_check_through_the_fallback_path() {
    let long_home = format!("/Homes/{}", "a".repeat(200));
    let home = MemoryPrivateDir::new();
    let tmp = MemoryPrivateDir::new();
    // The fallback root is the runtime base of the host under test, which
    // is `/private/tmp` on macOS and `/tmp` on Linux.
    let runtime_root = runtime_base(trogonai_harness_host::Target::current().operating_system())
        .expect("a supported host has a runtime base");
    let roots = MemoryPrivateRoots::new()
        .with_root(long_home.clone(), Arc::clone(&home) as Arc<dyn PrivateDirHandle>)
        .with_root(runtime_root, Arc::clone(&tmp) as Arc<dyn PrivateDirHandle>);
    let current_process = FakeCurrentProcess(UserId::new(501));

    let error = futures_executor::block_on(Paths::open(&roots, &current_process, Path::new(&long_home)))
        .err()
        .expect("a memory directory never reports an owner");

    assert!(matches!(
        error,
        PathsError::RuntimeDir(RuntimeDirError::OwnershipUnavailable)
    ));
}

#[test]
fn write_identity_writes_a_record_the_next_launch_can_read() {
    let host_dir = MemoryPrivateDir::new();
    let dyn_host_dir: Arc<dyn PrivateDirHandle> = Arc::clone(&host_dir) as Arc<dyn PrivateDirHandle>;
    let process_lineage = FakeProcessLineage(ProcessId::new(123));
    let token_text = "linux:0123456789abcdef0123456789abcdef:456";
    let process_provider = CapturingProcesses(Ok(token_text.parse().expect("a well formed token")));

    futures_executor::block_on(write_identity(
        &dyn_host_dir,
        &process_lineage,
        &process_provider,
        ProtocolRange::LOCAL,
        "abc",
    ))
    .expect("everything needed to write an identity was supplied");

    let bytes = host_dir.read(IDENTITY_NAME).expect("the identity file was written");
    let record: IdentityRecord = serde_json::from_slice(&bytes).expect("the record round trips");
    assert_eq!(record.pid, "123");
    assert_eq!(record.instance, "abc");
    assert_eq!(record.process_token, token_text);
    assert_eq!(record.protocol_minimum, ProtocolRange::LOCAL.minimum());
    assert_eq!(record.protocol_current, ProtocolRange::LOCAL.current());
}

#[test]
fn write_identity_fails_when_there_is_no_pid_to_report() {
    let host_dir = MemoryPrivateDir::new();
    let dyn_host_dir: Arc<dyn PrivateDirHandle> = Arc::clone(&host_dir) as Arc<dyn PrivateDirHandle>;

    let error = futures_executor::block_on(write_identity(
        &dyn_host_dir,
        &NoProcessLineage,
        &UnavailableProcesses,
        ProtocolRange::LOCAL,
        "abc",
    ))
    .expect_err("a host with no notion of its own pid cannot write an identity");

    assert!(matches!(error, WriteIdentityError::PidUnavailable));
}

#[test]
fn write_identity_propagates_a_process_capture_failure() {
    let host_dir = MemoryPrivateDir::new();
    let dyn_host_dir: Arc<dyn PrivateDirHandle> = Arc::clone(&host_dir) as Arc<dyn PrivateDirHandle>;
    let process_lineage = FakeProcessLineage(ProcessId::new(123));

    let error = futures_executor::block_on(write_identity(
        &dyn_host_dir,
        &process_lineage,
        &UnavailableProcesses,
        ProtocolRange::LOCAL,
        "abc",
    ))
    .expect_err("a host that cannot capture a token cannot write an identity");

    assert!(matches!(
        error,
        WriteIdentityError::Process(BackgroundProcessError::Unsupported)
    ));
}

struct FakePeerConnection {
    peer: Result<PeerOwner, PrivateListenerError>,
    last_send_timeout: Option<Duration>,
}

impl FakePeerConnection {
    fn reporting(peer: Result<PeerOwner, PrivateListenerError>) -> Self {
        Self {
            peer,
            last_send_timeout: None,
        }
    }
}

#[async_trait]
impl PrivateConnection for FakePeerConnection {
    async fn receive_exact(&mut self, _len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    async fn receive(&mut self, _within: Duration) -> Result<Received, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    async fn respond(&mut self, _bytes: &[u8]) -> Result<(), PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    fn peer_owner(&self) -> Result<PeerOwner, PrivateListenerError> {
        self.peer.clone()
    }

    fn set_send_timeout(&mut self, timeout: Duration) -> Result<(), PrivateListenerError> {
        self.last_send_timeout = Some(timeout);
        Ok(())
    }
}

#[test]
fn a_peer_running_as_the_current_user_matches() {
    let user = UserId::new(501);
    let connection = FakePeerConnection::reporting(Ok(PeerOwner {
        uid: user,
        pid: ProcessId::new(123),
    }));
    let current_process = FakeCurrentProcess(user);

    assert!(peer_matches_current_user(&connection, &current_process));
}

#[test]
fn a_peer_running_as_a_different_account_does_not_match() {
    let connection = FakePeerConnection::reporting(Ok(PeerOwner {
        uid: UserId::new(501),
        pid: ProcessId::new(123),
    }));
    let current_process = FakeCurrentProcess(UserId::new(0));

    assert!(!peer_matches_current_user(&connection, &current_process));
}

#[test]
fn a_connection_with_no_peer_identity_to_report_does_not_match() {
    let connection = FakePeerConnection::reporting(Err(PrivateListenerError::Unsupported));
    let current_process = FakeCurrentProcess(UserId::new(501));

    assert!(!peer_matches_current_user(&connection, &current_process));
}

#[test]
fn peer_process_owner_reports_the_pid_and_token_the_peer_holds() {
    let connection = FakePeerConnection::reporting(Ok(PeerOwner {
        uid: UserId::new(501),
        pid: ProcessId::new(456),
    }));
    let processes = CapturingProcesses(Ok("linux:0123456789abcdef0123456789abcdef:456"
        .parse()
        .expect("a well formed token")));

    let owner =
        peer_process_owner(&connection, &processes).expect("a peer with a pid and a capturable token is an owner");

    assert_eq!(owner.pid(), 456);
    assert_eq!(owner.token(), "linux:0123456789abcdef0123456789abcdef:456");
}

#[test]
fn peer_process_owner_reports_unsupported_when_the_connection_cannot_answer() {
    let connection = FakePeerConnection::reporting(Err(PrivateListenerError::Unsupported));
    let processes = CapturingProcesses(Ok("linux:0123456789abcdef0123456789abcdef:1"
        .parse()
        .expect("a well formed token")));

    let error =
        peer_process_owner(&connection, &processes).expect_err("an unsupported connection cannot report a peer owner");

    assert!(matches!(error, PeerProcessOwnerError::Unsupported));
}

#[test]
fn peer_process_owner_treats_a_missing_pid_as_unavailable_identity() {
    let connection = FakePeerConnection::reporting(Ok(PeerOwner {
        uid: UserId::new(501),
        pid: None,
    }));
    let processes = CapturingProcesses(Ok("linux:0123456789abcdef0123456789abcdef:1"
        .parse()
        .expect("a well formed token")));

    let error = peer_process_owner(&connection, &processes)
        .expect_err("a peer identity with no pid cannot be reported as an owner");

    assert!(matches!(error, PeerProcessOwnerError::PeerIdentityUnavailable));
}

#[test]
fn peer_process_owner_propagates_a_token_capture_failure() {
    let connection = FakePeerConnection::reporting(Ok(PeerOwner {
        uid: UserId::new(501),
        pid: ProcessId::new(456),
    }));
    let processes = CapturingProcesses(Err(BackgroundProcessError::Unsupported));

    let error = peer_process_owner(&connection, &processes)
        .expect_err("a host that cannot capture a token cannot report an owner");

    assert!(matches!(
        error,
        PeerProcessOwnerError::Token(BackgroundProcessError::Unsupported)
    ));
}

#[test]
fn applying_the_socket_timeout_sets_the_connections_send_timeout() {
    let mut connection = FakePeerConnection::reporting(Err(PrivateListenerError::Unsupported));

    apply_socket_timeout(&mut connection);

    assert_eq!(connection.last_send_timeout, Some(CLIENT_WRITE_TIMEOUT));
}

struct NoopTimer;

#[async_trait]
impl Timer for NoopTimer {
    async fn sleep(&self, _duration: Duration) {}
}

#[test]
fn a_freshly_started_host_reports_no_work_and_is_not_stopping() {
    let state = HostState::new(Duration::from_millis(30_000));

    assert_eq!(state.facts(), IdleFacts::default());
    assert!(!state.is_stopping());
}

#[test]
fn update_tracks_the_live_work_count_the_registry_reports() {
    let state = HostState::new(Duration::from_millis(0));

    state.update(true);
    state.update(true);
    state.update(false);

    assert_eq!(
        state.facts(),
        IdleFacts {
            connected_clients: 0,
            pending_requests: 0,
            live_work: 1,
        }
    );
}

#[test]
#[should_panic(expected = "live work cannot go negative")]
fn dropping_live_work_that_was_never_added_panics_in_debug_builds() {
    let state = HostState::new(Duration::from_millis(0));

    state.update(false);
}

#[test]
fn a_ticket_already_being_served_is_not_waited_for() {
    let state = HostState::new(Duration::from_millis(0));
    let first = state.issue_ordered_mutation();

    futures_executor::block_on(state.await_ordered_mutation(first, &NoopTimer));
}

struct CompletesOrderedTicket<'a> {
    state: &'a HostState,
    ticket_to_complete: u64,
    sleeps_before_completing: usize,
    sleeps: AtomicUsize,
}

#[async_trait]
impl Timer for CompletesOrderedTicket<'_> {
    async fn sleep(&self, _duration: Duration) {
        let sleeps = self.sleeps.fetch_add(1, Ordering::AcqRel) + 1;
        if sleeps >= self.sleeps_before_completing {
            self.state.complete_ordered_mutation(self.ticket_to_complete);
        }
    }
}

#[test]
fn a_ticket_not_yet_being_served_is_polled_for_until_it_is() {
    let state = HostState::new(Duration::from_millis(0));
    let first = state.issue_ordered_mutation();
    let second = state.issue_ordered_mutation();
    let timer = CompletesOrderedTicket {
        state: &state,
        ticket_to_complete: first,
        sleeps_before_completing: 3,
        sleeps: AtomicUsize::new(0),
    };

    futures_executor::block_on(state.await_ordered_mutation(second, &timer));

    assert_eq!(timer.sleeps.load(Ordering::Acquire), 3);
}

#[test]
#[should_panic(expected = "ordered mutations complete in the order they were issued")]
fn completing_a_ticket_before_its_turn_panics_in_debug_builds() {
    let state = HostState::new(Duration::from_millis(0));
    let _first = state.issue_ordered_mutation();
    let _second = state.issue_ordered_mutation();

    state.complete_ordered_mutation(1);
}

#[test]
fn abandoning_a_mutation_still_lets_the_next_ticket_run() {
    let state = HostState::new(Duration::from_millis(0));
    let first = state.issue_ordered_mutation();
    let second = state.issue_ordered_mutation();

    futures_executor::block_on(state.abandon_ordered_mutation(first, &NoopTimer));
    futures_executor::block_on(state.await_ordered_mutation(second, &NoopTimer));
}

struct BecomesIdleAfter<'a> {
    state: &'a HostState,
    clock: &'a FixedClock,
    sleeps_before_idle: usize,
    sleeps: AtomicUsize,
}

#[async_trait]
impl Timer for BecomesIdleAfter<'_> {
    async fn sleep(&self, duration: Duration) {
        self.clock.advance(duration);
        let sleeps = self.sleeps.fetch_add(1, Ordering::AcqRel) + 1;
        if sleeps == self.sleeps_before_idle {
            self.state.update(false);
        }
    }
}

#[test]
fn idle_owner_marks_a_host_stopping_once_it_becomes_idle_eligible() {
    let state = HostState::new(Duration::ZERO);
    state.update(true);
    let clock = FixedClock::new();
    let timer = BecomesIdleAfter {
        state: &state,
        clock: &clock,
        sleeps_before_idle: 3,
        sleeps: AtomicUsize::new(0),
    };

    futures_executor::block_on(idle_owner(&state, &timer, &clock));

    assert!(state.is_stopping());
    assert_eq!(timer.sleeps.load(Ordering::Acquire), 3);
}

struct InterruptsTheFirstGraceTick<'a> {
    state: &'a HostState,
    clock: &'a FixedClock,
    sleeps: AtomicUsize,
}

#[async_trait]
impl Timer for InterruptsTheFirstGraceTick<'_> {
    async fn sleep(&self, duration: Duration) {
        self.clock.advance(duration);
        let sleeps = self.sleeps.fetch_add(1, Ordering::AcqRel) + 1;
        if sleeps == 1 {
            self.state.update(true);
            self.state.update(false);
        }
    }
}

#[test]
fn idle_owner_restarts_the_grace_wait_when_something_changes_during_it() {
    let state = HostState::new(Duration::from_millis(20));
    let clock = FixedClock::new();
    let timer = InterruptsTheFirstGraceTick {
        state: &state,
        clock: &clock,
        sleeps: AtomicUsize::new(0),
    };

    futures_executor::block_on(idle_owner(&state, &timer, &clock));

    assert!(state.is_stopping());
    assert_eq!(
        timer.sleeps.load(Ordering::Acquire),
        1 + (Duration::from_millis(20).as_millis() / CANCELLATION_POLL.as_millis()) as usize
    );
}

fn correlation(value: u64) -> CorrelationId {
    CorrelationId::new(NonZeroU64::new(value).expect("test correlation must be nonzero"))
}

#[test]
fn correlation_from_environment_is_none_when_unset_or_unparseable() {
    let environment = MapEnvironment::new();
    assert_eq!(test_correlation_from_environment("X", &environment), None);

    let environment = MapEnvironment::new().with("X", "not-a-number");
    assert_eq!(test_correlation_from_environment("X", &environment), None);
}

#[test]
fn correlation_from_environment_parses_a_set_value() {
    let environment = MapEnvironment::new().with("X", "42");
    assert_eq!(test_correlation_from_environment("X", &environment), Some(42));
}

#[test]
fn request_failure_is_not_requested_without_a_matching_point_and_correlation() {
    let environment = MapEnvironment::new();
    assert!(!test_request_failure_requested(
        "task_allocation",
        correlation(1),
        &environment
    ));

    let environment = MapEnvironment::new().with("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_POINT", "worker_start");
    assert!(!test_request_failure_requested(
        "task_allocation",
        correlation(1),
        &environment
    ));

    let environment = MapEnvironment::new().with("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_POINT", "task_allocation");
    assert!(!test_request_failure_requested(
        "task_allocation",
        correlation(1),
        &environment
    ));

    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_POINT", "task_allocation")
        .with("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_CORRELATION", "2");
    assert!(!test_request_failure_requested(
        "task_allocation",
        correlation(1),
        &environment
    ));
}

#[test]
fn request_failure_is_requested_for_the_matching_point_and_correlation() {
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_POINT", "task_allocation")
        .with("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_CORRELATION", "1");

    assert!(test_request_failure_requested(
        "task_allocation",
        correlation(1),
        &environment
    ));
}

const FAILURE_RELEASE_PATH: &str = "TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_RELEASE_PATH";

#[test]
fn an_injected_failure_is_not_held_when_no_release_path_is_named() {
    futures_executor::block_on(await_test_failure_release(
        &CancelToken::new(),
        &MapEnvironment::new(),
        &MemoryFileSystem::new(),
        &NoopTimer,
    ));
}

#[test]
fn an_injected_failure_is_held_until_its_release_file_exists() {
    /// Creates the release file on its third sleep.
    struct ReleasingTimer<'files> {
        files: &'files MemoryFileSystem,
        sleeps: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl Timer for ReleasingTimer<'_> {
        async fn sleep(&self, _duration: Duration) {
            if self.sleeps.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2 {
                self.files
                    .write(Path::new("/tmp/release"), b"")
                    .await
                    .expect("the release file is written");
            }
        }
    }

    let environment = MapEnvironment::new().with(FAILURE_RELEASE_PATH, "/tmp/release");
    let files = MemoryFileSystem::new().with_directory("/tmp");
    let timer = ReleasingTimer {
        files: &files,
        sleeps: std::sync::atomic::AtomicUsize::new(0),
    };

    futures_executor::block_on(await_test_failure_release(
        &CancelToken::new(),
        &environment,
        &files,
        &timer,
    ));

    assert_eq!(timer.sleeps.into_inner(), 3);
}

#[test]
fn a_stopping_host_does_not_wait_for_the_failure_release() {
    let environment = MapEnvironment::new().with(FAILURE_RELEASE_PATH, "/tmp/never");
    let stopping = CancelToken::new();
    stopping.cancel();
    let timer = RecordingTimer::new();

    futures_executor::block_on(await_test_failure_release(
        &stopping,
        &environment,
        &MemoryFileSystem::new(),
        &timer,
    ));

    assert!(timer.durations.into_inner().unwrap().is_empty());
}

#[test]
fn an_injected_failure_is_not_held_forever_without_its_release_file() {
    let environment = MapEnvironment::new().with(FAILURE_RELEASE_PATH, "/tmp/never");
    let timer = RecordingTimer::new();

    futures_executor::block_on(await_test_failure_release(
        &CancelToken::new(),
        &environment,
        &MemoryFileSystem::new(),
        &timer,
    ));

    let held: Duration = timer.durations.into_inner().unwrap().iter().sum();
    assert_eq!(held, TEST_FAILURE_HOLD_LIMIT);
}

struct RecordingTimer {
    durations: std::sync::Mutex<Vec<Duration>>,
}

impl RecordingTimer {
    fn new() -> Self {
        Self {
            durations: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl Timer for RecordingTimer {
    async fn sleep(&self, duration: Duration) {
        self.durations.lock().expect("timer poisoned").push(duration);
    }
}

#[test]
fn maybe_delay_for_test_does_not_sleep_when_unset() {
    let environment = MapEnvironment::new();
    let timer = RecordingTimer::new();

    futures_executor::block_on(maybe_delay_for_test("X", &environment, &timer));

    assert!(timer.durations.lock().expect("timer poisoned").is_empty());
}

#[test]
fn maybe_delay_for_test_caps_the_configured_delay_at_five_seconds() {
    let environment = MapEnvironment::new().with("X", "9000");
    let timer = RecordingTimer::new();

    futures_executor::block_on(maybe_delay_for_test("X", &environment, &timer));

    assert_eq!(
        *timer.durations.lock().expect("timer poisoned"),
        vec![Duration::from_secs(5)]
    );
}

#[test]
fn note_test_ordered_admission_does_nothing_without_a_barrier() {
    let environment = MapEnvironment::new();
    let files = MemoryFileSystem::new();

    futures_executor::block_on(note_test_ordered_admission(correlation(7), &environment, &files))
        .expect("no barrier means no write");
}

#[test]
fn the_descriptor_target_is_bounded_by_the_hard_ceiling_and_by_the_one_in_force() {
    assert_eq!(
        Some(DESIRED_FILE_DESCRIPTOR_LIMIT),
        file_descriptor_limit_target(FileDescriptorBudget::new(256, u64::MAX))
    );
    assert_eq!(
        Some(512),
        file_descriptor_limit_target(FileDescriptorBudget::new(256, 512))
    );
    assert_eq!(
        None,
        file_descriptor_limit_target(FileDescriptorBudget::new(DESIRED_FILE_DESCRIPTOR_LIMIT, 4096))
    );
}

/// A descriptor ceiling that answers what it is given and records what it
/// was asked to raise itself to.
struct FakeDescriptorLimit {
    budget: Result<FileDescriptorBudget, FileDescriptorLimitError>,
    raised_to: AtomicU64,
}

impl FakeDescriptorLimit {
    fn reporting(budget: Result<FileDescriptorBudget, FileDescriptorLimitError>) -> Self {
        Self {
            budget,
            raised_to: AtomicU64::new(0),
        }
    }

    fn raised_to(&self) -> Option<u64> {
        match self.raised_to.load(Ordering::Acquire) {
            0 => None,
            target => Some(target),
        }
    }
}

impl FileDescriptorLimit for FakeDescriptorLimit {
    fn budget(&self) -> Result<FileDescriptorBudget, FileDescriptorLimitError> {
        self.budget.clone()
    }

    fn raise_to(&self, target: u64) -> Result<(), FileDescriptorLimitError> {
        self.raised_to.store(target, Ordering::Release);
        Ok(())
    }
}

#[test]
fn a_host_short_of_descriptors_asks_for_the_target_and_one_with_room_asks_for_nothing() {
    let short = FakeDescriptorLimit::reporting(Ok(FileDescriptorBudget::new(256, u64::MAX)));
    let ample = FakeDescriptorLimit::reporting(Ok(FileDescriptorBudget::new(DESIRED_FILE_DESCRIPTOR_LIMIT, u64::MAX)));

    ensure_file_descriptor_budget(&short, &Tracer::disabled());
    ensure_file_descriptor_budget(&ample, &Tracer::disabled());

    assert_eq!(Some(DESIRED_FILE_DESCRIPTOR_LIMIT), short.raised_to());
    assert_eq!(None, ample.raised_to());
}

#[test]
fn a_host_that_cannot_report_its_ceiling_is_left_with_the_one_it_has() {
    let unknown = FakeDescriptorLimit::reporting(Err(FileDescriptorLimitError::Unsupported));

    ensure_file_descriptor_budget(&unknown, &Tracer::disabled());

    assert_eq!(None, unknown.raised_to());
}

#[test]
fn note_test_ordered_admission_creates_the_admitted_marker() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_TERMINAL_TEST_ORDER_BARRIER", "/tmp/b");
    let files = MemoryFileSystem::new().with_directory("/tmp");

    futures_executor::block_on(note_test_ordered_admission(correlation(7), &environment, &files))
        .expect("write should succeed");

    assert!(futures_executor::block_on(files.exists(Path::new("/tmp/b.7.admitted"))));
}

#[test]
fn await_test_ordered_boundary_returns_immediately_for_an_unheld_correlation() {
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_TERMINAL_TEST_ORDER_BARRIER", "/tmp/b")
        .with("TROGONAI_AGENT_TERMINAL_TEST_ORDER_HOLD_CORRELATION", "1");
    let files = MemoryFileSystem::new();
    let cancelled = CancelToken::new();

    futures_executor::block_on(await_test_ordered_boundary(
        correlation(2),
        &cancelled,
        &environment,
        &files,
        &NoopTimer,
    ))
    .expect("unheld correlation should not fail");

    assert!(!futures_executor::block_on(files.exists(Path::new("/tmp/b.2.ready"))));
}

#[test]
fn await_test_ordered_boundary_writes_the_ready_marker_and_returns_once_released() {
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_TERMINAL_TEST_ORDER_BARRIER", "/tmp/b")
        .with("TROGONAI_AGENT_TERMINAL_TEST_ORDER_HOLD_CORRELATION", "2");
    let files = MemoryFileSystem::new().with_file("/tmp/b.2.release", "");
    let cancelled = CancelToken::new();

    futures_executor::block_on(await_test_ordered_boundary(
        correlation(2),
        &cancelled,
        &environment,
        &files,
        &NoopTimer,
    ))
    .expect("a present release marker should end the wait");

    assert!(futures_executor::block_on(files.exists(Path::new("/tmp/b.2.ready"))));
}

#[test]
fn await_test_ordered_boundary_stops_waiting_once_cancelled() {
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_TERMINAL_TEST_ORDER_BARRIER", "/tmp/b")
        .with("TROGONAI_AGENT_TERMINAL_TEST_ORDER_HOLD_CORRELATION_2", "3");
    let files = MemoryFileSystem::new().with_directory("/tmp");
    let cancelled = CancelToken::new();
    cancelled.cancel();

    futures_executor::block_on(await_test_ordered_boundary(
        correlation(3),
        &cancelled,
        &environment,
        &files,
        &NoopTimer,
    ))
    .expect("a cancelled wait should not fail");

    assert!(futures_executor::block_on(files.exists(Path::new("/tmp/b.3.ready"))));
}

/// Tests for the dissolve group: [`run_supported`], [`accept_loop`],
/// [`client_main`], [`handle_client`], [`Connection`], and
/// [`RequestTask`], driven through a scripted [`PrivateConnection`]
/// rather than a real socket.
mod dissolve_group_tests;
