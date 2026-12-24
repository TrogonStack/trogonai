//! Public terminal host contracts exercised against the real spawned
//! `trogonai-agent --trogonai-internal-terminal-host` process, its private socket, its owner
//! files, and real PTY sessions.
//!
//! Every scenario talks to the host the way production does: through
//! `trogonai_harness_terminal::client` over the native seams, or, where a contract is about
//! a peer this build no longer is, through raw frames on the host's own
//! socket.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Read as _, Write as _};
use std::num::{NonZeroU8, NonZeroU64};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_executor::block_on;
use std::os::unix::fs::DirBuilderExt as _;
use trogonai_harness_host::CurrentProcess as _;
use trogonai_harness_host::Entropy as _;
use trogonai_harness_terminal::attention::ActorRole;
use trogonai_harness_terminal::authority::{
    AllowedControls, AuthorityClaim, Principal, TerminalLifetime, TransportRole,
};
use trogonai_harness_terminal::client::{AdmissionError, ClientHost, Completion, CompletionKind, Runtime};
use trogonai_harness_terminal::frame::{HEADER_LEN, decode_frame, encode_frame};
use trogonai_harness_terminal::host::INTERNAL_MODE;
use trogonai_harness_terminal::input::{ClosePolicy, ControlInput, NamedKey, Signal, WritePayload};
use trogonai_harness_terminal::lifecycle::Lifecycle;
use trogonai_harness_terminal::message::{CorrelationId, HostMessage, MessagePayload};
use trogonai_harness_terminal::operation::{AuthorityPreparation, ProofSource, mint_start_persistence};
use trogonai_harness_terminal::protocol::{
    COMPATIBILITY_HELLO_REVISION, IncompatibilityReason, ProtocolCapabilities, ProtocolHello, ProtocolRange,
};
use trogonai_harness_terminal::render::{CellKind, Dimensions, RenderSnapshot};
use trogonai_harness_terminal::request::{
    ActionRequest, CloseRequest, InspectRequest, ReadRequest, ResizeRequest, ScreenRequest, SignalRequest,
    StartPersistence, StartRequest, StartTarget, StartWait, WaitRequest, WriteIntent, WriteRequest,
};
use trogonai_harness_terminal::result::{ActionOutcome, ActionResult, ReturnOutcome, StructuredErrorCode};
use trogonai_harness_terminal::shell::{Backend, ReturnCondition, ShellSpec};
use trogonai_harness_terminal::text::{AbsolutePath, AuthorityText, CommandText, MatchPattern, ShellPath};
use trogonai_harness_types::SessionId;

#[path = "support/agent_binary.rs"]
mod agent_binary;

const OWNER_SESSION: &str = "durable-terminal-contract";
const HOST_WAIT: Duration = Duration::from_secs(10);

static HOME_ORDINAL: AtomicU64 = AtomicU64::new(0);

struct Home {
    path: PathBuf,
}

impl Home {
    fn create(label: &str) -> Self {
        Self::create_in(&std::env::temp_dir(), label)
    }

    fn create_in(parent: &Path, label: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the system clock is after 1970")
            .as_nanos();
        let ordinal = HOME_ORDINAL.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("host-{label}-{}-{stamp}-{ordinal}", std::process::id()));
        std::fs::create_dir_all(&path).expect("a fresh temp directory can always be created");
        let path = path.canonicalize().expect("the scratch home was just created");
        file_owning_session(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn authority_root(&self) -> PathBuf {
        self.path.join(".trogonai-agent/terminal-host")
    }

    fn identity_path(&self) -> PathBuf {
        self.authority_root().join("host.json")
    }

    fn lock_path(&self) -> PathBuf {
        self.authority_root().join("host.lock")
    }

    fn selection(&self) -> trogonai_harness_terminal::host::EndpointSelection {
        let uid = trogonai_harness_host_native::current_process::NativeCurrentProcess
            .user()
            .expect("this process has a user");
        trogonai_harness_terminal::host::resolve_endpoint_selection(
            trogonai_harness_host::Target::current().operating_system(),
            &self.path,
            uid.get(),
        )
        .expect("this platform has a terminal endpoint")
    }

    fn endpoint(&self) -> PathBuf {
        self.selection().endpoint_path
    }

    fn identity(&self) -> Option<String> {
        std::fs::read_to_string(self.identity_path()).ok()
    }

    fn workspace(&self) -> PathBuf {
        let workspace = self.path.join("workspace");
        std::fs::create_dir_all(&workspace).expect("a workspace can be created");
        workspace
    }

    fn terminal_records(&self) -> Vec<PathBuf> {
        let Ok(owners) = std::fs::read_dir(self.path.join(".trogonai-agent/sessions")) else {
            return Vec::new();
        };
        owners
            .flatten()
            .filter_map(|owner| std::fs::read_dir(owner.path().join("terminal/state")).ok())
            .flat_map(|entries| entries.flatten().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("record-"))
            })
            .collect()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn file_owning_session(home: &Path) {
    let sessions = home.join(".trogonai-agent/sessions");
    for dir in [
        home.join(".trogonai-agent"),
        sessions.clone(),
        sessions.join(OWNER_SESSION),
    ] {
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("cannot file {}: {error}", dir.display()),
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("a filed session directory is private");
    }
}

/// Spawns the built `trogonai` as the hidden host, the way the native launcher
/// would, and keeps every child so the test can observe and reap it.
struct HostProcesses {
    home: PathBuf,
    environment: Vec<(String, String)>,
    children: Mutex<Vec<Child>>,
    capture_stderr: bool,
}

impl HostProcesses {
    fn new(home: &Home, environment: &[(&str, &str)]) -> Self {
        Self {
            home: home.path().to_path_buf(),
            environment: environment
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            children: Mutex::new(Vec::new()),
            capture_stderr: false,
        }
    }

    fn capturing_stderr(mut self) -> Self {
        self.capture_stderr = true;
        self
    }

    fn stderr_path(&self, index: usize) -> PathBuf {
        self.home.join(format!("host-{index}.stderr"))
    }

    fn stderr(&self) -> String {
        let spawned = self
            .children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        (0..spawned)
            .filter_map(|index| std::fs::read_to_string(self.stderr_path(index)).ok())
            .collect()
    }

    fn spawn(&self) {
        let mut command = Command::new(agent_binary::path());
        command
            .arg(INTERNAL_MODE)
            .env("HOME", &self.home)
            .env("SHELL", "/bin/bash")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        for (name, value) in &self.environment {
            command.env(name, value);
        }
        let mut children = self.children.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.capture_stderr {
            let file =
                std::fs::File::create(self.stderr_path(children.len())).expect("a host's stderr can be captured");
            command.stderr(file);
        }
        let child = command.spawn().expect("the built trogonai binary can be spawned");
        children.push(child);
    }

    fn spawn_and_wait_ready(&self, home: &Home) -> String {
        self.spawn();
        let endpoint = home.endpoint();
        assert!(
            wait_until(HOST_WAIT, || endpoint.exists() && home.identity().is_some()),
            "the spawned host never published its socket and identity"
        );
        home.identity().expect("the identity was just observed")
    }

    fn running(&self) -> usize {
        let mut children = self.children.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        children
            .iter_mut()
            .filter_map(|child| child.try_wait().ok())
            .filter(Option::is_none)
            .count()
    }

    fn kill_all(&self) {
        let mut children = self.children.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for child in children.iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn wait_all_exit(&self, within: Duration) -> bool {
        wait_until(within, || self.running() == 0)
    }

    fn exit_codes(&self) -> Vec<Option<i32>> {
        let mut children = self.children.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        children
            .iter_mut()
            .map(|child| child.try_wait().ok().flatten().and_then(|status| status.code()))
            .collect()
    }
}

#[async_trait::async_trait]
impl trogonai_harness_host::HostLauncher for HostProcesses {
    async fn launch(&self, args: &[&str]) -> Result<(), trogonai_harness_host::HostLaunchError> {
        assert_eq!(args, [INTERNAL_MODE], "the client only ever launches the hidden host");
        self.spawn();
        Ok(())
    }
}

impl Drop for HostProcesses {
    fn drop(&mut self) {
        self.kill_all();
    }
}

struct Seams {
    roots: trogonai_harness_host_native::private_state::NativePrivateRoots,
    current_process: trogonai_harness_host_native::current_process::NativeCurrentProcess,
    environment: trogonai_harness_host::MapEnvironment,
    listeners: trogonai_harness_host_native::private_listener::NativePrivateListeners,
    process_provider: trogonai_harness_host_native::background_process::NativeBackgroundProcesses,
    clock: trogonai_harness_host_native::clock::SystemClock,
    timer: trogonai_harness_host_native::clock::BlockingTimer,
    cancel: trogonai_harness_host::CancelToken,
}

impl Seams {
    fn new(home: &Home) -> Self {
        Self {
            roots: trogonai_harness_host_native::private_state::NativePrivateRoots,
            current_process: trogonai_harness_host_native::current_process::NativeCurrentProcess,
            environment: trogonai_harness_host::MapEnvironment::new().with("HOME", home.path().to_string_lossy()),
            listeners: trogonai_harness_host_native::private_listener::NativePrivateListeners,
            process_provider: trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
                trogonai_harness_host::Tracer::disabled(),
            ),
            clock: trogonai_harness_host_native::clock::SystemClock::new(),
            timer: trogonai_harness_host_native::clock::BlockingTimer,
            cancel: trogonai_harness_host::CancelToken::new(),
        }
    }

    fn client<'a>(&'a self, launcher: &'a HostProcesses) -> ClientHost<'a> {
        ClientHost {
            roots: &self.roots,
            current_process: &self.current_process,
            environment: &self.environment,
            listeners: &self.listeners,
            process_provider: &self.process_provider,
            host_launcher: launcher,
            clock: &self.clock,
            timer: &self.timer,
            cancel: &self.cancel,
        }
    }
}

fn drive_until(runtime: &mut Runtime<'_>, correlation: CorrelationId) -> Completion {
    block_on(async {
        loop {
            let completion = runtime.drive().await;
            if completion.correlation_id == Some(correlation) {
                break completion;
            }
        }
    })
}

/// One request answered and its outcome consumed, so the reservation it
/// held is free again.
fn exchange(runtime: &mut Runtime<'_>, request: ActionRequest) -> Completion {
    let correlation = runtime.next_correlation_id();
    runtime
        .admit(correlation, request)
        .expect("a runtime with nothing outstanding admits a request");
    drive_until(runtime, correlation);
    let completion = runtime
        .take_completion_for(correlation)
        .expect("a driven completion is held until it is consumed");
    assert!(
        runtime.take_completion_for(correlation).is_none(),
        "a completion is consumed exactly once"
    );
    completion
}

fn outcome(completion: &Completion) -> &ActionOutcome {
    assert_eq!(
        completion.kind,
        CompletionKind::Response,
        "the host never answered: {completion:?}"
    );
    let frame = completion.frame.as_ref().expect("a response carries a frame");
    let MessagePayload::Response(outcome) = frame.payload() else {
        panic!("a response frame carries a response: {completion:?}");
    };
    outcome
}

fn success(completion: &Completion) -> &ActionResult {
    match outcome(completion) {
        ActionOutcome::Success(result) => result,
        ActionOutcome::Failure(failure) => panic!("the host refused the request: {failure:?}"),
    }
}

fn failure_code(completion: &Completion) -> StructuredErrorCode {
    match outcome(completion) {
        ActionOutcome::Failure(failure) => failure.code,
        ActionOutcome::Success(result) => panic!("the host was expected to refuse: {result:?}"),
    }
}

struct NativeProofSource(trogonai_harness_host_native::entropy::SystemEntropy);

impl ProofSource for NativeProofSource {
    fn proof_bytes(&mut self) -> [u8; 32] {
        let mut bytes = [0_u8; 32];
        self.0.fill(&mut bytes);
        bytes
    }
}

fn mint(workspace: &Path) -> (StartPersistence, AuthorityClaim) {
    mint_for(workspace, Backend::Native)
}

fn mint_for(workspace: &Path, backend: Backend) -> (StartPersistence, AuthorityClaim) {
    let cwd = workspace.to_string_lossy().into_owned();
    let persistence = mint_start_persistence(
        &mut NativeProofSource(
            trogonai_harness_host_native::entropy::SystemEntropy::open().expect("this machine has an entropy device"),
        ),
        AuthorityPreparation {
            principal: Principal {
                profile_user: AuthorityText::new(
                    trogonai_harness_host_native::profile_user().expect("this machine has a profile identity"),
                )
                .expect("the profile identity is bounded text"),
                durable_session_id: SessionId::new(OWNER_SESSION).expect("a static session id"),
                workspace_root: AuthorityText::new(cwd.clone()).expect("bounded workspace"),
                cwd: AuthorityText::new(cwd).expect("bounded cwd"),
                transport_role: TransportRole::Headless,
                backend,
                lifetime: TerminalLifetime::Session,
            },
            actor: ActorRole::Agent,
            controls: AllowedControls::full(),
            repeated_probes: Vec::new(),
        },
    )
    .expect("native entropy mints terminal authority");
    let claim = AuthorityClaim {
        principal: persistence.grant().principal().clone(),
        actor: persistence.grant().actor(),
        generation: persistence.grant().generation(),
        proof: persistence.proof(),
        process_owner: None,
    };
    (persistence, claim)
}

fn bash() -> ShellSpec {
    ShellSpec::Executable {
        path: ShellPath::new("/bin/bash").expect("bash lives somewhere"),
        clean_start: true,
    }
}

fn start_request(
    workspace: &Path,
    command: Option<&str>,
    wait: StartWait,
    dimensions: Option<Dimensions>,
) -> (StartRequest, AuthorityClaim) {
    start_request_with_shell(workspace, command, wait, dimensions, bash())
}

fn start_request_with_shell(
    workspace: &Path,
    command: Option<&str>,
    wait: StartWait,
    dimensions: Option<Dimensions>,
    shell: ShellSpec,
) -> (StartRequest, AuthorityClaim) {
    let (persistence, claim) = mint(workspace);
    let target = match command {
        Some(command) => StartTarget::Command {
            command: CommandText::new(command.to_owned()).expect("a bounded command"),
            wait,
        },
        None => StartTarget::Shell { wait: Some(wait) },
    };
    let request = StartRequest::new(
        AbsolutePath::new(workspace.to_string_lossy().into_owned()).expect("an absolute cwd"),
        target,
        shell,
        Backend::Native,
        None,
        dimensions,
        Some(persistence),
    )
    .expect("the grant was minted for this cwd and backend");
    (request, claim)
}

struct Started {
    session_id: SessionId,
    outcome: ReturnOutcome,
    authority: AuthorityClaim,
}

fn start(
    runtime: &mut Runtime<'_>,
    workspace: &Path,
    command: Option<&str>,
    wait: StartWait,
    dimensions: Option<Dimensions>,
) -> Started {
    let (request, authority) = start_request(workspace, command, wait, dimensions);
    start_with_request(runtime, request, authority)
}

fn start_with_shell(
    runtime: &mut Runtime<'_>,
    workspace: &Path,
    command: Option<&str>,
    wait: StartWait,
    dimensions: Option<Dimensions>,
    shell: ShellSpec,
) -> Started {
    let (request, authority) = start_request_with_shell(workspace, command, wait, dimensions, shell);
    start_with_request(runtime, request, authority)
}

fn start_with_request(runtime: &mut Runtime<'_>, request: StartRequest, authority: AuthorityClaim) -> Started {
    let completion = exchange(runtime, ActionRequest::Start(Box::new(request)));
    let ActionResult::Start(result) = success(&completion) else {
        panic!("a start answers with a start: {completion:?}");
    };
    Started {
        session_id: result.session.session_id.clone(),
        outcome: result.outcome,
        authority,
    }
}

fn until(condition: ReturnCondition, ceiling_ms: u64) -> StartWait {
    StartWait::Until {
        condition,
        ceiling_ms: NonZeroU64::new(ceiling_ms).expect("a positive ceiling"),
    }
}

fn matching(text: &str) -> ReturnCondition {
    ReturnCondition::Match(MatchPattern::new(text.to_owned()).expect("a bounded pattern"))
}

fn screen(runtime: &mut Runtime<'_>, started: &Started) -> RenderSnapshot {
    let completion = exchange(
        runtime,
        ActionRequest::Screen(ScreenRequest {
            session_id: started.session_id.clone(),
            authority: Some(started.authority.clone()),
        }),
    );
    let ActionResult::Screen(result) = success(&completion) else {
        panic!("a screen answers with a screen: {completion:?}");
    };
    result.snapshot.clone()
}

fn screen_rows(snapshot: &RenderSnapshot) -> Vec<String> {
    let columns = usize::from(snapshot.dimensions().columns());
    snapshot
        .cells()
        .chunks(columns)
        .map(|row| {
            row.iter()
                .map(|cell| match cell.kind {
                    CellKind::Blank => " ",
                    _ => cell.text.as_str(),
                })
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

fn read_all(
    runtime: &mut Runtime<'_>,
    started: &Started,
) -> (Vec<u8>, trogonai_harness_terminal::result::SessionFacts) {
    let mut cursor = trogonai_harness_terminal::cursor::RawCursor::new(NonZeroU64::new(1).expect("one is not zero"), 0);
    let mut output = Vec::new();
    loop {
        let completion = exchange(
            runtime,
            ActionRequest::Read(ReadRequest {
                session_id: started.session_id.clone(),
                cursor,
                authority: Some(started.authority.clone()),
            }),
        );
        let ActionResult::Read(read) = success(&completion) else {
            panic!("a read answers with a read: {completion:?}");
        };
        output.extend_from_slice(read.output());
        let end = read.session().output.cursor();
        let next = read.raw_range().map_or(end, |range| range.end());
        if next == end || read.output().is_empty() {
            return (output, read.session().clone());
        }
        cursor = next;
    }
}

fn write(runtime: &mut Runtime<'_>, started: &Started, payload: WritePayload) -> Completion {
    let writing = |intent| {
        ActionRequest::Write(WriteRequest {
            session_id: started.session_id.clone(),
            intent,
            authority: Some(started.authority.clone()),
        })
    };
    success(&exchange(runtime, writing(WriteIntent::Acquire)));
    exchange(runtime, writing(WriteIntent::Use(payload)))
}

fn wait_for(runtime: &mut Runtime<'_>, started: &Started, condition: ReturnCondition) -> ReturnOutcome {
    let completion = exchange(
        runtime,
        ActionRequest::Wait(WaitRequest {
            session_id: started.session_id.clone(),
            return_when: condition,
            safety_ceiling_ms: NonZeroU64::new(8_000).expect("a positive ceiling"),
            authority: Some(started.authority.clone()),
        }),
    );
    let ActionResult::Wait(result) = success(&completion) else {
        panic!("a wait answers with a wait: {completion:?}");
    };
    result.outcome
}

fn close(runtime: &mut Runtime<'_>, started: &Started, policy: ClosePolicy) -> Completion {
    exchange(
        runtime,
        ActionRequest::Close(CloseRequest {
            session_id: started.session_id.clone(),
            policy,
            authority: Some(started.authority.clone()),
        }),
    )
}

fn wait_until(within: Duration, mut reached: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if reached() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    reached()
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap_or_else(|error| panic!("{} exists: {error}", path.display()))
        .mode()
        & 0o777
}

fn identity_pid(identity: &str) -> i32 {
    let value: serde_json::Value = serde_json::from_str(identity).expect("the identity is JSON");
    value["pid"]
        .as_str()
        .and_then(|pid| pid.parse().ok())
        .expect("the identity names its pid")
}

fn process_alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid).is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

fn screen_on_unknown_session() -> ActionRequest {
    ActionRequest::Screen(ScreenRequest {
        session_id: SessionId::new("terminal-retention").expect("a static session id"),
        authority: None,
    })
}

fn protocol_environment(minimum: u16, current: u16, capabilities: u64) -> Vec<(String, String)> {
    vec![
        ("TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_MIN".into(), minimum.to_string()),
        (
            "TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_CURRENT".into(),
            current.to_string(),
        ),
        (
            "TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_CAPABILITIES".into(),
            capabilities.to_string(),
        ),
    ]
}

fn launcher_with(home: &Home, environment: &[(String, String)]) -> HostProcesses {
    let borrowed: Vec<(&str, &str)> = environment
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    HostProcesses::new(home, &borrowed)
}

/// A peer speaking whatever protocol range it claims, over the host's own
/// socket.
struct RawPeer {
    stream: UnixStream,
}

struct RawHandshake {
    peer: RawPeer,
    reply_revision: u16,
    host: ProtocolHello,
}

impl RawPeer {
    fn handshake(endpoint: &Path, minimum: u16, current: u16, capabilities: u64) -> RawHandshake {
        let stream = UnixStream::connect(endpoint).expect("the host's socket accepts its owner");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("a read timeout can be set");
        let mut peer = Self { stream };
        let hello = ProtocolHello::new(
            ProtocolRange::new(std::num::NonZeroU16::new(minimum).expect("a positive minimum"), current)
                .expect("an ordered range"),
            ProtocolCapabilities::from_bits(capabilities),
            ProtocolCapabilities::from_bits(0),
        )
        .expect("a consistent hello");
        peer.send(
            &encode_frame(
                COMPATIBILITY_HELLO_REVISION,
                ProtocolCapabilities::from_bits(0),
                None,
                &MessagePayload::Hello(hello),
            )
            .expect("a hello encodes"),
        );
        let reply = peer.receive().expect("the host greets every owner peer");
        let MessagePayload::Hello(host) = *reply.payload() else {
            panic!("the host answers a greeting with a greeting: {reply:?}");
        };
        RawHandshake {
            reply_revision: reply.envelope().revision(),
            host,
            peer,
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).expect("the host accepts a frame");
    }

    fn receive(&mut self) -> Option<HostMessage> {
        let mut header = vec![0_u8; HEADER_LEN];
        if self.stream.read_exact(&mut header).is_err() {
            return None;
        }
        let parsed =
            trogonai_harness_terminal::frame::FrameHeader::decode(&header).expect("the host sends valid headers");
        let mut payload = vec![0_u8; parsed.payload_len() as usize];
        self.stream
            .read_exact(&mut payload)
            .expect("a frame's payload follows its header");
        header.extend_from_slice(&payload);
        Some(decode_frame(&header).expect("the host sends valid frames"))
    }

    fn request(&mut self, revision: u16, claimed: u64, correlation: u64, request: ActionRequest) -> ActionOutcome {
        let correlation = CorrelationId::new(NonZeroU64::new(correlation).expect("a positive correlation"));
        self.send(
            &encode_frame(
                revision,
                ProtocolCapabilities::from_bits(claimed),
                Some(correlation),
                &MessagePayload::Request(Box::new(request)),
            )
            .expect("a request encodes"),
        );
        let reply = self.receive().expect("the host answers a request");
        assert_eq!(reply.envelope().revision(), revision);
        let MessagePayload::Response(outcome) = reply.payload() else {
            panic!("the host answers a request with a response: {reply:?}");
        };
        (**outcome).clone()
    }

    fn closed_by_host(&mut self) -> bool {
        let mut byte = [0_u8; 1];
        matches!(self.stream.read(&mut byte), Ok(0))
    }
}

macro_rules! real_host_test {
    ($(#[$meta:meta])* fn $name:ident() $body:block) => {
        $(#[$meta])*
        #[cfg_attr(
            trogonai_skip_release_pty_tests,
            ignore = "TROGONAI_AGENT_SKIP_RELEASE_PTY_TESTS=1: this environment may not spawn a real terminal host"
        )]
        #[test]
        fn $name() $body
    };
}

real_host_test! {
    fn every_unconsumed_outcome_stays_reserved_through_the_exact_capacity_and_is_consumed_once() {
        let home = Home::create("retention");
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "300")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let capacity = trogonai_harness_terminal::host_policy::OUTCOME_CAPACITY as u64;
        let mut correlations = Vec::new();
        for _ in 0..capacity {
            let correlation = runtime.next_correlation_id();
            runtime
                .admit(correlation, screen_on_unknown_session())
                .expect("an unconsumed outcome below capacity leaves room");
            assert_eq!(
                runtime.admit(correlation, screen_on_unknown_session()),
                Err(AdmissionError::DuplicateCorrelation),
                "a live correlation cannot be admitted twice"
            );
            drive_until(&mut runtime, correlation);
            correlations.push(correlation);
        }
        assert_eq!(launcher.children.lock().unwrap().len(), 1, "the lazy client started one host");

        let boundary = runtime.next_correlation_id();
        assert_eq!(
            runtime.admit(boundary, screen_on_unknown_session()),
            Err(AdmissionError::QueueFull),
            "every reserved outcome still holds its place at the exact capacity"
        );

        for correlation in &correlations {
            let completion = runtime
                .take_completion_for(*correlation)
                .expect("every unconsumed outcome was retained");
            assert_eq!(failure_code(&completion), StructuredErrorCode::AuthorityDenied);
            assert!(
                runtime.take_completion_for(*correlation).is_none(),
                "an outcome is consumed exactly once"
            );
        }
        assert!(runtime.take_completion().is_none());

        let reused = exchange(&mut runtime, screen_on_unknown_session());
        assert_eq!(failure_code(&reused), StructuredErrorCode::AuthorityDenied);
        drop(runtime);
        assert!(
            launcher.wait_all_exit(HOST_WAIT),
            "the idle host retires once its client is done"
        );
    }
}

real_host_test! {
    fn an_accepted_request_failing_at_any_host_point_settles_once_and_later_mutation_progresses() {
        for point in [
            "task_allocation",
            "worker_start",
            "result_allocation",
            "operation_execution",
            "response_encoding",
            "response_write",
        ] {
            let home = Home::create("failure");
            let launcher = HostProcesses::new(
                &home,
                &[
                    ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "300"),
                    ("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_POINT", point),
                    ("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_CORRELATION", "1"),
                ],
            );
            let seams = Seams::new(&home);
            let client = seams.client(&launcher);
            let mut runtime = Runtime::new(&client);
            let session_id = SessionId::new("terminal-failure").expect("a static session id");
            let write = |text: &str| {
                ActionRequest::Write(WriteRequest {
                    session_id: session_id.clone(),
                    intent: WriteIntent::Use(WritePayload::text(text).expect("bounded text")),
                    authority: None,
                })
            };
            let first_request = if matches!(point, "task_allocation" | "worker_start") {
                write("first")
            } else {
                ActionRequest::Screen(ScreenRequest {
                    session_id: session_id.clone(),
                    authority: None,
                })
            };

            let first = exchange(&mut runtime, first_request);
            assert_eq!(
                first.kind,
                CompletionKind::Disconnected,
                "{point}: an accepted failure settles its exchange as a disconnect: {first:?}"
            );
            let identity = home.identity().expect("the host that failed is still published");

            let later = exchange(&mut runtime, write("second"));
            assert_eq!(
                failure_code(&later),
                StructuredErrorCode::AuthorityDenied,
                "{point}: a later mutation still reaches the host"
            );
            assert_eq!(
                home.identity().as_deref(),
                Some(identity.as_str()),
                "{point}: the same host answered the later mutation"
            );
            assert_eq!(launcher.children.lock().unwrap().len(), 1, "{point}: no replacement host");
            drop(runtime);
            assert!(launcher.wait_all_exit(HOST_WAIT), "{point}: the idle host retires");
        }
    }
}

real_host_test! {
    fn a_live_host_on_an_incompatible_revision_answers_structurally_and_keeps_its_identity() {
        for (minimum, current, capabilities) in [(2, 3, 3), (6, 6, 31)] {
            let home = Home::create("incompatible-host");
            let launcher = launcher_with(&home, &[
                protocol_environment(minimum, current, capabilities),
                vec![("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS".into(), "800".into())],
            ]
            .concat());
            let identity = launcher.spawn_and_wait_ready(&home);
            let seams = Seams::new(&home);
            let client = seams.client(&launcher);
            let mut runtime = Runtime::new(&client);

            for _ in 0..2 {
                let rejected = exchange(&mut runtime, screen_on_unknown_session());
                assert_eq!(rejected.kind, CompletionKind::Unavailable, "{rejected:?}");
                let incompatibility = rejected
                    .incompatibility
                    .expect("an unavailable host says why");
                assert_eq!(incompatibility.reason, IncompatibilityReason::RevisionMismatch);
                assert_eq!(incompatibility.client_range, ProtocolRange::LOCAL);
                assert_eq!(
                    (incompatibility.host_range.minimum(), incompatibility.host_range.current()),
                    (minimum, current)
                );
            }
            let raw = RawPeer::handshake(
                &home.endpoint(),
                ProtocolRange::LOCAL.minimum(),
                ProtocolRange::LOCAL.current(),
                31,
            );
            assert_eq!(raw.reply_revision, COMPATIBILITY_HELLO_REVISION);
            assert_eq!(
                (raw.host.range().minimum(), raw.host.range().current()),
                (minimum, current)
            );

            assert_eq!(launcher.children.lock().unwrap().len(), 1, "the live host is never replaced");
            assert_eq!(launcher.running(), 1, "the incompatible host keeps running");
            assert_eq!(home.identity().as_deref(), Some(identity.as_str()));
            assert!(home.endpoint().exists());
            drop(runtime);
            assert!(launcher.wait_all_exit(HOST_WAIT));
            assert_eq!(launcher.exit_codes(), [Some(0)]);
        }
    }
}

const TREE_SIGNALS: u64 = ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS.bits();
const GENERATIONS: u64 = ProtocolCapabilities::AUTHORITY_GENERATIONS.bits();

fn raw_start(workspace: &Path, command: &str) -> ActionRequest {
    let (request, _) = start_request(workspace, Some(command), StartWait::Started, None);
    ActionRequest::Start(Box::new(request))
}

fn raw_failure(outcome: &ActionOutcome) -> StructuredErrorCode {
    match outcome {
        ActionOutcome::Failure(failure) => failure.code,
        ActionOutcome::Success(result) => panic!("the host was expected to refuse: {result:?}"),
    }
}

real_host_test! {
    fn a_previous_revision_host_serves_this_client_and_refuses_a_start_before_any_side_effect() {
        let home = Home::create("previous-host");
        let workspace = home.workspace();
        let launcher = launcher_with(&home, &[
            protocol_environment(3, 4, 3),
            vec![("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS".into(), "800".into())],
        ]
        .concat());
        let identity = launcher.spawn_and_wait_ready(&home);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let looked = exchange(&mut runtime, screen_on_unknown_session());
        assert_eq!(failure_code(&looked), StructuredErrorCode::AuthorityDenied);

        let (request, _) = start_request(&workspace, Some("echo never"), StartWait::Started, None);
        let refused = exchange(&mut runtime, ActionRequest::Start(Box::new(request)));
        assert!(
            refused.is_missing_capability(ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS),
            "a start the host cannot sign is refused on this side: {refused:?}"
        );
        assert!(home.terminal_records().is_empty(), "a refused start leaves no record");

        let raw = RawPeer::handshake(&home.endpoint(), 4, 5, ProtocolCapabilities::KNOWN.bits());
        assert_eq!((raw.host.range().minimum(), raw.host.range().current()), (3, 4));
        let mut peer = raw.peer;
        let host_side = peer.request(4, GENERATIONS | TREE_SIGNALS, 1, raw_start(&workspace, "echo never"));
        assert_eq!(raw_failure(&host_side), StructuredErrorCode::UnsupportedHost);
        assert!(home.terminal_records().is_empty(), "the host refuses before any start side effect");

        assert_eq!(launcher.children.lock().unwrap().len(), 1);
        assert_eq!(home.identity().as_deref(), Some(identity.as_str()));
        drop(peer);
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

real_host_test! {
    fn a_host_without_tree_signals_refuses_start_and_force_close_yet_serves_what_it_can() {
        let home = Home::create("signal-limited");
        let workspace = home.workspace();
        let limited = ProtocolCapabilities::KNOWN.bits() & !TREE_SIGNALS;
        let launcher = launcher_with(&home, &[
            protocol_environment(4, 5, limited),
            vec![("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS".into(), "800".into())],
        ]
        .concat());
        let identity = launcher.spawn_and_wait_ready(&home);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let (request, _) = start_request(&workspace, Some("echo never"), StartWait::Started, None);
        let refused = exchange(&mut runtime, ActionRequest::Start(Box::new(request)));
        assert_eq!(refused.missing_capabilities, ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS);
        assert!(home.terminal_records().is_empty(), "a refused start leaves no record");

        let raw = RawPeer::handshake(&home.endpoint(), 4, 5, limited);
        assert_eq!(raw.host.capabilities().bits(), limited);
        let mut peer = raw.peer;
        let (request, authority) =
            start_request(&workspace, Some("exec sleep 30"), StartWait::Started, None);
        let ActionOutcome::Success(ActionResult::Start(started)) =
            peer.request(5, GENERATIONS, 1, ActionRequest::Start(Box::new(request)))
        else {
            panic!("a start that only needs authority generations is served");
        };
        let started = Started {
            session_id: started.session.session_id.clone(),
            outcome: started.outcome,
            authority,
        };
        assert_eq!(started.outcome, ReturnOutcome::Started);
        drop(peer);

        let forced = close(&mut runtime, &started, ClosePolicy::Force);
        assert_eq!(forced.missing_capabilities, ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS);
        let inspected = exchange(
            &mut runtime,
            ActionRequest::Inspect(InspectRequest {
                session_id: started.session_id.clone(),
                authority: Some(started.authority.clone()),
            }),
        );
        let ActionResult::Inspect(inspect) = success(&inspected) else {
            panic!("an inspect answers with an inspect");
        };
        assert_eq!(inspect.session.lifecycle, Lifecycle::Running, "a refused force close touched nothing");

        let graceful = close(&mut runtime, &started, ClosePolicy::Graceful);
        let ActionResult::Close(closed) = success(&graceful) else {
            panic!("a close answers with a close");
        };
        assert_eq!(closed.session.lifecycle, Lifecycle::Closed);
        assert_eq!(home.identity().as_deref(), Some(identity.as_str()));
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

real_host_test! {
    fn the_current_host_serves_a_previous_revision_client_and_refuses_an_incompatible_one() {
        let home = Home::create("previous-client");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        let identity = launcher.spawn_and_wait_ready(&home);

        let raw = RawPeer::handshake(&home.endpoint(), 3, 4, ProtocolCapabilities::KNOWN.bits());
        assert_eq!(raw.host.range(), ProtocolRange::LOCAL);
        let mut peer = raw.peer;
        let claimed = GENERATIONS | TREE_SIGNALS;
        let (request, authority) =
            start_request(&workspace, Some("echo previous-client"), until(ReturnCondition::Exit, 8_000), None);
        let ActionOutcome::Success(ActionResult::Start(started)) =
            peer.request(4, claimed, 1, ActionRequest::Start(Box::new(request)))
        else {
            panic!("a previous-revision client can start a session");
        };
        assert_eq!(started.outcome, ReturnOutcome::Exited(0));
        let session_id = started.session.session_id.clone();
        let ActionOutcome::Success(ActionResult::Inspect(inspect)) = peer.request(
            4,
            GENERATIONS,
            2,
            ActionRequest::Inspect(InspectRequest {
                session_id: session_id.clone(),
                authority: Some(authority.clone()),
            }),
        ) else {
            panic!("a previous-revision client can inspect its session");
        };
        assert_eq!(
            inspect.command.as_ref().map(CommandText::as_str),
            Some("echo previous-client")
        );
        let ActionOutcome::Success(ActionResult::Close(closed)) = peer.request(
            4,
            claimed,
            3,
            ActionRequest::Close(CloseRequest {
                session_id,
                policy: ClosePolicy::Force,
                authority: Some(authority),
            }),
        ) else {
            panic!("a previous-revision client can close its session");
        };
        assert_eq!(closed.session.lifecycle, Lifecycle::Closed);
        drop(peer);

        let old = RawPeer::handshake(&home.endpoint(), 2, 3, ProtocolCapabilities::KNOWN.bits());
        assert_eq!(old.reply_revision, 3, "the host answers in a revision the old peer reads");
        assert_eq!(old.host.range(), ProtocolRange::LOCAL, "the old peer learns what the host speaks");
        let mut old = old.peer;
        assert!(old.closed_by_host(), "the host ends a connection it cannot serve");

        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);
        let after = exchange(&mut runtime, screen_on_unknown_session());
        assert_eq!(failure_code(&after), StructuredErrorCode::AuthorityDenied);
        assert_eq!(launcher.children.lock().unwrap().len(), 1);
        assert_eq!(home.identity().as_deref(), Some(identity.as_str()));
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

real_host_test! {
    fn each_protocol_fixture_advertises_its_exact_range_and_capabilities() {
        type Advertised = (u16, u16, u64);
        let fixtures: [(&str, Option<Advertised>, Advertised); 5] = [
            ("default", None, (4, 5, 31)),
            ("incompatible", Some((2, 3, 3)), (2, 3, 3)),
            ("previous", Some((3, 4, 3)), (3, 4, 3)),
            ("signal-limited", Some((4, 5, 15)), (4, 5, 15)),
            ("current-checkpoint", Some((4, 5, 31)), (4, 5, 31)),
        ];
        for (name, advertised, (minimum, current, capabilities)) in fixtures {
            let home = Home::create(&format!("fixture-{name}"));
            let mut environment = vec![("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS".to_owned(), "300".to_owned())];
            if let Some((minimum, current, capabilities)) = advertised {
                environment.extend(protocol_environment(minimum, current, capabilities));
            }
            let launcher = launcher_with(&home, &environment);
            launcher.spawn_and_wait_ready(&home);
            let raw = RawPeer::handshake(&home.endpoint(), minimum, current, capabilities);
            assert_eq!(
                (raw.host.range().minimum(), raw.host.range().current(), raw.host.capabilities().bits()),
                (minimum, current, capabilities),
                "{name}"
            );
            drop(raw);
            assert!(launcher.wait_all_exit(HOST_WAIT), "{name}");
            assert_eq!(launcher.exit_codes(), [Some(0)], "{name}");
        }
    }
}

fn long_parent(label: &str) -> PathBuf {
    let parent = std::env::temp_dir().join(format!(
        "trogonai-host-contract-long-{label}-{}-{}",
        std::process::id(),
        "x".repeat(96)
    ));
    std::fs::create_dir_all(&parent).expect("a long scratch parent can be created");
    parent
}

real_host_test! {
    fn a_revision_four_client_without_tmux_recovery_cannot_start_a_tmux_session() {
        let home = Home::create("no-tmux-recovery");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        launcher.spawn_and_wait_ready(&home);
        let without_recovery = GENERATIONS | ProtocolCapabilities::SCREEN_CHECKPOINTS.bits();
        let raw = RawPeer::handshake(&home.endpoint(), 4, 4, without_recovery);
        let mut peer = raw.peer;
        let (persistence, _) = mint_for(&workspace, Backend::Tmux);
        let request = StartRequest::new(
            AbsolutePath::new(workspace.to_string_lossy().into_owned()).expect("an absolute cwd"),
            StartTarget::Command {
                command: CommandText::new("exit 0".to_owned()).expect("a bounded command"),
                wait: until(ReturnCondition::Exit, 2_000),
            },
            bash(),
            Backend::Tmux,
            None,
            Some(dimensions(24, 80)),
            Some(persistence),
        )
        .expect("the grant was minted for this cwd and backend");
        let refused = peer.request(4, GENERATIONS, 133, ActionRequest::Start(Box::new(request)));
        assert_eq!(raw_failure(&refused), StructuredErrorCode::ProtocolIncompatible);
        let endpoint_dir = home.endpoint().parent().expect("the endpoint has a directory").to_path_buf();
        assert!(!endpoint_dir.join("tmux.sock").exists());
        drop(peer);
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert_eq!(launcher.exit_codes(), [Some(0)]);
    }
}

struct RemoveOnDrop(Vec<PathBuf>);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

real_host_test! {
    fn contending_hosts_leave_one_owner_only_host_that_retires_its_socket_and_identity() {
        // Keep the canonical profile socket below macOS's 104-byte limit.
        let home = Home::create_in(Path::new("/tmp"), "s");
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        for _ in 0..4 {
            launcher.spawn();
        }
        assert!(
            wait_until(HOST_WAIT, || launcher.running() == 1 && home.identity().is_some()),
            "exactly one contender keeps running"
        );
        let identity = home.identity().expect("the survivor published itself");
        assert!(process_alive(identity_pid(&identity)));

        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);
        let answered = exchange(&mut runtime, screen_on_unknown_session());
        assert_eq!(failure_code(&answered), StructuredErrorCode::AuthorityDenied);
        assert_eq!(launcher.children.lock().unwrap().len(), 4, "the client joined the survivor");
        assert_eq!(home.identity().as_deref(), Some(identity.as_str()));

        let selection = home.selection();
        assert!(!selection.uses_fallback);
        for dir in [home.path().join(".trogonai-agent"), home.authority_root(), selection.transport_root.clone()] {
            assert_eq!(mode(&dir), 0o700, "{} is owner-only", dir.display());
        }
        for file in [home.lock_path(), home.identity_path(), home.endpoint()] {
            assert_eq!(mode(&file) & 0o077, 0, "{} is owner-only", file.display());
        }

        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert!(!home.endpoint().exists(), "a retired host removes its socket");
        assert!(home.identity().is_none(), "a retired host removes its identity");
        assert!(home.lock_path().exists(), "the lock file stays for the next host");
    }
}

real_host_test! {
    fn long_homes_get_distinct_private_fallback_sockets_that_each_answer() {
        let parent = long_parent("fallback");
        let homes = [Home::create_in(&parent, "a"), Home::create_in(&parent, "b")];
        let selections = homes.each_ref().map(Home::selection);
        let _cleanup = RemoveOnDrop(
            selections
                .iter()
                .map(|selection| selection.transport_root.clone())
                .chain([parent.clone()])
                .collect(),
        );
        for (home, selection) in homes.iter().zip(&selections) {
            assert!(selection.uses_fallback, "{} is too long for its profile socket", home.path().display());
            assert_ne!(selection.transport_root, home.authority_root());
            assert!(selection.endpoint_path.as_os_str().len() < 104);
        }
        assert_ne!(selections[0].transport_root, selections[1].transport_root);

        let launchers = homes
            .each_ref()
            .map(|home| HostProcesses::new(home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]));
        for (home, launcher) in homes.iter().zip(&launchers) {
            let seams = Seams::new(home);
            let client = seams.client(launcher);
            let mut runtime = Runtime::new(&client);
            let answered = exchange(&mut runtime, screen_on_unknown_session());
            assert_eq!(failure_code(&answered), StructuredErrorCode::AuthorityDenied);
            let selection = home.selection();
            assert_eq!(mode(&selection.transport_root), 0o700);
            assert_eq!(mode(&selection.endpoint_path) & 0o077, 0);
            assert!(home.identity_path().starts_with(home.authority_root()));
        }
        assert_ne!(homes[0].identity(), homes[1].identity());
        for (home, launcher) in homes.iter().zip(&launchers) {
            assert!(launcher.wait_all_exit(HOST_WAIT));
            assert!(!home.endpoint().exists(), "each host removes only its own socket");
        }
    }
}

real_host_test! {
    fn a_redirected_or_public_fallback_socket_root_is_refused_without_touching_what_it_names() {
        let parent = long_parent("refusal");
        let outside = std::env::temp_dir().join(format!(
            "trogonai-host-contract-outside-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("the system clock is after 1970")
                .as_nanos()
        ));
        std::fs::create_dir_all(&outside).expect("an outside directory can be created");
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o700))
            .expect("the outside directory is private");
        std::fs::write(outside.join("host.sock"), b"foreign").expect("a foreign file can be written");

        let redirected = Home::create_in(&parent, "redirected");
        let public = Home::create_in(&parent, "public");
        let roots = [redirected.selection().transport_root, public.selection().transport_root];
        let _cleanup = RemoveOnDrop(
            roots
                .iter()
                .cloned()
                .chain([outside.clone(), parent.clone()])
                .collect(),
        );
        std::os::unix::fs::symlink(&outside, &roots[0]).expect("a redirect can be planted");
        std::fs::create_dir(&roots[1]).expect("a public root can be planted");
        std::fs::set_permissions(&roots[1], std::fs::Permissions::from_mode(0o755))
            .expect("the planted root is public");
        std::fs::write(roots[1].join("host.sock"), b"foreign").expect("a foreign file can be written");

        for (home, root) in [&redirected, &public].into_iter().zip(&roots) {
            let launcher = HostProcesses::new(home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "300")]);
            let seams = Seams::new(home);
            let client = seams.client(&launcher);
            let mut runtime = Runtime::new(&client);
            let refused = exchange(&mut runtime, screen_on_unknown_session());
            assert_ne!(refused.kind, CompletionKind::Response, "{refused:?}");
            assert!(launcher.wait_all_exit(HOST_WAIT), "a refusing host does not linger");
            assert!(home.identity().is_none(), "nothing was published behind {}", root.display());
            let planted = std::fs::symlink_metadata(root).expect("the planted root is left in place");
            assert_eq!(planted.file_type().is_symlink(), root == &roots[0]);
        }
        assert_eq!(std::fs::read(outside.join("host.sock")).expect("still there"), b"foreign");
        assert_eq!(std::fs::read_dir(&outside).expect("still there").count(), 1);
        assert_eq!(mode(&outside), 0o700);
        assert_eq!(std::fs::read(roots[1].join("host.sock")).expect("still there"), b"foreign");
        assert_eq!(mode(&roots[1]), 0o755);
    }
}

real_host_test! {
    fn a_dead_host_with_a_free_lock_is_replaced_by_the_next_client() {
        let home = Home::create("replacement");
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        let first = launcher.spawn_and_wait_ready(&home);
        let first_pid = identity_pid(&first);
        launcher.kill_all();
        assert!(!process_alive(first_pid));
        assert!(home.endpoint().exists(), "a killed host leaves its socket behind");
        assert!(home.identity().is_some(), "a killed host leaves its identity behind");

        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);
        let answered = exchange(&mut runtime, screen_on_unknown_session());
        assert_eq!(failure_code(&answered), StructuredErrorCode::AuthorityDenied);
        let second = home.identity().expect("the replacement published itself");
        assert_ne!(second, first);
        assert!(process_alive(identity_pid(&second)));
        assert_eq!(launcher.children.lock().unwrap().len(), 2);
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

fn dimensions(rows: u16, columns: u16) -> Dimensions {
    Dimensions::new(rows, columns).expect("in-range dimensions")
}

real_host_test! {
    fn a_real_pty_answers_a_cursor_query_and_lays_wide_text_out_in_paired_cells() {
        let home = Home::create("cursor-reply");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let started = start(
            &mut runtime,
            &workspace,
            Some(
                "stty raw -echo; printf '\\033[6n'; IFS= read -r -d R reply; stty sane; \
                 printf '\\345\\256\\275\\345\\255\\227\\n'; IFS= read -r line; \
                 printf 'reply:%sR input:%s\\n' \"$reply\" \"$line\"",
            ),
            until(matching("\u{5bbd}\u{5b57}"), 8_000),
            Some(dimensions(9, 37)),
        );
        assert_eq!(started.outcome, ReturnOutcome::ConditionMet);
        let accepted = write(&mut runtime, &started, WritePayload::text("later\n").expect("bounded"));
        let ActionResult::Write(accepted) = success(&accepted) else {
            panic!("a write answers with a write");
        };
        assert_eq!(accepted.accepted_bytes(), 6);
        assert_eq!(wait_for(&mut runtime, &started, ReturnCondition::Exit), ReturnOutcome::Exited(0));

        let (output, _) = read_all(&mut runtime, &started);
        let output = String::from_utf8_lossy(&output);
        let reply = output
            .split("reply:")
            .nth(1)
            .and_then(|rest| rest.split(" input:").next())
            .unwrap_or_else(|| panic!("the command reported its reply: {output:?}"));
        let position = reply
            .strip_prefix("\u{1b}[")
            .and_then(|rest| rest.strip_suffix('R'))
            .unwrap_or_else(|| panic!("the pty answered with a cursor position: {reply:?}"));
        let (row, column) = position.split_once(';').expect("a row and a column");
        assert!(row.parse::<u16>().is_ok_and(|row| (1..=9).contains(&row)), "{reply:?}");
        assert!(column.parse::<u16>().is_ok_and(|column| (1..=37).contains(&column)), "{reply:?}");
        assert!(output.contains(" input:later"), "the later input reached the command: {output:?}");

        let snapshot = screen(&mut runtime, &started);
        assert_eq!(snapshot.cells().len(), 9 * 37);
        let cells = snapshot.cells();
        let wide: Vec<usize> = (0..cells.len())
            .filter(|&index| cells[index].kind == CellKind::Wide)
            .collect();
        assert_eq!(wide.len(), 2, "both wide characters were laid out");
        for index in wide {
            assert_eq!(cells[index + 1].kind, CellKind::Continuation, "a wide cell owns the next column");
        }
        assert!(screen_rows(&snapshot).iter().any(|row| row.starts_with("reply:")));
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

real_host_test! {
    fn a_resize_keeps_the_written_grid_without_reflow_across_a_replacement_host() {
        let home = Home::create("resize");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let started = start(
            &mut runtime,
            &workspace,
            Some("printf abcdef; exec sleep 30"),
            until(matching("abcdef"), 8_000),
            Some(dimensions(2, 4)),
        );
        assert_eq!(started.outcome, ReturnOutcome::ConditionMet);
        assert_eq!(screen_rows(&screen(&mut runtime, &started)), ["abcd", "ef"]);

        let resized = exchange(
            &mut runtime,
            ActionRequest::Resize(ResizeRequest {
                session_id: started.session_id.clone(),
                dimensions: dimensions(2, 6),
                authority: Some(started.authority.clone()),
            }),
        );
        let ActionResult::Resize(_) = success(&resized) else {
            panic!("a resize answers with a resize");
        };
        let live = screen(&mut runtime, &started);
        assert_eq!(live.dimensions(), dimensions(2, 6));
        assert_eq!(screen_rows(&live), ["abcd", "ef"], "a resize does not reflow what was written");

        launcher.kill_all();
        let replaced = screen(&mut runtime, &started);
        assert_eq!(replaced.dimensions(), dimensions(2, 6));
        assert_eq!(screen_rows(&replaced), ["abcd", "ef"], "the durable screen keeps the resized grid");
        assert_eq!(launcher.children.lock().unwrap().len(), 2);
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

real_host_test! {
    fn text_keys_controls_and_paste_reach_an_interactive_shell_as_typed() {
        let home = Home::create("input");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let started = start(
            &mut runtime,
            &workspace,
            Some("PS1='ready> ' exec /bin/bash --noprofile --norc -i"),
            until(matching("ready> "), 8_000),
            None,
        );
        assert_eq!(started.outcome, ReturnOutcome::ConditionMet);
        let typed = |runtime: &mut Runtime<'_>, payload: WritePayload| -> u32 {
            let completion = write(runtime, &started, payload);
            let ActionResult::Write(result) = success(&completion) else {
                panic!("a write answers with a write");
            };
            result.accepted_bytes()
        };
        typed(&mut runtime, WritePayload::text("printf 'text-%s\\n' write").expect("bounded"));
        typed(&mut runtime, WritePayload::keys(vec![NamedKey::Enter]).expect("bounded"));
        assert_eq!(wait_for(&mut runtime, &started, matching("text-write")), ReturnOutcome::ConditionMet);

        typed(
            &mut runtime,
            WritePayload::text("stty raw -echo; printf 'ar%s\\n' med; head -c 9 | od -An -tx1 | tr -s ' '; stty sane")
                .expect("bounded"),
        );
        typed(&mut runtime, WritePayload::keys(vec![NamedKey::Enter]).expect("bounded"));
        assert_eq!(wait_for(&mut runtime, &started, matching("armed")), ReturnOutcome::ConditionMet);
        assert_eq!(
            typed(
                &mut runtime,
                WritePayload::controls(vec![ControlInput::new(b'c').expect("ctrl-c")]).expect("bounded"),
            ),
            1,
            "a control is one byte on the wire"
        );
        typed(&mut runtime, WritePayload::paste("pasted Z").expect("bounded"));
        let received = "03 70 61 73 74 65 64 20 5a";
        assert_eq!(wait_for(&mut runtime, &started, matching(received)), ReturnOutcome::ConditionMet);

        let closed = close(&mut runtime, &started, ClosePolicy::Force);
        let ActionResult::Close(closed) = success(&closed) else {
            panic!("a close answers with a close");
        };
        assert_eq!(closed.session.lifecycle, Lifecycle::Closed);
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

real_host_test! {
    fn arrows_reach_a_program_in_the_cursor_key_mode_it_asked_for() {
        let home = Home::create("cursor-keys");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let report = |mode: &str, name: &str| {
            format!("printf '{mode}armed-%s\\n' {name}; head -c 6 | od -An -tx1 | tr -s ' '")
        };
        let program = format!(
            "stty raw -echo; {}; {}; {}; sleep 60",
            report("", "first"),
            report("\\033[?1h", "application"),
            report("\\033[?1l", "normal"),
        );
        let started = start(&mut runtime, &workspace, Some(&program), until(matching("armed-first"), 8_000), None);
        assert_eq!(started.outcome, ReturnOutcome::ConditionMet);
        // The last pair differs, so that its report cannot be mistaken for the first one.
        for (keys, received, next) in [
            ([NamedKey::ArrowUp, NamedKey::ArrowRight], "1b 5b 41 1b 5b 43", Some("armed-application")),
            ([NamedKey::ArrowUp, NamedKey::ArrowRight], "1b 4f 41 1b 4f 43", Some("armed-normal")),
            ([NamedKey::ArrowDown, NamedKey::ArrowLeft], "1b 5b 42 1b 5b 44", None),
        ] {
            let pressed = write(
                &mut runtime,
                &started,
                WritePayload::keys(keys.to_vec()).expect("bounded"),
            );
            let ActionResult::Write(pressed) = success(&pressed) else {
                panic!("a write answers with a write");
            };
            assert_eq!(pressed.accepted_bytes(), 6);
            assert_eq!(wait_for(&mut runtime, &started, matching(received)), ReturnOutcome::ConditionMet);
            if let Some(next) = next {
                assert_eq!(wait_for(&mut runtime, &started, matching(next)), ReturnOutcome::ConditionMet);
            }
        }

        let closed = close(&mut runtime, &started, ClosePolicy::Force);
        assert!(matches!(success(&closed), ActionResult::Close(_)));
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

real_host_test! {
    fn output_larger_than_a_frame_reads_back_whole_across_raw_segment_pages() {
        let home = Home::create("large-output");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let length = 1_100_000;
        let started = start(
            &mut runtime,
            &workspace,
            Some(&format!("stty -opost; head -c {length} /dev/zero | tr '\\0' x")),
            until(ReturnCondition::Exit, 20_000),
            None,
        );
        assert_eq!(started.outcome, ReturnOutcome::Exited(0));
        let (output, facts) = read_all(&mut runtime, &started);
        let marks = output.iter().filter(|&&byte| byte == b'x').count();
        assert_eq!(marks, length, "every byte the command wrote reads back once");
        assert!(facts.output.raw_gap().is_none(), "nothing was dropped");
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

real_host_test! {
    fn a_replacement_host_reads_back_what_a_crashed_host_recorded_and_reports_it_lost() {
        let home = Home::create("crash");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let pid_file = workspace.join("command.pid");
        let started = start(
            &mut runtime,
            &workspace,
            Some(&format!("echo crash-marker; echo $$ > '{}'; exec sleep 300", pid_file.display())),
            until(matching("crash-marker"), 8_000),
            None,
        );
        assert_eq!(started.outcome, ReturnOutcome::ConditionMet);
        assert!(wait_until(HOST_WAIT, || pid_file.exists()));
        let command_pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("the command wrote its pid")
            .trim()
            .parse()
            .expect("a pid");
        assert!(process_alive(command_pid));

        launcher.kill_all();
        let _ = Command::new("kill")
            .args(["-KILL", &command_pid.to_string()])
            .status();
        assert!(wait_until(HOST_WAIT, || !process_alive(command_pid)));

        let (output, facts) = read_all(&mut runtime, &started);
        assert!(String::from_utf8_lossy(&output).contains("crash-marker"));
        assert_eq!(facts.lifecycle, Lifecycle::Lost);
        assert_eq!(launcher.children.lock().unwrap().len(), 2);
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}

fn child_pids(parent: i32) -> Vec<i32> {
    let listed = Command::new("pgrep")
        .arg("-P")
        .arg(parent.to_string())
        .output()
        .expect("pgrep lists a process's children");
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

real_host_test! {
    fn a_client_is_served_once_slow_startup_recovery_finishes_and_no_contender_takes_over() {
        let home = Home::create("slow-recovery");
        let lock_held = home.path().join("lock-held.marker");
        let lock_held_marker = lock_held.to_string_lossy().into_owned();
        let launcher = HostProcesses::new(&home, &[
            ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "350"),
            ("TROGONAI_AGENT_TERMINAL_TEST_STARTUP_RECOVERY_DELAY_MS", "2500"),
            ("TROGONAI_AGENT_TERMINAL_TEST_LOCK_HELD_MARKER", &lock_held_marker),
        ])
        .capturing_stderr();
        launcher.spawn();
        assert!(
            wait_until(HOST_WAIT, || lock_held.exists()),
            "the spawned host never reported holding the host lock"
        );
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let answered = exchange(&mut runtime, screen_on_unknown_session());
        assert_eq!(failure_code(&answered), StructuredErrorCode::AuthorityDenied);
        let owner = home.identity().expect("the recovering host published itself");
        assert_eq!(
            identity_pid(&owner),
            i32::try_from(launcher.children.lock().unwrap()[0].id()).unwrap(),
            "the host that held the lock through recovery is the one that serves"
        );
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert!(launcher.exit_codes().iter().all(|code| *code == Some(0)));
        assert_eq!(launcher.stderr(), "");
        assert!(!home.endpoint().exists());
        assert!(home.identity().is_none());
    }
}

real_host_test! {
    fn a_startup_recovery_failure_exits_silently_without_publishing_and_the_next_host_serves() {
        let home = Home::create("recovery-failure");
        let failing = HostProcesses::new(&home, &[
            ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "10000"),
            ("TROGONAI_AGENT_TERMINAL_TEST_STARTUP_RECOVERY_DELAY_MS", "1000"),
            ("TROGONAI_AGENT_TERMINAL_TEST_STARTUP_RECOVERY_FAILURE", "1"),
        ])
        .capturing_stderr();
        failing.spawn();
        assert!(failing.wait_all_exit(HOST_WAIT));
        assert_eq!(failing.exit_codes(), [Some(1)]);
        assert_eq!(failing.stderr(), "");
        assert!(!home.endpoint().exists(), "a host that never recovered never bound");
        assert!(home.identity().is_none(), "a host that never recovered never claimed ownership");

        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "300")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);
        let answered = exchange(&mut runtime, screen_on_unknown_session());
        assert_eq!(failure_code(&answered), StructuredErrorCode::AuthorityDenied);
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert_eq!(launcher.exit_codes(), [Some(0)]);
    }
}

real_host_test! {
    fn an_idle_host_whose_endpoint_directory_was_removed_still_exits_cleanly() {
        let home = Home::create("endpoint-removed");
        let launcher =
            HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "200")]).capturing_stderr();
        launcher.spawn_and_wait_ready(&home);
        let endpoint_dir = home.endpoint().parent().expect("the socket has a directory").to_path_buf();
        std::fs::remove_dir_all(&endpoint_dir).expect("the endpoint directory can be removed");

        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert_eq!(launcher.exit_codes(), [Some(0)]);
        assert_eq!(launcher.stderr(), "");
    }
}

real_host_test! {
    fn a_host_whose_listener_fails_with_a_stalled_peer_exits_bounded_and_is_replaced() {
        let home = Home::create("fatal-drain");
        let marker = home.path().join("fail-next-accept");
        let failing = HostProcesses::new(&home, &[
            ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "10000"),
            ("TROGONAI_AGENT_TERMINAL_TEST_ACCEPT_FAILURE_PATH", marker.to_str().expect("a UTF-8 home")),
        ])
        .capturing_stderr();
        failing.spawn_and_wait_ready(&home);
        let stalled = RawPeer::handshake(&home.endpoint(), 4, 5, ProtocolCapabilities::KNOWN.bits());
        std::fs::write(&marker, "fail\n").expect("the failure marker can be written");

        assert!(failing.wait_all_exit(HOST_WAIT), "a stalled peer does not hold a failed host open");
        assert_eq!(failing.exit_codes(), [Some(1)]);
        assert_eq!(failing.stderr(), "");
        drop(stalled);
        std::fs::remove_file(&marker).expect("the failure marker can be removed");

        let replacement = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "100")]);
        replacement.spawn_and_wait_ready(&home);
        assert!(replacement.wait_all_exit(HOST_WAIT));
        assert_eq!(replacement.exit_codes(), [Some(0)]);
        assert!(!home.endpoint().exists());
        assert!(home.identity().is_none());
    }
}

real_host_test! {
    fn a_client_reaching_an_idle_retiring_host_is_still_answered() {
        let home = Home::create("idle-retiring");
        let trace = home.path().join("idle-retirement.trace");
        let retiring = HostProcesses::new(&home, &[
            ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "50"),
            ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().expect("a UTF-8 home")),
            ("TROGONAI_AGENT_TRACE_SCOPES", "terminal_host"),
            ("TROGONAI_AGENT_TERMINAL_TEST_IDLE_EXIT_DELAY_MS", "3000"),
        ]);
        retiring.spawn();
        assert!(wait_until(HOST_WAIT, || std::fs::read_to_string(&trace)
            .is_ok_and(|text| text.contains("host retiring idle=true"))));

        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "700")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);
        let answered = exchange(&mut runtime, screen_on_unknown_session());
        assert_eq!(failure_code(&answered), StructuredErrorCode::AuthorityDenied);
        drop(runtime);
        assert!(retiring.wait_all_exit(HOST_WAIT));
        assert_eq!(retiring.exit_codes(), [Some(0)]);
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert!(wait_until(Duration::from_secs(2), || home.identity().is_none()));
    }
}

real_host_test! {
    fn a_start_whose_process_cannot_be_identified_fails_and_leaves_no_process_behind() {
        let home = Home::create("process-token");
        let workspace = home.workspace();
        let pid_file = home.path().join("token-target.pid");
        let launcher = HostProcesses::new(&home, &[
            ("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "30000"),
            ("TROGONAI_AGENT_TERMINAL_TEST_FAIL_PROCESS_TOKEN", "1"),
        ]);
        let identity = launcher.spawn_and_wait_ready(&home);
        let host_pid = identity_pid(&identity);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let command = format!(
            "printf '%s' \"$$\" > '{}'; exec /bin/sleep 30",
            pid_file.display()
        );
        let (request, _) =
            start_request(&workspace, Some(&command), until(ReturnCondition::Exit, 8_000), None);
        let refused = exchange(&mut runtime, ActionRequest::Start(Box::new(request)));
        assert_eq!(failure_code(&refused), StructuredErrorCode::ProcessIdentityUnavailable);
        if let Ok(text) = std::fs::read_to_string(&pid_file) {
            let target: i32 = text.trim().parse().expect("the target wrote its pid");
            assert!(wait_until(HOST_WAIT, || !process_alive(target)), "the unidentified target was killed");
        }
        assert!(
            wait_until(HOST_WAIT, || child_pids(host_pid).is_empty()),
            "the host reaped everything it started: {:?}",
            child_pids(host_pid)
        );
        drop(runtime);
        launcher.kill_all();
    }
}

fn wait_request(started: &Started, condition: ReturnCondition, ceiling_ms: u64) -> ActionRequest {
    ActionRequest::Wait(WaitRequest {
        session_id: started.session_id.clone(),
        return_when: condition,
        safety_ceiling_ms: NonZeroU64::new(ceiling_ms).expect("a positive ceiling"),
        authority: Some(started.authority.clone()),
    })
}

fn inspect_lifecycle(runtime: &mut Runtime<'_>, started: &Started) -> Lifecycle {
    let inspected = exchange(
        runtime,
        ActionRequest::Inspect(InspectRequest {
            session_id: started.session_id.clone(),
            authority: Some(started.authority.clone()),
        }),
    );
    let ActionResult::Inspect(inspect) = success(&inspected) else {
        panic!("an inspect answers with an inspect: {inspected:?}");
    };
    inspect.session.lifecycle
}

real_host_test! {
    fn waits_cancellation_resize_signals_and_close_act_on_the_session_not_the_connection() {
        let home = Home::create("session-scoped");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "200")]);
        let identity = launcher.spawn_and_wait_ready(&home);
        let host_pid = identity_pid(&identity);
        let mut control =
            RawPeer::handshake(&home.endpoint(), 4, 5, ProtocolCapabilities::KNOWN.bits()).peer;
        let claimed = GENERATIONS | TREE_SIGNALS;
        let (request, authority) = start_request(
            &workspace,
            Some(
                "exec /bin/sh -c 'trap \"printf term-trap; exit 37\" TERM; printf ready; while :; do s=$(stty size); [ \"$s\" = \"$p\" ] || printf \"size:%s;\" \"$s\"; p=$s; sleep 0.1; done'",
            ),
            until(matching("ready"), 5_000),
            Some(dimensions(12, 40)),
        );
        let ActionOutcome::Success(ActionResult::Start(result)) =
            control.request(5, claimed, 300_000, ActionRequest::Start(Box::new(request)))
        else {
            panic!("the control connection starts the session");
        };
        let started = Started {
            session_id: result.session.session_id.clone(),
            outcome: result.outcome,
            authority,
        };
        assert_eq!(started.outcome, ReturnOutcome::ConditionMet);
        std::thread::sleep(Duration::from_millis(350));
        assert!(home.endpoint().exists(), "a live session holds an idle host open");

        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut unrelated = Runtime::new(&client);
        assert_eq!(
            wait_for_with_ceiling(&mut unrelated, &started, matching("never-produced-terminal-marker"), 25),
            ReturnOutcome::SafetyCeiling
        );

        let pending = CorrelationId::new(NonZeroU64::new(301).expect("a positive correlation"));
        control.send(
            &encode_frame(
                5,
                ProtocolCapabilities::from_bits(GENERATIONS),
                Some(pending),
                &MessagePayload::Request(Box::new(wait_request(
                    &started,
                    ReturnCondition::Quiet(NonZeroU64::new(20_000).expect("a positive quiet")),
                    25_000,
                ))),
            )
            .expect("a wait encodes"),
        );
        std::thread::sleep(Duration::from_millis(500));
        control.send(
            &encode_frame(5, ProtocolCapabilities::from_bits(0), Some(pending), &MessagePayload::Cancel)
                .expect("a cancel encodes"),
        );
        let cancelled = control.receive().expect("a cancelled wait is answered");
        let MessagePayload::Response(outcome) = cancelled.payload() else {
            panic!("a cancelled wait answers with a response: {cancelled:?}");
        };
        let ActionOutcome::Success(ActionResult::Wait(cancelled)) = &**outcome else {
            panic!("a cancelled wait answers with a wait: {outcome:?}");
        };
        assert_eq!(cancelled.outcome, ReturnOutcome::Cancelled);
        assert_eq!(inspect_lifecycle(&mut unrelated, &started), Lifecycle::Running);

        let unknown = CorrelationId::new(NonZeroU64::new(999_999).expect("a positive correlation"));
        control.send(
            &encode_frame(5, ProtocolCapabilities::from_bits(0), Some(unknown), &MessagePayload::Cancel)
                .expect("a cancel encodes"),
        );
        let resized = exchange(
            &mut unrelated,
            ActionRequest::Resize(ResizeRequest {
                session_id: started.session_id.clone(),
                dimensions: dimensions(31, 97),
                authority: Some(started.authority.clone()),
            }),
        );
        let ActionResult::Resize(resized) = success(&resized) else {
            panic!("a resize answers with a resize: {resized:?}");
        };
        assert_eq!(resized.dimensions, dimensions(31, 97));
        assert_eq!(wait_for(&mut unrelated, &started, matching("size:31 97;")), ReturnOutcome::ConditionMet);

        let signalled = exchange(
            &mut unrelated,
            ActionRequest::Signal(SignalRequest {
                session_id: started.session_id.clone(),
                signal: Signal::Terminate,
                authority: Some(started.authority.clone()),
            }),
        );
        let ActionResult::Signal(signalled) = success(&signalled) else {
            panic!("a signal answers with a signal: {signalled:?}");
        };
        assert_eq!(signalled.signal, Signal::Terminate);
        assert_eq!(wait_for(&mut unrelated, &started, ReturnCondition::Exit), ReturnOutcome::Exited(37));
        let (output, _) = read_all(&mut unrelated, &started);
        assert!(String::from_utf8_lossy(&output).contains("term-trap"));
        let closed = close(&mut unrelated, &started, ClosePolicy::Graceful);
        let ActionResult::Close(closed) = success(&closed) else {
            panic!("a close answers with a close: {closed:?}");
        };
        assert_eq!(closed.session.lifecycle, Lifecycle::Closed);
        assert_eq!(
            control.request(5, GENERATIONS, 302, ActionRequest::Inspect(InspectRequest {
                session_id: started.session_id.clone(),
                authority: Some(started.authority.clone()),
            }))
            .action(),
            trogonai_harness_terminal::lifecycle::Action::Inspect,
            "the control connection survived a cancel for nothing it had asked"
        );

        let graceful = start(
            &mut unrelated,
            &workspace,
            Some("exec /bin/sh -c 'trap \"printf graceful-trap; exit 0\" TERM; printf \"graceful-ready pid:%s\" \"$$\"; while :; do sleep 0.1; done'"),
            until(matching("graceful-ready"), 8_000),
            None,
        );
        let (before, _) = read_all(&mut unrelated, &graceful);
        let before = String::from_utf8_lossy(&before).into_owned();
        let graceful_pid: i32 = before
            .split("pid:")
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|digits| digits.parse().ok())
            .unwrap_or_else(|| panic!("the target printed its pid: {before:?}"));
        let closed = close(&mut unrelated, &graceful, ClosePolicy::Graceful);
        let ActionResult::Close(closed) = success(&closed) else {
            panic!("a close answers with a close: {closed:?}");
        };
        assert_eq!(closed.session.lifecycle, Lifecycle::Closed);
        let stale = exchange(
            &mut unrelated,
            ActionRequest::Read(ReadRequest {
                session_id: graceful.session_id.clone(),
                cursor: trogonai_harness_terminal::cursor::RawCursor::new(NonZeroU64::new(1).expect("one is not zero"), 0),
                authority: Some(graceful.authority.clone()),
            }),
        );
        assert_eq!(failure_code(&stale), StructuredErrorCode::AuthorityDenied);
        assert!(wait_until(HOST_WAIT, || !process_alive(graceful_pid)));
        assert!(child_pids(host_pid).is_empty());

        drop(control);
        drop(unrelated);
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert_eq!(launcher.exit_codes(), [Some(0)]);
        assert!(!home.endpoint().exists());
    }
}

fn wait_for_with_ceiling(
    runtime: &mut Runtime<'_>,
    started: &Started,
    condition: ReturnCondition,
    ceiling_ms: u64,
) -> ReturnOutcome {
    let completion = exchange(runtime, wait_request(started, condition, ceiling_ms));
    let ActionResult::Wait(result) = success(&completion) else {
        panic!("a wait answers with a wait: {completion:?}");
    };
    result.outcome
}

real_host_test! {
    fn a_fresh_client_reloads_owner_scoped_authority_and_acts_with_it() {
        let home = Home::create("authority-reload");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "700")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let session_id = {
            let mut runtime = Runtime::new(&client);
            let started = start(
                &mut runtime,
                &workspace,
                Some("printf 'authority-reload-ready\\n'; sleep 30"),
                until(matching("authority-reload-ready"), 5_000),
                None,
            );
            assert_eq!(started.outcome, ReturnOutcome::ConditionMet);
            assert_eq!(started.authority.generation.value(), 1);
            started.session_id
        };
        let host_pid = identity_pid(&home.identity().expect("the host published itself"));

        let owner_dir = trogonai_harness_host::PrivateRoots::open_dir(
            &trogonai_harness_host_native::private_state::NativePrivateRoots,
            &home.path().join(".trogonai-agent/sessions").join(OWNER_SESSION),
        )
        .expect("the owning session's directory is private");
        let mut owner = block_on(trogonai_harness_session::child_store::SessionChildCapability::init(
            owner_dir,
            OWNER_SESSION,
            trogonai_harness_session::child_store::Mode::Writable,
        ))
        .expect("the owning session's capability opens");
        let held = block_on(trogonai_harness_terminal::store::reload_owner_authority_claim(
            &mut owner,
            trogonai_harness_terminal::store::OwnerAuthorityReload {
                terminal_session_id: session_id.clone(),
                profile_user: AuthorityText::new(
                    trogonai_harness_host_native::profile_user().expect("this machine has a profile identity"),
                )
                .expect("the profile identity is bounded text"),
                durable_session_id: SessionId::new(OWNER_SESSION).expect("a static session id"),
                workspace_root: AuthorityText::new(workspace.to_string_lossy().into_owned())
                    .expect("bounded workspace"),
                transport_role: TransportRole::Headless,
                actor: ActorRole::Agent,
            },
        ))
        .expect("the owner reloads the authority it filed");
        let reloaded = Started {
            session_id,
            outcome: ReturnOutcome::Started,
            authority: held.claim().clone(),
        };

        let mut runtime = Runtime::new(&client);
        assert_eq!(inspect_lifecycle(&mut runtime, &reloaded), Lifecycle::Running);
        let (output, _) = read_all(&mut runtime, &reloaded);
        assert!(String::from_utf8_lossy(&output).contains("authority-reload-ready"));
        let closed = close(&mut runtime, &reloaded, ClosePolicy::Graceful);
        let ActionResult::Close(closed) = success(&closed) else {
            panic!("a close answers with a close: {closed:?}");
        };
        assert_eq!(closed.session.lifecycle, Lifecycle::Closed);
        assert!(wait_until(HOST_WAIT, || child_pids(host_pid).is_empty()));
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert!(!home.endpoint().exists());
    }
}

real_host_test! {
    fn another_connection_is_served_while_a_wait_is_pending() {
        let home = Home::create("wait-pending");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "200")]);
        launcher.spawn_and_wait_ready(&home);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut unrelated = Runtime::new(&client);
        let started = start(
            &mut unrelated,
            &workspace,
            Some("printf ready; exec sleep 30"),
            until(matching("ready"), 5_000),
            None,
        );
        let mut control =
            RawPeer::handshake(&home.endpoint(), 4, 5, ProtocolCapabilities::KNOWN.bits()).peer;
        control.send(
            &encode_frame(
                5,
                ProtocolCapabilities::from_bits(GENERATIONS),
                Some(CorrelationId::new(NonZeroU64::new(1).expect("a positive correlation"))),
                &MessagePayload::Request(Box::new(wait_request(
                    &started,
                    ReturnCondition::Quiet(NonZeroU64::new(5_000).expect("a positive quiet")),
                    8_000,
                ))),
            )
            .expect("a wait encodes"),
        );
        std::thread::sleep(Duration::from_millis(500));

        let asked = Instant::now();
        assert_eq!(inspect_lifecycle(&mut unrelated, &started), Lifecycle::Running);
        assert!(
            asked.elapsed() < Duration::from_secs(2),
            "an inspect waited {:?} behind another connection's wait",
            asked.elapsed()
        );
        close(&mut unrelated, &started, ClosePolicy::Force);
    }
}

real_host_test! {
    fn a_concurrent_close_ends_a_pending_wait_on_the_same_session() {
        // Far longer than a close takes on a busy machine. Left alone, the
        // wait runs this long and answers with something other than the
        // session's termination signal.
        const WAIT_LIMIT: Duration = Duration::from_secs(60);
        let home = Home::create("wait-pending-close");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "200")]);
        let identity = launcher.spawn_and_wait_ready(&home);
        let host_pid = identity_pid(&identity);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut unrelated = Runtime::new(&client);
        let started = start(
            &mut unrelated,
            &workspace,
            Some("printf ready; exec sleep 300"),
            until(matching("ready"), 5_000),
            None,
        );
        let mut control =
            RawPeer::handshake(&home.endpoint(), 4, 5, ProtocolCapabilities::KNOWN.bits()).peer;
        control
            .stream
            .set_read_timeout(Some(WAIT_LIMIT * 2))
            .expect("a read timeout can be set");
        let wait_limit_ms = u64::try_from(WAIT_LIMIT.as_millis()).expect("the limit fits in milliseconds");
        let pending = CorrelationId::new(NonZeroU64::new(1).expect("a positive correlation"));
        let asked = Instant::now();
        control.send(
            &encode_frame(
                5,
                ProtocolCapabilities::from_bits(GENERATIONS),
                Some(pending),
                &MessagePayload::Request(Box::new(wait_request(
                    &started,
                    ReturnCondition::Quiet(NonZeroU64::new(wait_limit_ms).expect("a positive quiet")),
                    wait_limit_ms,
                ))),
            )
            .expect("a wait encodes"),
        );
        std::thread::sleep(Duration::from_millis(500));

        let closed_at = Instant::now();
        let closed = close(&mut unrelated, &started, ClosePolicy::Force);
        let ActionResult::Close(closed) = success(&closed) else {
            panic!("a close answers with a close: {closed:?}");
        };
        assert_eq!(closed.session.lifecycle, Lifecycle::Closed);
        let close_took = closed_at.elapsed();

        let answered = control
            .receive()
            .expect("a pending wait is answered once its session ends");
        let MessagePayload::Response(outcome) = answered.payload() else {
            panic!("the host answers a request with a response: {answered:?}");
        };
        let ActionOutcome::Success(ActionResult::Wait(result)) = &**outcome else {
            panic!("a pending wait answers with a wait: {outcome:?}");
        };
        assert_eq!(
            result.outcome,
            ReturnOutcome::Signal(NonZeroU8::new(9).expect("nine is not zero")),
            "a force close ends a pending wait with the session's own termination signal"
        );
        assert!(
            asked.elapsed() < WAIT_LIMIT,
            "the close took {close_took:?}, but the wait was answered only after {:?}, once its own limit had passed",
            asked.elapsed()
        );

        assert!(wait_until(HOST_WAIT, || child_pids(host_pid).is_empty()));
        drop(control);
        drop(unrelated);
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert!(!home.endpoint().exists());
    }
}

real_host_test! {
    fn two_connections_concurrently_waiting_on_the_same_session_both_resolve_correctly() {
        let home = Home::create("wait-concurrent");
        let workspace = home.workspace();
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "200")]);
        let identity = launcher.spawn_and_wait_ready(&home);
        let host_pid = identity_pid(&identity);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut unrelated = Runtime::new(&client);
        let started = start(
            &mut unrelated,
            &workspace,
            Some("printf ready; sleep 1; printf marker-seen; exec sleep 30"),
            until(matching("ready"), 5_000),
            None,
        );

        let mut first =
            RawPeer::handshake(&home.endpoint(), 4, 5, ProtocolCapabilities::KNOWN.bits()).peer;
        let mut second =
            RawPeer::handshake(&home.endpoint(), 4, 5, ProtocolCapabilities::KNOWN.bits()).peer;
        let first_correlation =
            CorrelationId::new(NonZeroU64::new(1).expect("a positive correlation"));
        let second_correlation =
            CorrelationId::new(NonZeroU64::new(2).expect("a positive correlation"));
        first.send(
            &encode_frame(
                5,
                ProtocolCapabilities::from_bits(GENERATIONS),
                Some(first_correlation),
                &MessagePayload::Request(Box::new(wait_request(
                    &started,
                    matching("marker-seen"),
                    15_000,
                ))),
            )
            .expect("a wait encodes"),
        );
        second.send(
            &encode_frame(
                5,
                ProtocolCapabilities::from_bits(GENERATIONS),
                Some(second_correlation),
                &MessagePayload::Request(Box::new(wait_request(
                    &started,
                    matching("marker-seen"),
                    15_000,
                ))),
            )
            .expect("a wait encodes"),
        );

        let outcome_of = |peer: &mut RawPeer| {
            let answered = peer.receive().expect("a pending wait is eventually answered");
            let MessagePayload::Response(outcome) = answered.payload() else {
                panic!("the host answers a request with a response: {answered:?}");
            };
            let ActionOutcome::Success(ActionResult::Wait(result)) = &**outcome else {
                panic!("a wait answers with a wait: {outcome:?}");
            };
            result.outcome
        };

        let asked = Instant::now();
        assert_eq!(outcome_of(&mut first), ReturnOutcome::ConditionMet);
        assert_eq!(outcome_of(&mut second), ReturnOutcome::ConditionMet);
        assert!(
            asked.elapsed() < Duration::from_secs(10),
            "two concurrent waits took {:?} to both resolve",
            asked.elapsed()
        );

        close(&mut unrelated, &started, ClosePolicy::Force);
        drop(first);
        drop(second);
        drop(unrelated);
        assert!(wait_until(HOST_WAIT, || child_pids(host_pid).is_empty()));
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert!(!home.endpoint().exists());
    }
}

fn process_group(pid: i32) -> i32 {
    let output = Command::new("ps")
        .args(["-o", "pgid=", "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("process {pid} has a group"))
}

struct BackgroundJob {
    pid: i32,
    stop: PathBuf,
}

impl Drop for BackgroundJob {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.stop, "");
        if process_alive(self.pid) {
            let _ = Command::new("kill").args(["-KILL", &self.pid.to_string()]).status();
        }
    }
}

fn start_with_background_job(runtime: &mut Runtime<'_>, home: &Home, label: &str) -> (Started, BackgroundJob, PathBuf) {
    let proof = home.path().join(format!("{label}.proof"));
    let term = home.path().join(format!("{label}.term"));
    let stop = home.path().join(format!("{label}.stop"));
    let script = home.path().join(format!("{label}.pl"));
    std::fs::write(
        &script,
        format!(
            "setpgrp(0, 0);\n\
             $SIG{{TERM}} = sub {{ open(my $f, '>', '{term}'); print $f 'term'; close($f); exit 0 }};\n\
             open(my $p, '>', '{proof}'); print $p \"$$ \" . getppid() . \"\\n\"; close($p);\n\
             select(undef, undef, undef, 0.05) until -e '{stop}';\n",
            term = term.display(),
            proof = proof.display(),
            stop = stop.display(),
        ),
    )
    .expect("the background job script is written");
    let command = format!(
        "/usr/bin/perl '{script}' & child=$!; while [ ! -s '{proof}' ]; do sleep 0.05; done; \
         printf 'background-ready\\n'; wait \"$child\"",
        script = script.display(),
        proof = proof.display(),
    );
    let started = start(
        runtime,
        &home.workspace(),
        Some(&command),
        until(matching("background-ready"), 8_000),
        None,
    );
    assert_eq!(started.outcome, ReturnOutcome::ConditionMet);
    let text = std::fs::read_to_string(&proof).expect("the background job wrote its proof");
    let mut fields = text
        .split_whitespace()
        .map(|field| field.parse::<i32>().expect("a pid"));
    let pid = fields.next().expect("the job's pid");
    let parent = fields.next().expect("the job's parent pid");
    let job = BackgroundJob { pid, stop };
    assert_eq!(process_group(pid), pid, "the job leads its own group");
    assert_ne!(process_group(parent), pid, "the job left the shell's group");
    (started, job, term)
}

real_host_test! {
    fn signal_and_force_close_reach_a_background_job_outside_the_shell_process_group() {
        let home = Home::create("background-job");
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
        launcher.spawn_and_wait_ready(&home);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);

        let (signalled, job, term) = start_with_background_job(&mut runtime, &home, "signal");
        let answered = exchange(
            &mut runtime,
            ActionRequest::Signal(SignalRequest {
                session_id: signalled.session_id.clone(),
                signal: Signal::Terminate,
                authority: Some(signalled.authority.clone()),
            }),
        );
        let ActionResult::Signal(answered) = success(&answered) else {
            panic!("a signal answers with a signal: {answered:?}");
        };
        assert_eq!(answered.signal, Signal::Terminate);
        assert!(
            wait_until(Duration::from_secs(2), || std::fs::read_to_string(&term).is_ok_and(|text| text == "term")),
            "the background job received the terminate signal"
        );
        assert!(wait_until(HOST_WAIT, || !process_alive(job.pid)));
        drop(job);
        close(&mut runtime, &signalled, ClosePolicy::Force);

        let (forced, job, _) = start_with_background_job(&mut runtime, &home, "force");
        let closed = close(&mut runtime, &forced, ClosePolicy::Force);
        let ActionResult::Close(closed) = success(&closed) else {
            panic!("a close answers with a close: {closed:?}");
        };
        assert_eq!(closed.session.lifecycle, Lifecycle::Closed);
        assert!(wait_until(HOST_WAIT, || !process_alive(job.pid)), "force close reached the background job");
        drop(job);

        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
        assert_eq!(launcher.exit_codes(), [Some(0)]);
    }
}

fn shell_on_path(path: &str) -> bool {
    Command::new(path)
        .arg("-c")
        .arg("true")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn read_until_nonempty(runtime: &mut Runtime<'_>, started: &Started, within: Duration) -> Vec<u8> {
    let deadline = Instant::now() + within;
    loop {
        let (output, _) = read_all(runtime, started);
        if !output.is_empty() || Instant::now() >= deadline {
            return output;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

real_host_test! {
    fn bash_and_zsh_trusted_normal_startup_and_controlled_clean_startup_report_a_running_shell() {
        for (shell_path, clean_start) in [
            ("/bin/bash", false),
            ("/bin/bash", true),
            ("/bin/zsh", false),
            ("/bin/zsh", true),
        ] {
            if !shell_on_path(shell_path) {
                eprintln!("SKIPPED: {shell_path} is not on PATH");
                continue;
            }
            let home = Home::create("shell-startup");
            let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "800")]);
            launcher.spawn_and_wait_ready(&home);
            let seams = Seams::new(&home);
            let client = seams.client(&launcher);
            let mut runtime = Runtime::new(&client);

            let shell = ShellSpec::Executable {
                path: ShellPath::new(shell_path).expect("the shell path is bounded text"),
                clean_start,
            };
            let started = start_with_shell(
                &mut runtime,
                &home.workspace(),
                None,
                StartWait::Started,
                None,
                shell,
            );
            assert_eq!(
                started.outcome,
                ReturnOutcome::Started,
                "{shell_path} clean_start={clean_start}: a plain shell start answers started"
            );
            assert_eq!(
                inspect_lifecycle(&mut runtime, &started),
                Lifecycle::Running,
                "{shell_path} clean_start={clean_start}: the shell is still running, not lost"
            );
            let output = read_until_nonempty(&mut runtime, &started, Duration::from_secs(5));
            assert!(
                !output.is_empty(),
                "{shell_path} clean_start={clean_start}: the shell's prompt reached the session"
            );

            close(&mut runtime, &started, ClosePolicy::Force);
            drop(runtime);
            assert!(launcher.wait_all_exit(HOST_WAIT));
        }
    }
}

real_host_test! {
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn a_native_terminal_timeout_prevents_a_nested_shells_next_side_effect_and_preserves_a_sibling() {
        let scratch = std::env::var_os("TROGONAI_AGENT_TEST_SCRATCH_ROOT")
            .map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let home = Home::create_in(&scratch, "nested-timeout");
        let workspace = home.workspace();
        let marker = workspace.join("after-timeout");
        let nested_pid = workspace.join("nested.pid");
        let launcher = HostProcesses::new(&home, &[("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "300")]);
        let seams = Seams::new(&home);
        let client = seams.client(&launcher);
        let mut runtime = Runtime::new(&client);
        let sibling = start(
            &mut runtime,
            &workspace,
            Some("printf 'sibling-ready\\n'; read -r line; printf 'sibling-survived\\n'"),
            until(matching("sibling-ready"), 8_000),
            None,
        );
        assert_eq!(sibling.outcome, ReturnOutcome::ConditionMet);

        let command = format!(
            "bash --norc --noprofile -i -c 'printf %s $$ > {}; printf nested-ready\\\\n; sleep 3; touch {}'",
            nested_pid.display(), marker.display(),
        );
        let (persistence, authority) = mint(&workspace);
        let request = StartRequest::new(
            AbsolutePath::new(workspace.to_string_lossy().into_owned()).unwrap(),
            StartTarget::Command {
                command: CommandText::new(command).unwrap(),
                wait: until(matching("nested-ready"), 8_000),
            },
            bash(), Backend::Native,
            Some(trogonai_harness_terminal::request::SessionTimeout::new(1_000).unwrap()),
            None, Some(persistence),
        ).unwrap();
        let nested = start_with_request(&mut runtime, request, authority);
        assert_eq!(nested.outcome, ReturnOutcome::ConditionMet);
        let nested_pid_text = std::fs::read_to_string(&nested_pid).unwrap();
        let nested_pid_text = nested_pid_text.trim();
        let nested_token = trogonai_harness_host::background_process::BackgroundProcesses::capture_token(&seams.process_provider, nested_pid_text).expect("the ready nested shell has an identity");
        let completed = wait_for(&mut runtime, &nested, ReturnCondition::Exit);
        assert!(matches!(completed, ReturnOutcome::Exited(_) | ReturnOutcome::Signal(_)), "{completed:?}");
        let (_, nested_facts) = read_all(&mut runtime, &nested);
        assert!(nested_facts.timed_out, "the actual host must report its session deadline");

        success(&write(&mut runtime, &sibling, WritePayload::text("continue\n").unwrap()));
        let sibling_done = wait_for(&mut runtime, &sibling, ReturnCondition::Exit);
        assert_eq!(sibling_done, ReturnOutcome::Exited(0));
        let (sibling_output, sibling_facts) = read_all(&mut runtime, &sibling);
        assert!(!sibling_facts.timed_out);
        assert!(String::from_utf8_lossy(&sibling_output).contains("sibling-survived"));
        assert!(wait_until(Duration::from_secs(3), || matches!(
            trogonai_harness_host::background_process::BackgroundProcesses::match_token(&seams.process_provider, nested_pid_text, &nested_token),
            trogonai_harness_types::process_token::TokenMatch::Missing | trogonai_harness_types::process_token::TokenMatch::Mismatched,
        )), "the nested shell remained live after timeout cleanup");
        assert!(!marker.exists(), "the timed-out nested shell ran its next side effect");
        drop(runtime);
        assert!(launcher.wait_all_exit(HOST_WAIT));
    }
}
