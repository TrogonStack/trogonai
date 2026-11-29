use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Entropy;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::memory::{FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_file::{MemoryPrivateFiles, NoPrivateFiles};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};
use trogonai_harness_types::SessionId;

use super::*;
use crate::attention::ActorRole;
use crate::authority::{AllowedControls, AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
use crate::render::Dimensions;
use crate::request::StartPersistence;
use crate::shell::Backend;
use crate::store::durable_session::{CreateInput, ProfileCapacity};
use crate::tmux_session::{FileSeams, LauncherConfig, MAX_LAUNCHER_CONFIG_BYTES, write_launcher_config};
use crate::{AuthorityText, TerminalLifetime, TransportRole};

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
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

fn session_id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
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
        crate::store::Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts")
}

#[test]
fn reads_back_what_was_appended() {
    let mut session = a_durable_session();
    block_on(session.append(b"hello", at(1), &AlwaysAdmits)).expect("appends");
    let claim = a_claim();

    let result = block_on(read_action(
        &mut session,
        RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0),
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(2),
    ))
    .expect("an authorized read succeeds");

    assert_eq!(b"hello".as_slice(), result.output());
}

#[test]
fn an_unauthorized_claim_is_refused_without_reading_anything() {
    let mut session = a_durable_session();
    block_on(session.append(b"hello", at(1), &AlwaysAdmits)).expect("appends");
    let mut claim = a_claim();
    claim.generation = AuthorityGeneration::new(NonZeroU64::MAX);

    let error = block_on(read_action(
        &mut session,
        RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0),
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(2),
    ))
    .expect_err("a stale generation is refused");

    assert!(matches!(
        error,
        ReadActionError::Store(StoreError::StaleAuthorityGeneration)
    ));
}

#[test]
fn screen_durable_reconstructs_what_was_appended() {
    let mut session = a_durable_session();
    block_on(session.append(b"hello, world", at(1), &AlwaysAdmits)).expect("appends");
    let authorization = Authorization {
        actor: ActorRole::Human,
        controls: AllowedControls::full(),
    };

    let result = block_on(screen_durable(&mut session, &authorization, at(2)))
        .expect("a raw-replay-exact session with nothing else in the way can be screened");

    let mut fed_directly = crate::engine::Grid::new(80, 24).expect("a well-formed grid");
    fed_directly
        .feed(b"hello, world")
        .expect("feeding the grid directly succeeds");
    assert_eq!(
        fed_directly.render_snapshot().expect("a well-formed grid renders"),
        result.snapshot
    );
}

#[test]
fn tmux_unavailable_launches_as_pty_unavailable() {
    assert_eq!(
        LaunchFailureCode::from(TmuxUnavailableError).code(),
        StructuredErrorCode::PtyUnavailable
    );
}

#[test]
fn tmux_incompatible_launches_as_protocol_incompatible() {
    assert_eq!(
        LaunchFailureCode::from(TmuxIncompatibleError).code(),
        StructuredErrorCode::ProtocolIncompatible
    );
}

fn a_launcher_config() -> LauncherConfig {
    LauncherConfig {
        argv: vec!["tmux".to_owned()],
        cwd: "/home/trogonai".to_owned(),
        control_path: "/run/trogonai/control.sock".to_owned(),
        control_nonce: "0".repeat(16),
        bootstrap_path: "/var/lib/trogonai/bootstrap".to_owned(),
        bootstrap: "#!/bin/sh\n".to_owned(),
        command_path: None,
        command: None,
        interactive_source: Some("login shell".to_owned()),
        tmux_socket: "/run/trogonai/tmux.sock".to_owned(),
        tmux_target: "trogonai-0:terminal.0".to_owned(),
        lifecycle_path: "/var/lib/trogonai/lifecycle.bin".to_owned(),
        shell_identity_path: "/var/lib/trogonai/shell-identity.json".to_owned(),
        manifest_ready_path: "/var/lib/trogonai/manifest-ready".to_owned(),
        release_path: "/var/lib/trogonai/release".to_owned(),
        command_release_path: "/var/lib/trogonai/command-release".to_owned(),
    }
}

#[test]
fn a_launcher_config_too_large_to_write_launches_as_invalid_request() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = FileSeams {
        files: &files,
        private_files: &private_files,
        processes: &processes,
        timer: &timer,
    };
    let mut config = a_launcher_config();
    config.bootstrap = "x".repeat(MAX_LAUNCHER_CONFIG_BYTES);

    let error = block_on(write_launcher_config(
        &seams,
        Path::new("/var/lib/trogonai/tmux-config.json"),
        &config,
    ))
    .expect_err("an oversized configuration is refused before the write");

    assert_eq!(
        LaunchFailureCode::from(error).code(),
        StructuredErrorCode::InvalidRequest
    );
}

#[test]
fn a_launcher_config_write_failure_launches_as_startup_failed() {
    let files = MemoryFileSystem::new();
    let private_files = NoPrivateFiles;
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = FileSeams {
        files: &files,
        private_files: &private_files,
        processes: &processes,
        timer: &timer,
    };

    let error = block_on(write_launcher_config(
        &seams,
        Path::new("/var/lib/trogonai/tmux-config.json"),
        &a_launcher_config(),
    ))
    .expect_err("a host with no notion of owner-only files cannot write one");

    assert!(matches!(
        &error,
        WriteLauncherConfigError::Write(trogonai_harness_host::private_file::PrivateFileError::Unsupported)
    ));
    assert_eq!(
        LaunchFailureCode::from(error).code(),
        StructuredErrorCode::StartupFailed
    );
}
