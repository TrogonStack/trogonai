use std::pin::Pin;

use futures_executor::block_on;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CurrentProcess, CurrentProcessError, NoHostLauncher, NoPrivateListeners, UserId};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_session::child_store::Mode;
use trogonai_harness_types::time::UnixMillis;

use super::super::*;
use crate::authority::{
    AllowedControls, AuthorityGeneration, AuthorityGrant, HolderProof, Principal, TerminalLifetime,
};
use crate::client::ClientHost;
use crate::render::Dimensions;
use crate::request::StartPersistence;
use crate::store::durable_session::{CreateInput, ProfileCapacity, StoreError};
use trogonai_harness_tooling::command_replay::UnsavedReplay;

const OWNING_SESSION: &str = "durable-owner";
const ENDED_OUTPUT: &[u8] = b"TROGONAI_OWNED_OUTPUT\r\n";
const NOW: UnixMillis = UnixMillis::new(1_000);

struct AlwaysAdmits;

impl ProfileCapacity for AlwaysAdmits {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _additional_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

struct FakeCurrentProcess;

impl CurrentProcess for FakeCurrentProcess {
    fn user(&self) -> Result<UserId, CurrentProcessError> {
        Ok(UserId::new(501))
    }
}

struct Filed {
    terminal: SessionId,
    filed_for: &'static str,
    backend: Backend,
    ended: bool,
}

impl Filed {
    fn lost_native() -> Self {
        Self {
            terminal: SessionId::new("ended-terminal").expect("a session id"),
            filed_for: OWNING_SESSION,
            backend: Backend::Native,
            ended: true,
        }
    }
}

fn grant(filed_for: &str, backend: Backend) -> AuthorityGrant {
    AuthorityGrant::new(
        Principal {
            profile_user: AuthorityText::new("p").expect("well-formed text"),
            durable_session_id: SessionId::new(filed_for).expect("a session id"),
            workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
            cwd: AuthorityText::new("/workspace").expect("well-formed text"),
            transport_role: TransportRole::Interactive,
            backend,
            lifetime: TerminalLifetime::Session,
        },
        ActorRole::Human,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a well-formed grant")
}

fn file(owner: &SessionChildCapability, filed: &Filed) {
    let mut durable = block_on(DurableSession::create(
        owner.duplicate(),
        CreateInput {
            session_id: filed.terminal.clone(),
            host_identity: "host-1".to_owned(),
            shell: "/bin/sh".to_owned(),
            cwd: "/workspace".to_owned(),
            command: Some("printf TROGONAI_OWNED_OUTPUT".to_owned()),
            timeout_ms: None,
            backend: filed.backend,
            dimensions: Dimensions::new(24, 80).expect("a well-formed size"),
            persistence: StartPersistence::new(
                grant(filed.filed_for, filed.backend),
                HolderProof::new([7u8; 32]).expect("nonzero"),
            ),
            now_ms: NOW.as_millis(),
        },
        Options::default(),
        &FixedEntropy::repeating([0xab]),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts");
    block_on(durable.append(ENDED_OUTPUT, NOW, &AlwaysAdmits)).expect("output appends");
    if filed.ended {
        block_on(durable.persist_lost(NOW)).expect("the session is filed as lost");
    }
}

/// Files `filed` in a fresh owner and asks a process that never had
/// a terminal host to index it, with every way of reaching a host
/// refused so any attempt to reach one fails the call.
fn index(filed: &Filed) -> (Result<bool, ObserveError>, ManagedRuntime) {
    index_asking(filed, &filed.terminal)
}

fn index_asking(filed: &Filed, asked: &SessionId) -> (Result<bool, ObserveError>, ManagedRuntime) {
    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default().with("HOME", "/Homes/fake");
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root("/Homes/fake", Arc::clone(&home) as Arc<dyn PrivateDirHandle>);
    let host = ClientHost {
        roots: &roots,
        current_process: &FakeCurrentProcess,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut terminal_client = crate::client::Runtime::new(&host);
    let mut owner = block_on(SessionChildCapability::init_terminal_state(
        Arc::clone(&home) as Arc<dyn PrivateDirHandle>,
        "ended-owner",
        Mode::Writable,
    ))
    .expect("an in-memory private dir holds terminal state");
    file(&owner, filed);
    let managed_runtime = ManagedRuntime::init(
        None,
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock.clone())),
        TargetOs::Linux,
    );
    let entropy = FixedEntropy::repeating([0x11]);
    let tracer = Tracer::disabled();
    let mut observer = Observer {
        terminal_client: &mut terminal_client,
        managed_runtime: &managed_runtime,
        owner: &mut owner,
        replay_capability: Arc::new(UnsavedReplay),
        profile_user: AuthorityText::new("p").expect("well-formed text"),
        durable_session_id: SessionId::new(OWNING_SESSION).expect("a session id"),
        workspace_root: AbsolutePath::new("/workspace").expect("a workspace root"),
        transport_role: TransportRole::Interactive,
        max_output_bytes: 4096,
        entropy: &entropy,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
        tracer: &tracer,
    };
    let indexed = block_on(observer.index_ended_owner(asked));
    (indexed, managed_runtime)
}

#[test]
fn a_lost_native_terminal_is_indexed_lost_with_the_output_it_left() {
    let filed = Filed::lost_native();
    let (indexed, runtime) = index(&filed);

    assert!(indexed.expect("indexing reads only the filed record"));
    assert_eq!(runtime.state_for(filed.terminal.as_str()), Some(SnapshotState::Lost));
    let prepared = block_on(runtime.update_tty(TtyUpdate {
        execution_id: filed.terminal.as_str().to_owned(),
        command: String::new(),
        cwd: None,
        state: SnapshotState::Lost,
        output: Vec::new(),
        replay_output: None,
        next_cursor: None,
        output_incomplete: false,
        error_name: None,
        max_output_bytes: 4096,
        published_running: true,
        capacity_reserved: false,
        replay_capability: Arc::new(UnsavedReplay),
    }))
    .expect("the indexed entry answers");
    assert_eq!(prepared.snapshot.state, SnapshotState::Lost);
    assert!(
        prepared
            .snapshot
            .output_delta
            .windows(ENDED_OUTPUT.len())
            .any(|window| window == ENDED_OUTPUT)
    );
}

#[test]
fn a_terminal_filed_for_another_session_is_not_indexed() {
    let filed = Filed {
        filed_for: "another-owner",
        ..Filed::lost_native()
    };
    let (indexed, runtime) = index(&filed);

    assert!(!indexed.expect("indexing reads only the filed record"));
    assert_eq!(runtime.state_for(filed.terminal.as_str()), None);
}

#[test]
fn a_terminal_not_filed_as_lost_is_never_indexed_as_a_receiver() {
    let filed = Filed {
        ended: false,
        ..Filed::lost_native()
    };
    let (indexed, runtime) = index(&filed);

    assert!(!indexed.expect("indexing reads only the filed record"));
    assert_eq!(runtime.state_for(filed.terminal.as_str()), None);
}

#[test]
fn a_lost_tmux_terminal_is_left_for_tmux_recovery() {
    let filed = Filed {
        backend: Backend::Tmux,
        ..Filed::lost_native()
    };
    let (indexed, runtime) = index(&filed);

    assert!(!indexed.expect("indexing reads only the filed record"));
    assert_eq!(runtime.state_for(filed.terminal.as_str()), None);
}

#[test]
fn a_terminal_never_filed_is_not_indexed() {
    let never_filed = SessionId::new("never-filed").expect("a session id");
    let (indexed, runtime) = index_asking(&Filed::lost_native(), &never_filed);

    assert!(!indexed.expect("indexing reads only the filed record"));
    assert_eq!(runtime.state_for("never-filed"), None);
}
