use std::num::{NonZeroU16, NonZeroU32, NonZeroU64};
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Entropy;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use super::*;
use crate::attention::ActorRole;
use crate::authority::{AllowedControls, AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
use crate::checkpoint::{CheckpointChecksum, CheckpointEnvelope};
use crate::engine::CHECKPOINT_SCHEMA_REVISION;
use crate::render::Dimensions;
use crate::request::StartPersistence;
use crate::shell::Backend;
use crate::store::durable_session::{CreateInput, ProfileCapacity};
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

fn initial_cursor() -> RawCursor {
    RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0)
}

#[test]
fn replaying_nothing_leaves_the_grid_untouched() {
    let mut session = a_durable_session();
    let mut grid = Grid::new(80, 24).expect("a well-formed grid");
    let before = grid.checkpoint_payload().expect("a checkpoint");

    block_on(replay_engine(
        &mut session,
        &mut grid,
        initial_cursor(),
        initial_cursor(),
    ))
    .expect("replaying an empty span succeeds");

    assert_eq!(before, grid.checkpoint_payload().expect("a checkpoint"));
}

#[test]
fn replaying_the_journal_matches_feeding_the_same_bytes_directly() {
    let mut session = a_durable_session();
    block_on(session.append(b"hello, world", at(1), &AlwaysAdmits)).expect("appends");
    let output = session.output_cursor();

    let mut replayed = Grid::new(80, 24).expect("a well-formed grid");
    block_on(replay_engine(&mut session, &mut replayed, initial_cursor(), output))
        .expect("replaying a well-formed journal succeeds");

    let mut fed_directly = Grid::new(80, 24).expect("a well-formed grid");
    fed_directly
        .feed(b"hello, world")
        .expect("feeding the grid directly succeeds");

    assert_eq!(
        fed_directly.checkpoint_payload().expect("a checkpoint"),
        replayed.checkpoint_payload().expect("a checkpoint")
    );
}

#[test]
fn a_start_cursor_past_what_was_written_is_a_store_error() {
    let mut session = a_durable_session();
    block_on(session.append(b"hi", at(1), &AlwaysAdmits)).expect("appends");
    let mut grid = Grid::new(80, 24).expect("a well-formed grid");
    let past_the_end = RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 1000);
    let further_still = RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 2000);

    let error = block_on(replay_engine(&mut session, &mut grid, past_the_end, further_still))
        .expect_err("a start cursor past what was written cannot be read");

    assert!(matches!(error, ReplayEngineError::Store(StoreError::InvalidCursor)));
}

/// `replay_engine` asks `durable.read` for `cursor`, the position it has reached so far,
/// never for `output`, the position it is trying to reach.
#[test]
fn an_output_cursor_past_what_was_written_is_corrupt_not_a_store_error() {
    let mut session = a_durable_session();
    block_on(session.append(b"hi", at(1), &AlwaysAdmits)).expect("appends");
    let mut grid = Grid::new(80, 24).expect("a well-formed grid");
    let past_the_end = RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 1000);

    let error = block_on(replay_engine(&mut session, &mut grid, initial_cursor(), past_the_end))
        .expect_err("a target beyond what was written cannot be reached");

    assert!(matches!(error, ReplayEngineError::Corrupt));
}

fn a_checkpoint_envelope(grid: &Grid, applied_cursor: RawCursor) -> CheckpointEnvelope {
    let payload = grid.checkpoint_payload().expect("a well-formed grid checkpoints");
    CheckpointEnvelope::new(
        NonZeroU16::new(CHECKPOINT_SCHEMA_REVISION).expect("a revision past zero"),
        applied_cursor,
        NonZeroU32::new(u32::try_from(payload.len()).expect("a small payload")).expect("a payload past zero"),
        CheckpointChecksum::of(&payload),
    )
    .expect("a payload within the bound")
}

#[test]
fn reconstructing_with_nothing_written_and_no_checkpoint_hands_back_an_untouched_grid() {
    let mut session = a_durable_session();
    let expected = Grid::new(80, 24).expect("a well-formed grid");

    let grid = block_on(reconstruct_engine(&mut session, at(1))).expect("nothing to replay yet");

    assert_eq!(
        expected.checkpoint_payload().expect("a checkpoint"),
        grid.checkpoint_payload().expect("a checkpoint")
    );
}

#[test]
fn reconstructing_with_no_checkpoint_replays_the_whole_journal_from_the_start() {
    let mut session = a_durable_session();
    block_on(session.append(b"hello, world", at(1), &AlwaysAdmits)).expect("appends");

    let grid = block_on(reconstruct_engine(&mut session, at(2)))
        .expect("a raw-replay-exact session with no checkpoint replays from the start");

    let mut fed_directly = Grid::new(80, 24).expect("a well-formed grid");
    fed_directly
        .feed(b"hello, world")
        .expect("feeding the grid directly succeeds");
    assert_eq!(
        fed_directly.checkpoint_payload().expect("a checkpoint"),
        grid.checkpoint_payload().expect("a checkpoint")
    );
}

#[test]
fn reconstructing_from_a_checkpoint_replays_only_what_came_after_it() {
    let mut session = a_durable_session();
    block_on(session.append(b"hello, ", at(1), &AlwaysAdmits)).expect("appends");
    let checkpoint_cursor = session.output_cursor();
    let mut checkpointed = Grid::new(80, 24).expect("a well-formed grid");
    checkpointed
        .feed(b"hello, ")
        .expect("feeding the grid directly succeeds");
    let envelope = a_checkpoint_envelope(&checkpointed, checkpoint_cursor);
    block_on(session.store_checkpoint(
        envelope,
        &checkpointed.checkpoint_payload().expect("a checkpoint"),
        at(2),
        &AlwaysAdmits,
    ))
    .expect("a well-formed checkpoint is stored");
    block_on(session.append(b"world", at(3), &AlwaysAdmits)).expect("appends");

    let grid = block_on(reconstruct_engine(&mut session, at(4)))
        .expect("a contiguous checkpoint restores and replays forward");

    let mut fed_directly = Grid::new(80, 24).expect("a well-formed grid");
    fed_directly
        .feed(b"hello, world")
        .expect("feeding the grid directly succeeds");
    assert_eq!(
        fed_directly.checkpoint_payload().expect("a checkpoint"),
        grid.checkpoint_payload().expect("a checkpoint")
    );
}

#[test]
fn reconstructing_after_a_raw_gap_fails_without_touching_the_journal() {
    let mut session = a_durable_session();
    block_on(session.append(b"hello", at(1), &AlwaysAdmits)).expect("appends");
    block_on(session.begin_raw_gap(at(2))).expect("a live session can open a raw gap");

    let error = block_on(reconstruct_engine(&mut session, at(3)))
        .expect_err("a session with no exact raw replay cannot be reconstructed");

    assert!(matches!(error, ReconstructEngineError::RawGap));
    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::RawGap),
        session.record().screen_recovery
    );
}

#[test]
fn a_checkpoint_from_the_legacy_revision_restores_instead_of_replaying() {
    let mut session = a_durable_session();
    block_on(session.append(b"journal", at(1), &AlwaysAdmits)).expect("appends");
    let checkpoint_cursor = session.output_cursor();
    let mut checkpointed = Grid::new(80, 24).expect("a well-formed grid");
    checkpointed
        .feed(b"checkpoint")
        .expect("feeding the grid directly succeeds");
    let mut payload = checkpointed.checkpoint_payload().expect("a checkpoint");
    // The previous revision ends before the flag for saved last-column
    // cells, which this session does not have.
    assert_eq!(payload.pop(), Some(0));
    let legacy_revision = CHECKPOINT_SCHEMA_REVISION - 1;
    payload[4..6].copy_from_slice(&legacy_revision.to_le_bytes());
    let envelope = CheckpointEnvelope::new(
        NonZeroU16::new(legacy_revision).expect("a revision past zero"),
        checkpoint_cursor,
        NonZeroU32::new(u32::try_from(payload.len()).expect("a small payload")).expect("a payload past zero"),
        CheckpointChecksum::of(&payload),
    )
    .expect("a payload within the bound");
    block_on(session.store_checkpoint(envelope, &payload, at(2), &AlwaysAdmits))
        .expect("a legacy checkpoint is stored");

    let grid = block_on(reconstruct_engine(&mut session, at(3))).expect("a legacy checkpoint restores");

    assert_eq!(
        checkpointed.checkpoint_payload().expect("a checkpoint"),
        grid.checkpoint_payload().expect("a checkpoint")
    );
    assert_ne!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::UnsupportedSchema),
        session.record().screen_recovery
    );
}

/// This pins that order: the explicit check below has to run before
/// `contiguous_after_checkpoint`, not rely on `Grid::restore_checkpoint`'s own later
/// revision check, which by then would already be behind a contiguity check that could
/// report a different fault first.
#[test]
fn a_checkpoint_from_an_unsupported_schema_falls_back_to_a_full_replay() {
    let mut session = a_durable_session();
    block_on(session.append(b"hello, world", at(1), &AlwaysAdmits)).expect("appends");
    let checkpoint_cursor = session.output_cursor();
    let mut checkpointed = Grid::new(80, 24).expect("a well-formed grid");
    checkpointed
        .feed(b"hello, world")
        .expect("feeding the grid directly succeeds");
    let payload = checkpointed.checkpoint_payload().expect("a checkpoint");
    let envelope = CheckpointEnvelope::new(
        NonZeroU16::new(CHECKPOINT_SCHEMA_REVISION + 1).expect("a revision past zero"),
        checkpoint_cursor,
        NonZeroU32::new(u32::try_from(payload.len()).expect("a small payload")).expect("a payload past zero"),
        CheckpointChecksum::of(&payload),
    )
    .expect("a payload within the bound");
    block_on(session.store_checkpoint(envelope, &payload, at(2), &AlwaysAdmits))
        .expect("the store does not itself validate the engine's own schema revision");

    let grid = block_on(reconstruct_engine(&mut session, at(3)))
        .expect("an unsupported schema falls back to replaying from the start");

    let mut fed_directly = Grid::new(80, 24).expect("a well-formed grid");
    fed_directly
        .feed(b"hello, world")
        .expect("feeding the grid directly succeeds");
    assert_eq!(
        fed_directly.checkpoint_payload().expect("a checkpoint"),
        grid.checkpoint_payload().expect("a checkpoint")
    );
    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::UnsupportedSchema),
        session.record().screen_recovery
    );
}
