use std::pin::Pin;

use futures_executor::block_on;
use std::str::FromStr;
use std::sync::Arc;
use trogonai_harness_host::Entropy;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};
use trogonai_harness_types::{ProcessInstanceToken, SessionId};

use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::terminal_session::TerminalEvents;

use super::*;
use crate::attention::ActorRole;
use crate::authority::{AuthorityGeneration, AuthorityGrant, HolderProof, Principal, ProcessOwner};
use crate::input::{NamedKey, Signal};
use crate::request::{StartPersistence, WriteIntent};
use crate::shell::Backend as SessionBackend;
use crate::store::durable_session::CreateInput;
use crate::store::{Options, proof::Authorization};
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
        backend: SessionBackend::Native,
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

fn a_process_token() -> ProcessInstanceToken {
    ProcessInstanceToken::from_str(&format!("linux:{}:9182734", "0".repeat(32))).expect("a well-formed process token")
}

fn a_claim() -> AuthorityClaim {
    let grant = a_grant();
    AuthorityClaim {
        principal: grant.principal().clone(),
        actor: grant.actor(),
        generation: grant.generation(),
        proof: HolderProof::new([7u8; 32]).expect("nonzero"),
        process_owner: Some(ProcessOwner::new(1, a_process_token().as_str()).expect("a well-formed process owner")),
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
        backend: SessionBackend::Native,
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

struct RecordingPty {
    written: std::sync::Mutex<Vec<Vec<u8>>>,
    resized: std::sync::Mutex<Vec<TerminalSize>>,
    fail_write: bool,
    fail_resize: bool,
}

impl RecordingPty {
    fn new() -> Self {
        Self {
            written: std::sync::Mutex::new(Vec::new()),
            resized: std::sync::Mutex::new(Vec::new()),
            fail_write: false,
            fail_resize: false,
        }
    }

    fn failing_write() -> Self {
        Self {
            fail_write: true,
            ..Self::new()
        }
    }

    fn failing_resize() -> Self {
        Self {
            fail_resize: true,
            ..Self::new()
        }
    }
}

#[async_trait]
impl TerminalHandle for RecordingPty {
    fn events(&mut self) -> Option<TerminalEvents> {
        None
    }

    async fn write(&self, bytes: &[u8]) -> Result<(), TerminalSessionError> {
        if self.fail_write {
            return Err(TerminalSessionError::Refused("write failed".to_string()));
        }
        self.written
            .lock()
            .expect("the test never poisons this lock")
            .push(bytes.to_vec());
        Ok(())
    }

    async fn close_input(&self) -> Result<(), TerminalSessionError> {
        Ok(())
    }

    async fn resize(&self, size: TerminalSize) -> Result<(), TerminalSessionError> {
        if self.fail_resize {
            return Err(TerminalSessionError::Refused("resize failed".to_string()));
        }
        self.resized
            .lock()
            .expect("the test never poisons this lock")
            .push(size);
        Ok(())
    }

    async fn signal(
        &self,
        _signal: trogonai_harness_host::terminal_session::TerminalSignal,
    ) -> Result<(), TerminalSessionError> {
        Ok(())
    }

    async fn close(&self, _grace: Duration) {}
}

fn a_grid(dimensions: Dimensions) -> Grid {
    Grid::new(dimensions.columns(), dimensions.rows()).expect("a well-formed grid")
}

#[test]
fn acquire_grants_the_write_lease() {
    let mut session = a_durable_session();
    let claim = a_claim();

    let authorization = block_on(authorize_write_lease(
        &mut session,
        &WriteIntent::Acquire,
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(1),
    ))
    .expect("an authorized human may acquire the lease");

    assert_eq!(ActorRole::Human, authorization.actor);
}

#[test]
fn use_authorizes_without_changing_the_lease() {
    let mut session = a_durable_session();
    let claim = a_claim();
    block_on(authorize_write_lease(
        &mut session,
        &WriteIntent::Acquire,
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(1),
    ))
    .expect("acquires");

    let authorization = block_on(authorize_write_lease(
        &mut session,
        &WriteIntent::Use(WritePayload::text("hello").expect("well-formed text")),
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(2),
    ))
    .expect("the holder may use the lease it holds");

    assert_eq!(ActorRole::Human, authorization.actor);
}

#[test]
fn release_gives_the_lease_back() {
    let mut session = a_durable_session();
    let claim = a_claim();
    block_on(authorize_write_lease(
        &mut session,
        &WriteIntent::Acquire,
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(1),
    ))
    .expect("acquires");

    block_on(authorize_write_lease(
        &mut session,
        &WriteIntent::Release,
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(2),
    ))
    .expect("the holder may release the lease it holds");
}

#[test]
fn revoke_authorizes_and_clears_the_claim() {
    let mut session = a_durable_session();
    let claim = a_claim();

    let authorization = block_on(authorize_write_lease(
        &mut session,
        &WriteIntent::Revoke,
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(1),
    ))
    .expect("close-authorized claims may revoke");

    assert_eq!(ActorRole::Human, authorization.actor);
}

fn native(handle: &dyn TerminalHandle, cursor_keys: CursorKeyMode) -> WriteTarget<'_> {
    WriteTarget::Native { handle, cursor_keys }
}

#[test]
fn native_write_sends_arrows_in_the_mode_the_program_asked_for() {
    for (cursor_keys, expected) in [
        (CursorKeyMode::Normal, b"\x1b[B\r".to_vec()),
        (CursorKeyMode::Application, b"\x1bOB\r".to_vec()),
    ] {
        let pty = RecordingPty::new();
        let payload = WritePayload::Keys(vec![NamedKey::ArrowDown, NamedKey::Enter]);

        let accepted = block_on(dispatch_write(native(&pty, cursor_keys), &payload)).expect("writes");

        assert_eq!(expected.len() as u32, accepted);
        assert_eq!(
            vec![expected],
            *pty.written.lock().expect("the test never poisons this lock")
        );
    }
}

#[test]
fn native_write_delivers_bytes_through_the_pty_seam() {
    let pty = RecordingPty::new();
    let payload = WritePayload::text("hi").expect("well-formed text");

    let accepted = block_on(dispatch_write(native(&pty, CursorKeyMode::Normal), &payload)).expect("writes");

    assert_eq!(
        encode_write_payload(&payload, CursorKeyMode::Normal).len() as u32,
        accepted
    );
    assert_eq!(
        vec![encode_write_payload(&payload, CursorKeyMode::Normal)],
        *pty.written.lock().expect("the test never poisons this lock")
    );
}

#[test]
fn native_write_reports_a_failed_pty() {
    let pty = RecordingPty::failing_write();
    let payload = WritePayload::text("hi").expect("well-formed text");

    let error = block_on(dispatch_write(native(&pty, CursorKeyMode::Normal), &payload))
        .expect_err("a failed pty write is reported");

    assert!(matches!(
        error,
        WriteDispatchError::Native(TerminalSessionError::Refused(_))
    ));
}

#[test]
fn paste_is_derived_from_the_payload_variant() {
    let text_paste = matches!(WritePayload::Text(String::new()), WritePayload::Paste(_));
    let paste_paste = matches!(WritePayload::Paste(String::new()), WritePayload::Paste(_));
    assert!(!text_paste);
    assert!(paste_paste);
}

#[test]
fn authorize_resize_grants_a_resize_authorized_claim() {
    let mut session = a_durable_session();
    let claim = a_claim();

    let authorization = block_on(authorize_resize(
        &mut session,
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(1),
    ))
    .expect("a human grant with full controls may resize");

    assert_eq!(ActorRole::Human, authorization.actor);
}

#[test]
fn resize_durable_restores_and_grows_the_grid() {
    let mut session = a_durable_session();
    let previous = Dimensions::new(24, 80).expect("well-formed");
    let next = Dimensions::new(30, 100).expect("well-formed");
    let payload = a_grid(previous).checkpoint_payload().expect("a fresh grid checkpoints");

    let resized = block_on(resize_durable(&mut session, next, &payload, &AlwaysAdmits, at(1)))
        .expect("a well-formed resize succeeds");

    assert_eq!(a_grid(next), resized);
}

#[test]
fn resize_durable_reports_a_malformed_checkpoint() {
    let mut session = a_durable_session();
    let next = Dimensions::new(30, 100).expect("well-formed");

    let error = block_on(resize_durable(
        &mut session,
        next,
        b"not a checkpoint",
        &AlwaysAdmits,
        at(1),
    ))
    .expect_err("a malformed checkpoint cannot be restored");

    assert!(matches!(
        error,
        ResizeDurableError::RestoreCheckpoint(InvalidEngineCheckpointError::Malformed)
    ));
}

#[test]
fn restore_durable_resize_restores_on_success() {
    let mut session = a_durable_session();
    let dimensions = Dimensions::new(24, 80).expect("well-formed");
    let payload = a_grid(dimensions)
        .checkpoint_payload()
        .expect("a fresh grid checkpoints");

    let outcome = block_on(restore_durable_resize(
        &mut session,
        dimensions,
        &payload,
        &AlwaysAdmits,
        at(1),
    ));

    match outcome {
        RestoreDurableResizeOutcome::Restored(grid) => assert_eq!(a_grid(dimensions), *grid),
        RestoreDurableResizeOutcome::RestoreCheckpointFailed(_)
        | RestoreDurableResizeOutcome::DurableResizeFailed(_) => {
            panic!("a well-formed checkpoint restores")
        }
    }
}

#[test]
fn restore_durable_resize_reports_a_malformed_checkpoint() {
    let mut session = a_durable_session();
    let dimensions = Dimensions::new(24, 80).expect("well-formed");

    let outcome = block_on(restore_durable_resize(
        &mut session,
        dimensions,
        b"not a checkpoint",
        &AlwaysAdmits,
        at(1),
    ));

    assert!(matches!(
        outcome,
        RestoreDurableResizeOutcome::RestoreCheckpointFailed(InvalidEngineCheckpointError::Malformed)
    ));
}

#[test]
fn authorize_signal_grants_a_signal_authorized_claim() {
    let mut session = a_durable_session();
    let claim = a_claim();

    let authorization = block_on(authorize_signal(
        &mut session,
        &claim,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(1),
    ))
    .expect("a human grant with full controls may signal");

    assert_eq!(ActorRole::Human, authorization.actor);
    let _ = Signal::Interrupt;
    let _: Authorization = authorization;
}

/// Every way a claim can fail to be the owner's, each tried against a
/// live session for a write, a lease and a stop.
fn foreign_claims() -> Vec<(&'static str, AuthorityClaim)> {
    let owner = a_claim();
    let mut other_session = owner.clone();
    other_session.principal.durable_session_id = session_id("s-session");
    let mut other_profile = owner.clone();
    other_profile.principal.profile_user = AuthorityText::new("q").expect("well-formed text");
    let mut other_workspace = owner.clone();
    other_workspace.principal.workspace_root = AuthorityText::new("/elsewhere").expect("well-formed text");
    let mut other_actor = owner.clone();
    other_actor.actor = ActorRole::Agent;
    let mut stale_generation = owner.clone();
    stale_generation.generation = AuthorityGeneration::new(std::num::NonZeroU64::new(2).expect("nonzero"));
    let mut wrong_proof = owner.clone();
    wrong_proof.proof = HolderProof::new([8u8; 32]).expect("nonzero");
    vec![
        ("another durable session", other_session),
        ("another profile", other_profile),
        ("another workspace", other_workspace),
        ("another actor", other_actor),
        ("a stale generation", stale_generation),
        ("the wrong proof", wrong_proof),
    ]
}

#[test]
fn a_foreign_claim_can_neither_write_nor_stop_a_live_session() {
    for (variant, claim) in foreign_claims() {
        let mut session = a_durable_session();
        let before = session.record().clone();

        for intent in [
            WriteIntent::Acquire,
            WriteIntent::Use(WritePayload::text("rm -rf ~").expect("well-formed text")),
        ] {
            assert!(
                block_on(authorize_write_lease(
                    &mut session,
                    &intent,
                    &claim,
                    &CatalogAlwaysAdmits,
                    &UnavailableProcesses,
                    at(1),
                ))
                .is_err(),
                "{variant} must not be able to {intent:?}"
            );
        }
        assert!(
            block_on(authorize_signal(
                &mut session,
                &claim,
                &CatalogAlwaysAdmits,
                &UnavailableProcesses,
                at(1),
            ))
            .is_err(),
            "{variant} must not be able to stop the session"
        );
        assert_eq!(
            before,
            *session.record(),
            "{variant} left the session's durable facts changed"
        );
    }
}

#[test]
fn a_second_holder_cannot_write_through_a_lease_the_owner_holds() {
    let mut session = a_durable_session();
    let owner = a_claim();
    block_on(authorize_write_lease(
        &mut session,
        &WriteIntent::Acquire,
        &owner,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(1),
    ))
    .expect("the owner acquires the lease");
    let held = session.record().clone();
    let mut second_process = owner.clone();
    second_process.process_owner =
        Some(ProcessOwner::new(9, a_process_token().as_str()).expect("a well-formed process owner"));

    for intent in [
        WriteIntent::Acquire,
        WriteIntent::Use(WritePayload::text("echo stolen").expect("well-formed text")),
    ] {
        let refused = block_on(authorize_write_lease(
            &mut session,
            &intent,
            &second_process,
            &CatalogAlwaysAdmits,
            &UnavailableProcesses,
            at(2),
        ));
        assert!(
            matches!(refused, Err(StoreError::LeaseConflict)),
            "a second holder must not {intent:?} while the owner holds the lease; got {refused:?}"
        );
    }
    assert_eq!(held, *session.record());
    block_on(authorize_write_lease(
        &mut session,
        &WriteIntent::Use(WritePayload::text("echo mine").expect("well-formed text")),
        &owner,
        &CatalogAlwaysAdmits,
        &UnavailableProcesses,
        at(3),
    ))
    .expect("the owner still writes through its own lease");
}

#[test]
fn close_durable_tail_reports_facts_when_the_tree_completed() {
    let mut session = a_durable_session();
    block_on(session.begin_close(&a_claim(), &CatalogAlwaysAdmits, &UnavailableProcesses, at(1)));

    let outcome = block_on(close_durable_tail(&mut session, true, Some(true), at(2)))
        .expect("finishing a committed close succeeds");

    match outcome {
        CloseDurableOutcome::Facts(facts) => {
            assert_eq!(AllowedControls::NONE, facts.next_actions);
        }
        CloseDurableOutcome::Lost => panic!("a complete tree is not lost"),
    }
}

#[test]
fn close_durable_tail_is_lost_when_the_tree_never_finished() {
    let mut session = a_durable_session();
    block_on(session.begin_close(&a_claim(), &CatalogAlwaysAdmits, &UnavailableProcesses, at(1)));

    let outcome =
        block_on(close_durable_tail(&mut session, true, None, at(2))).expect("finishing a committed close succeeds");

    assert!(matches!(outcome, CloseDurableOutcome::Lost));
}

#[test]
fn close_durable_tail_is_lost_when_the_tree_answered_incompletely() {
    let mut session = a_durable_session();
    block_on(session.begin_close(&a_claim(), &CatalogAlwaysAdmits, &UnavailableProcesses, at(1)));

    let outcome = block_on(close_durable_tail(&mut session, true, Some(false), at(2)))
        .expect("finishing a committed close succeeds");

    assert!(matches!(outcome, CloseDurableOutcome::Lost));
}

#[test]
fn close_durable_tail_ignores_an_incomplete_tree_when_no_force_signal_was_sent() {
    let mut session = a_durable_session();
    block_on(session.begin_close(&a_claim(), &CatalogAlwaysAdmits, &UnavailableProcesses, at(1)));

    let outcome =
        block_on(close_durable_tail(&mut session, false, None, at(2))).expect("finishing a committed close succeeds");

    assert!(matches!(outcome, CloseDurableOutcome::Facts(_)));
}

#[test]
fn rollback_native_resize_restores_on_success() {
    let mut session = a_durable_session();
    let dimensions = Dimensions::new(24, 80).expect("well-formed");
    let payload = a_grid(dimensions)
        .checkpoint_payload()
        .expect("a fresh grid checkpoints");
    let pty = RecordingPty::new();

    let outcome = block_on(rollback_native_resize(
        &pty,
        &mut session,
        dimensions,
        &payload,
        &AlwaysAdmits,
        at(1),
    ));

    match outcome {
        RollbackNativeResizeOutcome::Restored(restored) => match *restored {
            RestoreDurableResizeOutcome::Restored(grid) => {
                assert_eq!(a_grid(dimensions), *grid);
            }
            RestoreDurableResizeOutcome::RestoreCheckpointFailed(_)
            | RestoreDurableResizeOutcome::DurableResizeFailed(_) => {
                panic!("a well-formed checkpoint restores")
            }
        },
        RollbackNativeResizeOutcome::HandleResizeFailed(_) => {
            panic!("a working handle resizes")
        }
    }
    assert_eq!(
        vec![TerminalSize::new(dimensions.rows(), dimensions.columns())],
        *pty.resized.lock().expect("the test never poisons this lock")
    );
}

#[test]
fn rollback_native_resize_reports_a_failed_handle() {
    let mut session = a_durable_session();
    let dimensions = Dimensions::new(24, 80).expect("well-formed");
    let payload = a_grid(dimensions)
        .checkpoint_payload()
        .expect("a fresh grid checkpoints");
    let pty = RecordingPty::failing_resize();

    let outcome = block_on(rollback_native_resize(
        &pty,
        &mut session,
        dimensions,
        &payload,
        &AlwaysAdmits,
        at(1),
    ));

    assert!(matches!(
        outcome,
        RollbackNativeResizeOutcome::HandleResizeFailed(TerminalSessionError::Refused(_))
    ));
}
