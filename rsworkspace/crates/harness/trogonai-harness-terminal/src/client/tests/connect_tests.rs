use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CurrentProcessError, NoHostLauncher, NoPrivateListeners, Received, UserId};
use trogonai_harness_types::profile::Profile;

use super::*;

pub(super) const FAKE_HOME: &str = "/Homes/fake";

pub(super) struct FakeCurrentProcess(UserId);

#[async_trait]
impl CurrentProcess for FakeCurrentProcess {
    fn user(&self) -> Result<UserId, CurrentProcessError> {
        Ok(self.0)
    }
}

pub(super) fn host_hello_frame() -> Vec<u8> {
    let hello = ProtocolHello::new(
        ProtocolRange::LOCAL,
        ProtocolCapabilities::KNOWN,
        ProtocolCapabilities::from_bits(0),
    )
    .expect("a host's own hello is always internally consistent");
    encode_frame(
        COMPATIBILITY_HELLO_REVISION,
        ProtocolCapabilities::from_bits(0),
        None,
        &MessagePayload::Hello(hello),
    )
    .expect("a hello frame encodes")
}

pub(super) struct ScriptedConnection {
    reads: VecDeque<Result<Vec<u8>, PrivateListenerError>>,
}

impl ScriptedConnection {
    pub(super) fn new(reads: Vec<Result<Vec<u8>, PrivateListenerError>>) -> Self {
        Self { reads: reads.into() }
    }

    pub(super) fn closing_before_a_byte_arrives() -> Self {
        Self::new(vec![Err(PrivateListenerError::Failed(String::from(
            "closed before the handshake",
        )))])
    }

    pub(super) fn answering_with_a_compatible_hello() -> Self {
        let frame = host_hello_frame();
        let (header, payload) = frame.split_at(HEADER_LEN);
        Self::new(vec![Ok(header.to_vec()), Ok(payload.to_vec())])
    }
}

#[async_trait]
impl PrivateConnection for ScriptedConnection {
    async fn receive_exact(&mut self, _len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        self.reads
            .pop_front()
            .unwrap_or_else(|| Err(PrivateListenerError::Failed(String::from("no more scripted reads"))))
    }

    async fn receive(&mut self, _within: Duration) -> Result<Received, PrivateListenerError> {
        Err(PrivateListenerError::Failed(String::from(
            "this test double never relays",
        )))
    }

    async fn respond(&mut self, _bytes: &[u8]) -> Result<(), PrivateListenerError> {
        Ok(())
    }
}

pub(super) struct FakePrivateListeners {
    connections: Mutex<VecDeque<Box<dyn PrivateConnection>>>,
    dial_count: AtomicUsize,
}

impl FakePrivateListeners {
    pub(super) fn queued(connections: Vec<Box<dyn PrivateConnection>>) -> Self {
        Self {
            connections: Mutex::new(connections.into()),
            dial_count: AtomicUsize::new(0),
        }
    }

    pub(super) fn dial_count(&self) -> usize {
        self.dial_count.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PrivateListeners for FakePrivateListeners {
    async fn bind(
        &self,
        _path: &Path,
    ) -> Result<Box<dyn trogonai_harness_host::PrivateListener>, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    async fn is_listening(&self, _path: &Path) -> Result<bool, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    async fn connect(
        &self,
        _path: &Path,
        _within: Duration,
    ) -> Result<Box<dyn PrivateConnection>, PrivateListenerError> {
        self.dial_count.fetch_add(1, Ordering::SeqCst);
        self.connections
            .lock()
            .expect("test double is not poisoned")
            .pop_front()
            .ok_or(PrivateListenerError::NoListener)
    }
}

struct FakeHostLauncher {
    calls: Mutex<Vec<Vec<String>>>,
}

impl FakeHostLauncher {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().expect("test double is not poisoned").clone()
    }
}

#[async_trait]
impl HostLauncher for FakeHostLauncher {
    async fn launch(&self, args: &[&str]) -> Result<(), HostLaunchError> {
        self.calls
            .lock()
            .expect("test double is not poisoned")
            .push(args.iter().map(|arg| (*arg).to_owned()).collect());
        Ok(())
    }
}

pub(super) fn open_paths(roots: &MemoryPrivateRoots, current_process: &FakeCurrentProcess) -> Paths {
    futures_executor::block_on(Paths::open(roots, current_process, Path::new(FAKE_HOME)))
        .expect("a registered home opens cleanly")
}

pub(super) fn registered_roots() -> (MemoryPrivateRoots, FakeCurrentProcess, Arc<MemoryPrivateDir>) {
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root(
        FAKE_HOME,
        Arc::clone(&home) as Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    );
    (roots, FakeCurrentProcess(UserId::new(501)), home)
}

/// The in-memory `.trogonai-agent/terminal-host` directory `paths` was opened
/// onto, reached from `home` the same way [`Paths::open`] reached it.
fn host_dir_in_tree(home: &MemoryPrivateDir, paths: &Paths) -> Arc<MemoryPrivateDir> {
    let leaf_name = paths
        .authority_root_path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the terminal-host directory has a utf8 name");
    home.dir(Profile::DIR_NAME)
        .and_then(|trogonai_dir| trogonai_dir.dir(leaf_name))
        .expect("Paths::open already created these directories")
}

#[test]
fn read_handshake_frame_reads_a_header_and_payload_scripted_as_two_reads() {
    let frame = host_hello_frame();
    let (header, payload) = frame.split_at(HEADER_LEN);
    let mut connection = ScriptedConnection::new(vec![Ok(header.to_vec()), Ok(payload.to_vec())]);
    let clock = FixedClock::new();

    let message = futures_executor::block_on(read_handshake_frame(&mut connection, &clock, HANDSHAKE_DEADLINE))
        .expect("a well formed reply decodes");

    assert!(matches!(message.payload(), MessagePayload::Hello(_)));
}

#[test]
fn read_handshake_frame_reports_a_header_failure_distinctly_from_a_payload_failure() {
    let mut header_failure = ScriptedConnection::closing_before_a_byte_arrives();
    let clock = FixedClock::new();
    let error = futures_executor::block_on(read_handshake_frame(&mut header_failure, &clock, HANDSHAKE_DEADLINE))
        .expect_err("nothing arrived");
    assert!(matches!(error, HandshakeReadError::Header(_)));

    let frame = host_hello_frame();
    let (header, _payload) = frame.split_at(HEADER_LEN);
    let mut payload_failure = ScriptedConnection::new(vec![
        Ok(header.to_vec()),
        Err(PrivateListenerError::Failed(String::from("closed mid frame"))),
    ]);
    let error = futures_executor::block_on(read_handshake_frame(&mut payload_failure, &clock, HANDSHAKE_DEADLINE))
        .expect_err("the payload never arrived");
    assert!(matches!(error, HandshakeReadError::Payload(_)));
}

#[test]
fn a_relative_home_is_refused_as_an_unset_one_is() {
    let (roots, current_process, _home) = registered_roots();
    let clock = FixedClock::new();
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();

    for environment in [
        MapEnvironment::default(),
        MapEnvironment::default().with("HOME", "relative/home"),
    ] {
        let host = ClientHost {
            roots: &roots,
            current_process: &current_process,
            environment: &environment,
            listeners: &NoPrivateListeners,
            process_provider: &UnavailableProcesses,
            host_launcher: &NoHostLauncher,
            clock: &clock,
            timer: &timer,
            cancel: &cancel,
        };

        let error = match futures_executor::block_on(connect_and_handshake_once(&host)) {
            Err(error) => error,
            Ok(_) => panic!("there is no profile home to find a terminal host under"),
        };

        assert!(matches!(error, ConnectError::HomeNotSet), "{error:?}");
    }
}

#[test]
fn connect_or_start_reports_host_launch_unsupported_when_nothing_is_reconcilable() {
    let (roots, current_process, _home) = registered_roots();
    let paths = open_paths(&roots, &current_process);
    let environment = MapEnvironment::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };

    let error = match futures_executor::block_on(connect_or_start(&host, &paths)) {
        Err(error) => error,
        Ok(_) => panic!("no endpoint, no identity, and an uncontested lock starts a host"),
    };

    assert!(matches!(error, ConnectError::HostLaunch(HostLaunchError::Unsupported)));
}

#[test]
fn connect_or_start_removes_a_stale_endpoint_before_reporting_host_launch_unsupported() {
    let (roots, current_process, home) = registered_roots();
    let paths = open_paths(&roots, &current_process);
    host_dir_in_tree(&home, &paths).put_socket(host::ENDPOINT_NAME, trogonai_harness_host::Mode::PRIVATE_FILE);
    let environment = MapEnvironment::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };

    let error = match futures_executor::block_on(connect_or_start(&host, &paths)) {
        Err(error) => error,
        Ok(_) => panic!("a stale socket with no live identity is cleaned up, not reused"),
    };

    assert!(matches!(error, ConnectError::HostLaunch(HostLaunchError::Unsupported)));
    assert!(
        futures_executor::block_on(paths.endpoint_dir().stat_child(&host::endpoint_leaf_name()))
            .expect("the directory itself can still be asked")
            .is_none(),
        "the stale socket was removed"
    );
}

#[test]
fn connect_or_start_launches_a_host_and_returns_the_connection_it_answers_with() {
    let (roots, current_process, _home) = registered_roots();
    let paths = open_paths(&roots, &current_process);
    let environment = MapEnvironment::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();
    let host_launcher = FakeHostLauncher::new();
    let listeners =
        FakePrivateListeners::queued(vec![Box::new(ScriptedConnection::answering_with_a_compatible_hello())]);
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &listeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &host_launcher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };

    futures_executor::block_on(connect_or_start(&host, &paths))
        .expect("a launched host that answers is a successful connect");

    assert_eq!(host_launcher.calls(), vec![vec![host::INTERNAL_MODE.to_owned()]]);
    assert_eq!(listeners.dial_count(), 1);
}

#[test]
fn connect_or_start_reports_a_connect_timeout_when_a_launched_host_never_answers() {
    let (roots, current_process, _home) = registered_roots();
    let paths = open_paths(&roots, &current_process);
    let environment = MapEnvironment::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();
    let host_launcher = FakeHostLauncher::new();
    let listeners = FakePrivateListeners::queued(Vec::new());
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &listeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &host_launcher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };

    let error = match futures_executor::block_on(connect_or_start(&host, &paths)) {
        Err(error) => error,
        Ok(_) => panic!("nothing was queued to answer the post-launch dial"),
    };

    assert!(matches!(error, ConnectError::ConnectTimeout));
}

#[test]
fn connect_and_handshake_retries_once_after_a_header_failure_and_reaches_the_host() {
    let (roots, current_process, _home) = registered_roots();
    let paths = open_paths(&roots, &current_process);
    let environment = MapEnvironment::default().with("HOME", FAKE_HOME);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();

    let store = PrivateStore::new(Arc::clone(paths.host_dir()));
    let held = futures_executor::block_on(store.lock(
        &host::lock_leaf_name(),
        Duration::from_secs(1),
        &clock,
        &timer,
        &cancel,
    ))
    .expect("this test holds the lock so the real caller finds it busy");

    let listeners = FakePrivateListeners::queued(vec![
        Box::new(ScriptedConnection::closing_before_a_byte_arrives()),
        Box::new(ScriptedConnection::answering_with_a_compatible_hello()),
    ]);
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &listeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };

    let connected =
        futures_executor::block_on(connect_and_handshake(&host)).expect("the retry's dial reaches a host that answers");

    assert_eq!(listeners.dial_count(), 2);
    assert!(connected.negotiation.is_ok());
    drop(held);
}

#[test]
fn connect_and_handshake_does_not_retry_past_one_attempt() {
    let (roots, current_process, _home) = registered_roots();
    let paths = open_paths(&roots, &current_process);
    let environment = MapEnvironment::default().with("HOME", FAKE_HOME);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();

    let store = PrivateStore::new(Arc::clone(paths.host_dir()));
    let held = futures_executor::block_on(store.lock(
        &host::lock_leaf_name(),
        Duration::from_secs(1),
        &clock,
        &timer,
        &cancel,
    ))
    .expect("this test holds the lock so the real caller finds it busy");

    let listeners = FakePrivateListeners::queued(vec![
        Box::new(ScriptedConnection::closing_before_a_byte_arrives()),
        Box::new(ScriptedConnection::closing_before_a_byte_arrives()),
    ]);
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &listeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };

    let error = futures_executor::block_on(connect_and_handshake(&host))
        .expect_err("a second closed connection is not retried again");

    assert!(matches!(error, ConnectError::Handshake(HandshakeReadError::Header(_))));
    assert_eq!(listeners.dial_count(), 2);
    drop(held);
}
