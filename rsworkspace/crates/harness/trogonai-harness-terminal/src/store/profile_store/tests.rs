use std::path::Path;

use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use futures_executor::block_on;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::ProcessInstanceToken;

use crate::authority::{AuthorityGrant, HolderProof};
use crate::cursor::RawRange;
use crate::request::StartPersistence;
use crate::shell::Backend;

use super::super::authority_store::write_authority;
use super::super::durable_session::{CreateInput, ProfileCapacity, StoreError};
use super::super::naming::{checkpoint_name, journal_name};
use super::super::record::{PersistedTermination, Record};
use super::super::record_store::save_record;
use super::super::wire::JournalFile;
use super::*;

fn id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

fn text(value: &str) -> AuthorityText {
    AuthorityText::new(value).expect("bounded text")
}

fn absolute(value: &str) -> AbsolutePath {
    AbsolutePath::new(value).expect("an absolute path")
}

async fn open_store(home: &Arc<MemoryPrivateDir>, path: &str) -> ProfileStore {
    let roots = MemoryPrivateRoots::new().with_root(path, Arc::clone(home) as Arc<dyn PrivateDirHandle>);
    ProfileStore::open(&roots, Path::new(path), Options::default())
        .await
        .expect("a fresh home opens cleanly")
}

async fn open_store_with(home: &Arc<MemoryPrivateDir>, path: &str, options: Options) -> ProfileStore {
    let roots = MemoryPrivateRoots::new().with_root(path, Arc::clone(home) as Arc<dyn PrivateDirHandle>);
    ProfileStore::open(&roots, Path::new(path), options)
        .await
        .expect("a fresh home opens cleanly")
}

fn owner_capability(home: &Arc<MemoryPrivateDir>) -> Arc<dyn PrivateDirHandle> {
    owner_dir(home, "owner-1")
}

fn owner_dir(home: &Arc<MemoryPrivateDir>, owner: &str) -> Arc<dyn PrivateDirHandle> {
    let trogonai_dir = home.dir(Profile::DIR_NAME).expect(".trogonai-agent was created");
    let sessions_dir = trogonai_dir.dir(Profile::SESSIONS_DIR).expect("sessions was created");
    block_on(sessions_dir.open_or_create_child_dir(
        &LeafName::new(owner).expect("a leaf name"),
        trogonai_harness_host::private_state::Mode::PRIVATE_DIR,
    ))
    .expect("an owner directory can be created")
    .into_handle()
}

/// A capability on the owner directory not restricted to either branch,
/// matching what a caller already holding its own session's capability
/// passes to the reload and owner-catalog functions in this module: they
/// read and write both the state branch and the proofs branch, which
/// `ProfileStore::open_capability`'s two routes each reach only one of.
fn unrestricted_capability(home: &Arc<MemoryPrivateDir>) -> SessionChildCapability {
    let owner_dir = owner_capability(home);
    block_on(SessionChildCapability::init(owner_dir, "owner-1", Mode::Writable))
        .expect("an owner directory that exists opens unrestricted")
}

fn principal(cwd: &str) -> Principal {
    Principal {
        profile_user: text("profile-user"),
        durable_session_id: id("owner-1"),
        workspace_root: text("/workspace"),
        cwd: text(cwd),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    }
}

fn a_record(session_id: &SessionId, cwd: &str) -> Record {
    Record {
        session_id: session_id.clone(),
        owner_session_id: id("owner-1"),
        host_identity: "host".into(),
        backend_identity: "backend".into(),
        shell: "/bin/sh".into(),
        cwd: cwd.into(),
        command: None,
        timeout_ms: None,
        timeout_at_ms: None,
        timed_out: false,
        backend: Backend::Native,
        lifecycle: crate::lifecycle::Lifecycle::Running,
        attention: crate::attention::AttentionState::default(),
        dimensions: crate::render::Dimensions::new(24, 80).expect("a non-zero size"),
        pid: None,
        process_token: None,
        takeover_owner_pid: None,
        takeover_owner_process_token: None,
        output_cursor: crate::cursor::RawCursor::new(std::num::NonZeroU64::new(1).expect("nonzero"), 0),
        available_from: crate::cursor::RawCursor::new(std::num::NonZeroU64::new(1).expect("nonzero"), 0),
        raw_gap: None,
        raw_replay_exact: true,
        screen_recovery: crate::checkpoint::ScreenRecovery::Unavailable(
            crate::checkpoint::ScreenUnavailableReason::Missing,
        ),
        checkpoint_payload_bytes: 0,
        journal_payload_bytes: 0,
        journal_files: Vec::<JournalFile>::new(),
        journal_cleanup_through: 0,
        checkpoint_generation: 0,
        checkpoint_cleanup_generation: None,
        next_event_id: 1,
        acknowledged_event_id: 0,
        event_gap_through: 0,
        event_cleanup_through: 0,
        monitor_count: 0,
        authority_generation: AuthorityGeneration::first(),
        authority_revoked: false,
        termination: None::<PersistedTermination>,
        created_at_ms: 1,
        updated_at_ms: 1,
    }
}

fn a_grant() -> AuthorityGrant {
    AuthorityGrant::new(
        principal("/workspace"),
        ActorRole::Human,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a well-formed grant")
}

fn resident_capability(home: &Arc<MemoryPrivateDir>, session_id: &str) -> SessionChildCapability {
    block_on(SessionChildCapability::init(
        Arc::clone(home) as Arc<dyn PrivateDirHandle>,
        &format!("/home/p/.trogonai-agent/sessions/{session_id}"),
        Mode::Writable,
    ))
    .expect("a private directory is one trogonai will keep state in")
}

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

fn resident_input(session_id: &SessionId) -> CreateInput {
    CreateInput {
        session_id: session_id.clone(),
        host_identity: "host-1".to_string(),
        shell: "/bin/sh".to_string(),
        cwd: "/workspace".to_string(),
        command: None,
        timeout_ms: None,
        backend: Backend::Native,
        dimensions: crate::render::Dimensions::new(24, 80).expect("a well-formed size"),
        persistence: StartPersistence::new(
            a_grant(),
            HolderProof::new([7u8; 32]).expect("a well-formed holder proof"),
        ),
        now_ms: 1_000,
    }
}

fn a_resident(home: &Arc<MemoryPrivateDir>, session_id: &SessionId) -> DurableSession {
    block_on(DurableSession::create(
        resident_capability(home, session_id.as_str()),
        resident_input(session_id),
        Options::default(),
        &FixedEntropy::repeating([0xab]),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts")
}

/// Writes a real session to disk, filed under `owner_session_id`'s own
/// directory, the layout `open_existing`, `open_terminal` and `recover`
/// all scan. The store must already be open, so `.trogonai-agent/sessions` exists.
fn a_terminal_session(
    home: &Arc<MemoryPrivateDir>,
    owner_session_id: &SessionId,
    terminal_id: &SessionId,
) -> DurableSession {
    a_terminal_session_with_backend(home, owner_session_id, terminal_id, Backend::Native)
}

/// [`a_terminal_session`], with `backend` on both the record and the
/// grant's principal instead of always [`Backend::Native`].
///
/// `validate_recovery_principal` (store/proof.rs) rejects a record and a
/// principal that disagree about the backend, so a `Backend::Tmux`
/// session must set it in both places, not just on the record.
fn a_terminal_session_with_backend(
    home: &Arc<MemoryPrivateDir>,
    owner_session_id: &SessionId,
    terminal_id: &SessionId,
    backend: Backend,
) -> DurableSession {
    let mut input = resident_input(terminal_id);
    input.backend = backend;
    input.persistence = StartPersistence::new(
        AuthorityGrant::new(
            Principal {
                durable_session_id: owner_session_id.clone(),
                backend,
                ..principal("/workspace")
            },
            ActorRole::Human,
            AllowedControls::full(),
            AuthorityGeneration::first(),
            Vec::new(),
        )
        .expect("a well-formed grant"),
        HolderProof::new([7u8; 32]).expect("a well-formed holder proof"),
    );
    let capability = block_on(SessionChildCapability::init(
        owner_dir(home, owner_session_id.as_str()),
        owner_session_id.as_str(),
        Mode::Writable,
    ))
    .expect("an owner directory that exists opens unrestricted");
    block_on(DurableSession::create(
        capability,
        input,
        Options::default(),
        &FixedEntropy::repeating([0xab]),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts")
}

/// A [`ResidentDurable`] handle wrapping a bare [`DurableSession`], the
/// same shape [`ProfileStore::open_terminal`] itself builds for a
/// resident reified straight off disk. `DurableSession`'s own
/// [`ResidentDurable`] impl is already exactly this pass-through, so a
/// distinct fake type would only duplicate it; this is the one seam
/// every one of these tests actually needs, a way to get a
/// `DurableSession` into [`ProfileStore::residents`]'s handle shape.
fn resident_handle(session: DurableSession) -> Rc<Mutex<dyn ResidentDurable>> {
    Rc::new(Mutex::new(session))
}

fn register_a_resident(store: &mut ProfileStore, session_id: &SessionId, session: DurableSession) {
    store.register_resident(session_id.clone(), resident_handle(session));
}

fn locked_session_id(handle: &Rc<Mutex<dyn ResidentDurable>>) -> SessionId {
    block_on(handle.lock()).durable().facts().session_id
}

#[test]
fn register_resident_is_found_by_its_own_session_id() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let session_id = id("r-session");

    register_a_resident(&mut store, &session_id, a_resident(&home, &session_id));

    let resident = store
        .resident_by_id(&session_id)
        .expect("the resident just registered is found by its own id");
    assert_eq!(locked_session_id(&resident), session_id);
}

#[test]
#[should_panic(expected = "a resident is already registered under this session id")]
fn register_resident_panics_on_a_second_registration_under_the_same_id() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let session_id = id("r-session");

    register_a_resident(&mut store, &session_id, a_resident(&home, &session_id));
    register_a_resident(
        &mut store,
        &session_id,
        a_resident(&MemoryPrivateDir::new(), &session_id),
    );
}

#[test]
fn unregister_resident_hands_back_what_was_registered_and_forgets_it() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let session_id = id("r-session");
    register_a_resident(&mut store, &session_id, a_resident(&home, &session_id));

    let removed = store
        .unregister_resident(&session_id)
        .expect("the resident just registered is handed back");
    assert_eq!(locked_session_id(&removed), session_id);

    assert!(store.resident_by_id(&session_id).is_none());
    assert!(store.unregister_resident(&session_id).is_none());
}

#[test]
fn release_terminal_stops_tracking_the_resident() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let session_id = id("r-session");
    register_a_resident(&mut store, &session_id, a_resident(&home, &session_id));

    store.release_terminal(&session_id);

    assert!(store.resident_by_id(&session_id).is_none());
}

#[test]
fn resident_by_id_finds_nothing_for_a_session_never_registered() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));

    assert!(store.resident_by_id(&id("nobody")).is_none());
}

#[test]
fn open_capability_reaches_an_owner_that_is_there() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);

    block_on(store.open_capability(&id("owner-1"), CapabilityRoute::State))
        .expect("an owner directory that exists opens cleanly");
    block_on(store.open_capability(&id("owner-1"), CapabilityRoute::Proofs))
        .expect("the proofs route opens the same directory");
}

#[test]
fn open_capability_reports_not_found_for_an_owner_that_never_ran() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));

    let error = block_on(store.open_capability(&id("nobody"), CapabilityRoute::State))
        .expect_err("no such owner was ever recorded");

    assert!(matches!(error, ChildStoreError::NotFound));
}

#[test]
fn open_existing_resumes_a_session_a_record_names() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let record = a_record(&terminal_id, "/workspace/project");
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");

    let session = block_on(store.open_existing(&id("owner-1"), &terminal_id))
        .expect("a record filed under its own owner resumes");

    assert_eq!(session.facts().session_id, terminal_id);
}

#[test]
fn open_existing_rejects_a_record_naming_a_different_owner() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let mut record = a_record(&terminal_id, "/workspace/project");
    record.owner_session_id = id("owner-2");
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");

    let error = block_on(store.open_existing(&id("owner-1"), &terminal_id))
        .expect_err("a record naming a different owner is rejected");

    assert!(matches!(error, OpenExistingError::InvalidTerminalRecord));
}

#[test]
fn open_existing_reports_not_found_for_a_terminal_never_recorded() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);

    let error = block_on(store.open_existing(&id("owner-1"), &id("r-terminal"))).expect_err("no record was ever saved");

    assert!(matches!(error, OpenExistingError::Load(LoadRecordError::NotFound)));
}

#[test]
fn open_terminal_rejects_a_session_already_resident() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let terminal_id = id("r-terminal");
    register_a_resident(&mut store, &terminal_id, a_resident(&home, &terminal_id));

    let error = block_on(store.open_terminal(&terminal_id))
        .expect_err("a resident already registered under this id is rejected");

    assert!(matches!(error, OpenTerminalError::TerminalSessionResident));
}

#[test]
fn open_terminal_rejects_more_than_one_owner_naming_the_same_terminal() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let terminal_id = id("r-terminal");
    a_terminal_session(&home, &id("owner-1"), &terminal_id);
    a_terminal_session(&home, &id("owner-2"), &terminal_id);

    let error =
        block_on(store.open_terminal(&terminal_id)).expect_err("two owners naming the same terminal id is a conflict");

    assert!(matches!(error, OpenTerminalError::DuplicateTerminalSession));
}

#[test]
fn ensure_profile_capacity_is_a_no_op_under_budget() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));

    block_on(store.ensure_profile_capacity(0, &id("active-1"))).expect("an empty profile never exceeds its own budget");
}

#[test]
fn ensure_profile_capacity_evicts_a_completed_checkpoint_over_budget() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store_with(
        &home,
        "/home/p",
        Options {
            per_session_limit: 50,
            profile_limit: 50,
            ..Options::default()
        },
    ));
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let mut record = a_record(&terminal_id, "/workspace");
    record.lifecycle = crate::lifecycle::Lifecycle::Closed;
    record.checkpoint_generation = 1;
    record.checkpoint_payload_bytes = 100;
    record.screen_recovery = crate::checkpoint::ScreenRecovery::Available(
        crate::checkpoint::CheckpointEnvelope::new(
            std::num::NonZeroU16::new(1).expect("nonzero"),
            record.output_cursor,
            std::num::NonZeroU32::new(100).expect("nonzero"),
            crate::checkpoint::CheckpointChecksum::of(&[0u8; 100]),
        )
        .expect("a small payload fits"),
    );
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");
    let checkpoint = ManagedName::new(checkpoint_name(&terminal_id, 1)).expect("a well-formed name");
    block_on(capability.atomic_replace(ManagedChildKind::TerminalState, &checkpoint, &[0u8; 160]))
        .expect("a checkpoint file writes down");

    block_on(store.ensure_profile_capacity(0, &id("active-1")))
        .expect("evicting the one completed checkpoint clears the budget");

    let error = block_on(capability.stat(ManagedChildKind::TerminalState, &checkpoint))
        .expect_err("the evicted checkpoint file is gone");
    assert!(matches!(error, ChildStoreError::NotFound));
}

#[test]
fn retry_pending_cleanups_runs_cleanly_over_an_owner_with_a_saved_record() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let record = a_record(&terminal_id, "/workspace");
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");

    block_on(store.retry_pending_cleanups()).expect("a session with nothing pending retries cleanly");
}

#[test]
fn scan_payload_candidates_is_empty_for_a_profile_with_no_sessions() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));

    let candidates = block_on(store.scan_payload_candidates()).expect("an empty profile scans cleanly");

    assert_eq!(candidates.total_bytes, 0);
    assert!(candidates.items.is_empty());
}

#[test]
fn scan_payload_candidates_counts_a_completed_sessions_real_payload_bytes() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let mut record = a_record(&terminal_id, "/workspace");
    record.lifecycle = crate::lifecycle::Lifecycle::Closed;
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");
    block_on(capability.atomic_replace(
        ManagedChildKind::TerminalState,
        &ManagedName::new(journal_name(&terminal_id, 0)).expect("a well-formed name"),
        &[0u8; 250],
    ))
    .expect("a journal segment writes down");

    let candidates = block_on(store.scan_payload_candidates()).expect("scanning succeeds");

    assert_eq!(candidates.total_bytes, 250);
    assert_eq!(candidates.items.len(), 1);
}

#[test]
fn recover_leaves_a_journal_segment_no_record_names_to_whoever_is_writing_it() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let journal = ManagedName::new(journal_name(&terminal_id, 0)).expect("a well-formed name");
    block_on(capability.atomic_replace(ManagedChildKind::TerminalState, &journal, b"partial"))
        .expect("a journal segment writes down with no record naming it");

    let recovered = block_on(store.recover(
        &super::super::owner_fixture::instance_identity(0xee, 900),
        UnixMillis::new(1_000),
        &UnavailableProcesses,
    ))
    .expect("recovery finishes even for an owner with no valid record");

    assert!(recovered.sessions.is_empty());
    assert!(recovered.diagnostics.is_empty());
    block_on(capability.stat(ManagedChildKind::TerminalState, &journal))
        .expect("an artifact with no record may be a start still in flight");
}

#[test]
fn recover_keeps_a_closed_session_of_a_gone_owner_with_no_repairs_needed() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let terminal_id = id("r-terminal");
    a_terminal_session(&home, &id("owner-1"), &terminal_id);
    let mut capability = unrestricted_capability(&home);
    let mut record = block_on(load_record(&mut capability, &terminal_id)).expect("just written above");
    record.lifecycle = crate::lifecycle::Lifecycle::Closed;
    record.host_identity = super::super::owner_fixture::instance_owner(0x01, 301);
    record.updated_at_ms = 2;
    block_on(save_record(&mut capability, &record)).expect("the closed record saves");

    let recovered = block_on(store.recover(
        &super::super::owner_fixture::instance_identity(0xee, 900),
        UnixMillis::new(2),
        &super::super::owner_fixture::ScriptedProcesses::default(),
    ))
    .expect("a closed session with nothing to repair recovers cleanly");

    assert_eq!(recovered.sessions.len(), 1);
    assert!(recovered.diagnostics.is_empty());
}

#[test]
fn recover_leaves_a_closed_legacy_session_with_no_process_evidence_alone() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let terminal_id = id("r-terminal");
    a_terminal_session(&home, &id("owner-1"), &terminal_id);
    let mut capability = unrestricted_capability(&home);
    let mut record = block_on(load_record(&mut capability, &terminal_id)).expect("just written above");
    record.lifecycle = crate::lifecycle::Lifecycle::Closed;
    block_on(save_record(&mut capability, &record)).expect("the closed record saves");

    let recovered = block_on(store.recover(
        &super::super::owner_fixture::instance_identity(0xee, 900),
        UnixMillis::new(2),
        &UnavailableProcesses,
    ))
    .expect("recovery finishes");

    assert!(recovered.sessions.is_empty());
    assert_eq!(
        record,
        block_on(load_record(&mut capability, &terminal_id)).expect("still filed")
    );
}

/// Recovery must retain access to the terminal holder proof needed for tmux handoff.
///
/// A `Backend::Tmux`, `Lifecycle::Starting` session recovered off disk
/// used to hard-fail here: `open_existing`'s session carried only a
/// [`CapabilityRoute::State`]-restricted capability, which
/// `load_recovery_execution_scope`'s holder-proof read needs
/// [`ManagedChildKind::TerminalProofs`] to reach, so it always failed
/// with `ChildStoreError::OutsideCapability(TerminalState)`; that error
/// shape is not one `is_definitive_recovery_authority_error` recognizes,
/// so `recover` propagated it instead of demoting the session to the
/// tmux handoff. This drives a real `ProfileStore::recover` over a
/// genuinely persisted tmux session (record and grant's principal both
/// naming [`Backend::Tmux`], so the authority validates) and asserts it
/// reaches `recovered.sessions` instead.
#[test]
fn recover_hands_off_a_starting_tmux_session_instead_of_failing_on_its_holder_proof() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    let owner_session_id = id("owner-1");
    let terminal_id = id("r-terminal");
    let session = a_terminal_session_with_backend(&home, &owner_session_id, &terminal_id, Backend::Tmux);
    assert_eq!(Backend::Tmux, session.record().backend);
    assert_eq!(crate::lifecycle::Lifecycle::Starting, session.record().lifecycle);
    drop(session);

    let recovered = block_on(store.recover(
        &super::super::owner_fixture::instance_identity(0xee, 900),
        UnixMillis::new(1_000),
        &UnavailableProcesses,
    ))
    .expect("a starting tmux session hands off instead of failing recovery");

    assert_eq!(recovered.sessions.len(), 1);
    assert_eq!(terminal_id, recovered.sessions[0].record().session_id.clone());
    assert!(
        recovered.diagnostics.is_empty(),
        "expected no diagnostics, got {:?}",
        recovered.diagnostics
    );
}

#[test]
fn a_fresh_owner_catalog_claim_is_minted_and_reads_back_the_same() {
    let home = MemoryPrivateDir::new();
    let _store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let mut capability = unrestricted_capability(&home);
    let entropy = FixedEntropy::repeating([7]);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let input = OwnerCatalogAuthorityReload {
        profile_user: text("profile-user"),
        durable_session_id: id("owner-1"),
        workspace_root: absolute("/workspace"),
        transport_role: TransportRole::Interactive,
        actor: ActorRole::Agent,
    };

    let minted = block_on(load_or_create_owner_catalog_claim(
        &mut capability,
        input.clone(),
        &entropy,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("a fresh entry mints and files cleanly");

    let reloaded = block_on(load_or_create_owner_catalog_claim(
        &mut capability,
        input,
        &entropy,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("the same entry is read back rather than minted again");

    assert_eq!(minted, reloaded);
}

#[test]
fn reload_authority_claim_reads_back_a_grant_matching_the_holder_proof() {
    let home = MemoryPrivateDir::new();
    let _store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let record = a_record(&terminal_id, "/workspace/project");
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");

    let mut principal = principal("/workspace/project");
    let grant = AuthorityGrant::new(
        principal.clone(),
        ActorRole::Agent,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a grant that allows something");
    let proof = HolderProof::new([9; 32]).expect("a non-empty proof");
    block_on(write_authority(&mut capability, &terminal_id, &grant, &proof, false))
        .expect("a valid authority writes down");
    block_on(super::super::proof_store::write_proof(
        &mut capability,
        &terminal_id,
        &proof,
    ))
    .expect("a proof writes down");

    principal.cwd = text("/workspace/project");
    let held = block_on(reload_authority_claim(
        &mut capability,
        AuthorityReload {
            terminal_session_id: terminal_id,
            principal,
            actor: ActorRole::Agent,
            generation: AuthorityGeneration::first(),
        },
    ))
    .expect("a claim matching the grant and proof reloads cleanly");

    assert_eq!(held.controls(), AllowedControls::full());
}

#[test]
fn reload_authority_claim_refuses_a_stale_generation() {
    let home = MemoryPrivateDir::new();
    let _store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let mut record = a_record(&terminal_id, "/workspace/project");
    record.authority_generation = AuthorityGeneration::first().next().expect("a second generation");
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");

    let principal = principal("/workspace/project");
    let grant = AuthorityGrant::new(
        principal.clone(),
        ActorRole::Agent,
        AllowedControls::full(),
        record.authority_generation,
        Vec::new(),
    )
    .expect("a grant that allows something");
    let proof = HolderProof::new([9; 32]).expect("a non-empty proof");
    block_on(write_authority(&mut capability, &terminal_id, &grant, &proof, false))
        .expect("a valid authority writes down");
    block_on(super::super::proof_store::write_proof(
        &mut capability,
        &terminal_id,
        &proof,
    ))
    .expect("a proof writes down");

    let error = block_on(reload_authority_claim(
        &mut capability,
        AuthorityReload {
            terminal_session_id: terminal_id,
            principal,
            actor: ActorRole::Agent,
            generation: AuthorityGeneration::first(),
        },
    ))
    .expect_err("a claim presenting the first generation is stale");

    assert!(matches!(error, ReloadAuthorityError::StaleAuthorityGeneration));
}

#[test]
fn reload_owner_authority_claim_recovers_cwd_and_backend_from_durable_state() {
    let home = MemoryPrivateDir::new();
    let _store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let record = a_record(&terminal_id, "/workspace/project");
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");

    let principal = principal("/workspace/project");
    let grant = AuthorityGrant::new(
        principal.clone(),
        ActorRole::Agent,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a grant that allows something");
    let proof = HolderProof::new([9; 32]).expect("a non-empty proof");
    block_on(write_authority(&mut capability, &terminal_id, &grant, &proof, false))
        .expect("a valid authority writes down");
    block_on(super::super::proof_store::write_proof(
        &mut capability,
        &terminal_id,
        &proof,
    ))
    .expect("a proof writes down");

    let held = block_on(reload_owner_authority_claim(
        &mut capability,
        OwnerAuthorityReload {
            terminal_session_id: terminal_id,
            profile_user: text("profile-user"),
            durable_session_id: id("owner-1"),
            workspace_root: text("/workspace"),
            transport_role: TransportRole::Interactive,
            actor: ActorRole::Agent,
        },
    ))
    .expect("cwd and backend are recovered from the record rather than trusted");

    assert_eq!(held.claim().principal.cwd.as_str(), "/workspace/project");
}

#[test]
fn a_profile_store_tracks_its_own_options() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));

    assert_eq!(store.options(), &Options::default());
}

#[test]
fn verify_owner_catalog_claim_accepts_a_freshly_minted_entry() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let mut capability = unrestricted_capability(&home);
    let entropy = FixedEntropy::repeating([3]);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();

    let claim = block_on(load_or_create_owner_catalog_claim(
        &mut capability,
        OwnerCatalogAuthorityReload {
            profile_user: text("profile-user"),
            durable_session_id: id("owner-1"),
            workspace_root: absolute("/workspace"),
            transport_role: TransportRole::Interactive,
            actor: ActorRole::Agent,
        },
        &entropy,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("a fresh entry mints and files cleanly");

    block_on(store.verify_owner_catalog_claim(&claim)).expect("the entry just minted verifies against itself");
}

#[test]
fn reload_human_takeover_authority_claim_mints_an_owner_catalog_claim_for_an_agent_owned_terminal() {
    let home = MemoryPrivateDir::new();
    let _store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let record = a_record(&terminal_id, "/workspace/project");
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");

    let principal = principal("/workspace/project");
    let grant = AuthorityGrant::new(
        principal,
        ActorRole::Agent,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a grant that allows something");
    let proof = HolderProof::new([9; 32]).expect("a non-empty proof");
    block_on(write_authority(&mut capability, &terminal_id, &grant, &proof, false))
        .expect("a valid authority writes down");
    block_on(super::super::proof_store::write_proof(
        &mut capability,
        &terminal_id,
        &proof,
    ))
    .expect("a proof writes down");

    let entropy = FixedEntropy::repeating([5]);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();

    let held = block_on(reload_human_takeover_authority_claim(
        &mut capability,
        OwnerAuthorityReload {
            terminal_session_id: terminal_id,
            profile_user: text("profile-user"),
            durable_session_id: id("owner-1"),
            workspace_root: text("/workspace"),
            transport_role: TransportRole::Interactive,
            actor: ActorRole::Human,
        },
        &entropy,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("a human may take over an agent-owned terminal through the owner catalog");

    assert_eq!(held.controls(), AllowedControls::human_takeover());
    assert_eq!(held.claim().actor, ActorRole::Human);
}

#[test]
fn facts_from_record_reports_what_a_record_says_right_now() {
    let terminal_id = id("r-terminal");
    let mut record = a_record(&terminal_id, "/workspace/project");
    record.output_cursor = crate::cursor::RawCursor::new(std::num::NonZeroU64::new(1).expect("nonzero"), 10);
    record.monitor_count = 3;

    let facts = facts_from_record(&record);

    assert_eq!(facts.session_id, terminal_id);
    assert_eq!(facts.lifecycle, record.lifecycle);
    assert_eq!(facts.backend, record.backend);
    assert!(facts.model_managed);
    assert!(!facts.timed_out);
    assert_eq!(facts.output.cursor(), record.output_cursor);
    assert_eq!(
        facts.output.unread_range(),
        Some(RawRange::new(record.available_from, record.output_cursor).expect("same segment, start before end"))
    );
}

#[test]
fn cleanup_partial_start_deletes_both_branches_artifacts() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let terminal_id = id("r-terminal");
    let mut state = block_on(store.open_capability(&id("owner-1"), CapabilityRoute::State))
        .expect("an owner directory that exists opens cleanly");
    let mut proofs = block_on(store.open_capability(&id("owner-1"), CapabilityRoute::Proofs))
        .expect("the proofs route opens the same directory");
    let record = a_record(&terminal_id, "/workspace/project");
    block_on(save_record(&mut state, &record)).expect("a valid record saves");
    let proof = HolderProof::new([9; 32]).expect("a non-empty proof");
    block_on(super::super::proof_store::write_proof(
        &mut proofs,
        &terminal_id,
        &proof,
    ))
    .expect("a proof writes down");

    block_on(cleanup_partial_start(&mut state, &mut proofs, &terminal_id));

    let remaining_state = block_on(state.iterate(ManagedChildKind::TerminalState)).expect("the branch still lists");
    assert!(remaining_state.is_empty());
    let remaining_proofs = block_on(proofs.iterate(ManagedChildKind::TerminalProofs)).expect("the branch still lists");
    assert!(remaining_proofs.is_empty());
}

fn a_token() -> ProcessInstanceToken {
    ProcessInstanceToken::from_str(&format!("linux:{}:9182734", "0".repeat(32))).expect("a well-formed process token")
}

#[test]
fn rollback_unreleased_start_deletes_the_artifacts_an_unreleased_start_wrote() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let owner_id = id("owner-1");
    let session_id = id("r-session");
    let session = block_on(DurableSession::create(
        unrestricted_capability(&home),
        resident_input(&session_id),
        Options::default(),
        &FixedEntropy::repeating([0xab]),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts");

    block_on(store.rollback_unreleased_start(session)).expect("rolls back");

    let mut state =
        block_on(store.open_capability(&owner_id, CapabilityRoute::State)).expect("the owner directory still opens");
    let remaining_state = block_on(state.iterate(ManagedChildKind::TerminalState)).expect("the branch still lists");
    assert!(remaining_state.is_empty());
    let mut proofs =
        block_on(store.open_capability(&owner_id, CapabilityRoute::Proofs)).expect("the owner directory still opens");
    let remaining_proofs = block_on(proofs.iterate(ManagedChildKind::TerminalProofs)).expect("the branch still lists");
    assert!(remaining_proofs.is_empty());
}

#[test]
fn rollback_unreleased_start_refuses_a_session_whose_child_already_started() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let session_id = id("r-session");
    let mut session = block_on(DurableSession::create(
        unrestricted_capability(&home),
        resident_input(&session_id),
        Options::default(),
        &FixedEntropy::repeating([0xab]),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts");
    block_on(session.mark_started("42".to_string(), &a_token(), UnixMillis::new(1_000))).expect("starts");

    assert!(matches!(
        block_on(store.rollback_unreleased_start(session)),
        Err(StoreError::InvalidLifecycle)
    ));
}

#[test]
fn owner_catalog_lists_a_terminal_the_claim_is_entitled_to_see() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let mut capability = unrestricted_capability(&home);
    let terminal_id = id("r-terminal");
    let record = a_record(&terminal_id, "/workspace/project");
    block_on(save_record(&mut capability, &record)).expect("a valid record saves");

    let principal = principal("/workspace/project");
    let grant = AuthorityGrant::new(
        principal.clone(),
        ActorRole::Agent,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a grant that allows something");
    let proof = HolderProof::new([9; 32]).expect("a non-empty proof");
    block_on(write_authority(&mut capability, &terminal_id, &grant, &proof, false))
        .expect("a valid authority writes down");
    block_on(super::super::proof_store::write_proof(
        &mut capability,
        &terminal_id,
        &proof,
    ))
    .expect("a proof writes down");

    let entropy = FixedEntropy::repeating([7]);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let claim = block_on(load_or_create_owner_catalog_claim(
        &mut capability,
        OwnerCatalogAuthorityReload {
            profile_user: text("profile-user"),
            durable_session_id: id("owner-1"),
            workspace_root: absolute("/workspace"),
            transport_role: TransportRole::Interactive,
            actor: ActorRole::Agent,
        },
        &entropy,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("a fresh entry mints cleanly");

    let entries = block_on(store.owner_catalog(
        &claim,
        &trogonai_harness_host::background_process::UnavailableProcesses,
        &clock,
    ))
    .expect("a matching claim lists cleanly");

    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].cwd, "/workspace/project");
    assert_eq!(entries[0].workspace_root, text("/workspace"));
    assert_eq!(entries[0].facts.session_id, terminal_id);
}

const LEGACY_ROOT: &str = "/home/p/.trogonai-agent/terminal-sessions";

fn legacy_terminal_dir(legacy: &Arc<MemoryPrivateDir>, terminal_id: &SessionId) -> Arc<dyn PrivateDirHandle> {
    block_on(legacy.open_or_create_child_dir(
        &LeafName::new(terminal_id.as_str()).expect("a leaf name"),
        trogonai_harness_host::private_state::Mode::PRIVATE_DIR,
    ))
    .expect("a legacy terminal directory can be created")
    .into_handle()
}

fn a_legacy_terminal(legacy: &Arc<MemoryPrivateDir>, terminal_id: &SessionId) {
    let capability = block_on(SessionChildCapability::init(
        legacy_terminal_dir(legacy, terminal_id),
        format!("{LEGACY_ROOT}/{terminal_id}"),
        Mode::Writable,
    ))
    .expect("a private directory is one trogonai will keep state in");
    block_on(DurableSession::create(
        capability,
        resident_input(terminal_id),
        Options::default(),
        &FixedEntropy::repeating([0xab]),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts");
}

fn legacy_record_remains(legacy: &Arc<MemoryPrivateDir>, terminal_id: &SessionId) -> bool {
    let mut capability = block_on(SessionChildCapability::init(
        legacy_terminal_dir(legacy, terminal_id),
        "legacy",
        Mode::ReadOnly,
    ))
    .expect("a private directory is one trogonai will keep state in");
    block_on(load_record(&mut capability, terminal_id)).is_ok()
}

fn adopt(store: &ProfileStore, legacy: &Arc<MemoryPrivateDir>) -> usize {
    block_on(store.adopt_legacy_terminals(Arc::clone(legacy) as Arc<dyn PrivateDirHandle>, Path::new(LEGACY_ROOT)))
}

#[test]
fn a_terminal_an_earlier_trogonai_kept_apart_is_filed_beside_the_session_that_started_it() {
    let home = MemoryPrivateDir::new();
    let mut store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let legacy = MemoryPrivateDir::new();
    let terminal_id = id("r-terminal");
    a_legacy_terminal(&legacy, &terminal_id);

    assert_eq!(adopt(&store, &legacy), 1);

    let filed =
        block_on(store.open_existing(&id("owner-1"), &terminal_id)).expect("the terminal is filed beside its owner");
    assert_eq!(filed.record().session_id, terminal_id);
    block_on(store.open_terminal(&terminal_id)).expect("a scan of every owner finds the terminal exactly once");
    store.release_terminal(&terminal_id);
    assert!(!legacy_record_remains(&legacy, &terminal_id));
    assert_eq!(adopt(&store, &legacy), 0, "a moved terminal is moved once");
}

#[test]
fn a_legacy_terminal_whose_owner_is_no_longer_filed_is_left_where_it_is() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    let legacy = MemoryPrivateDir::new();
    let terminal_id = id("r-terminal");
    a_legacy_terminal(&legacy, &terminal_id);

    assert_eq!(adopt(&store, &legacy), 0);
    assert!(legacy_record_remains(&legacy, &terminal_id));
}

#[test]
fn a_legacy_directory_holding_no_terminal_record_is_left_alone() {
    let home = MemoryPrivateDir::new();
    let store = block_on(open_store(&home, "/home/p"));
    owner_capability(&home);
    let legacy = MemoryPrivateDir::new();
    legacy_terminal_dir(&legacy, &id("0123456789abcdef"));

    assert_eq!(adopt(&store, &legacy), 0);
    assert!(
        block_on(legacy.children())
            .expect("the legacy root lists")
            .iter()
            .any(|leaf| leaf.as_str() == "0123456789abcdef")
    );
}
