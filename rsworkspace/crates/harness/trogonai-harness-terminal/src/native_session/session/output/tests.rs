use std::num::NonZeroU64;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Entropy;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};

use super::super::*;
use super::*;

use crate::attention::ActorRole;
use crate::authority::{AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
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

fn a_claim() -> AuthorityClaim {
    let grant = a_grant();
    AuthorityClaim {
        principal: grant.principal().clone(),
        actor: grant.actor(),
        generation: grant.generation(),
        proof: HolderProof::new([7u8; 32]).expect("nonzero"),
        process_owner: None,
    }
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

#[test]
fn screen_action_reflects_the_live_engine_directly_when_available() {
    let mut engine = Grid::new(5, 2).expect("a small grid");
    engine.feed(b"hi").expect("feeding the grid directly succeeds");
    let mut session = a_session(a_durable_session(), engine, true);
    let claim = a_claim();

    let result = block_on(session.screen_action(&claim, &CatalogAlwaysAdmits, &UnavailableProcesses, at(1)))
        .expect("an authorized claim against a live engine succeeds");

    let mut fed_directly = Grid::new(5, 2).expect("a small grid");
    fed_directly.feed(b"hi").expect("feeding the grid directly succeeds");
    assert_eq!(
        fed_directly.render_snapshot().expect("a well-formed grid renders"),
        result.snapshot
    );
}

#[test]
fn screen_action_reconstructs_the_durable_session_when_the_engine_is_unavailable() {
    let mut durable = a_durable_session();
    block_on(durable.append(b"hello, world", at(1), &AlwaysAdmits)).expect("appends");
    let session_engine = Grid::new(5, 2).expect("a small grid");
    let mut session = a_session(durable, session_engine, false);
    let claim = a_claim();

    let result = block_on(session.screen_action(&claim, &CatalogAlwaysAdmits, &UnavailableProcesses, at(2)))
        .expect("a raw-replay-exact session with nothing else in the way can be screened");

    let mut fed_directly = Grid::new(80, 24).expect("a well-formed grid");
    fed_directly
        .feed(b"hello, world")
        .expect("feeding the grid directly succeeds");
    assert_eq!(
        fed_directly.render_snapshot().expect("a well-formed grid renders"),
        result.snapshot
    );
}

#[test]
fn an_unauthorized_claim_is_refused_without_reading_the_screen() {
    let mut session = a_session(a_durable_session(), Grid::new(5, 2).expect("a small grid"), true);
    let mut claim = a_claim();
    claim.generation = AuthorityGeneration::new(NonZeroU64::MAX);

    let error = block_on(session.screen_action(&claim, &CatalogAlwaysAdmits, &UnavailableProcesses, at(1)))
        .expect_err("a stale generation is refused");

    assert!(matches!(
        error,
        ScreenActionError::Store(StoreError::StaleAuthorityGeneration)
    ));
}
