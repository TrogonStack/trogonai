use std::num::{NonZeroU16, NonZeroU32, NonZeroU64};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::checkpoint::CheckpointTooLargeError;
use crate::store::naming::close_transaction_name;
use futures_executor::block_on;
use trogonai_harness_host::background_process::{BackgroundProcessError, UnavailableProcesses};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;
use trogonai_harness_types::SessionId;

use crate::attention::{ActorRole, Attention};
use crate::authority::{AllowedControls, AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
use crate::render::Dimensions;
use crate::request::StartPersistence;
use crate::shell::Backend;
use crate::store::close_store::write_close_transaction;
use crate::store::{CLOSE_TRANSACTION_SCHEMA_VERSION, CloseTransaction};
use crate::{AuthorityText, TerminalLifetime, TransportRole};

use super::*;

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
    ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

struct AlwaysRefuses;

impl ProfileCapacity for AlwaysRefuses {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _additional_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Err(StoreError::CapacityExceeded) })
    }
}

/// Admits at most `limit` bytes in total across every call.
struct AdmitsUpTo {
    limit: u64,
    taken: std::sync::atomic::AtomicU64,
}

impl ProfileCapacity for AdmitsUpTo {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        additional_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async move {
            let taken = self.taken.load(Ordering::Acquire);
            if taken + additional_bytes > self.limit {
                return Err(StoreError::CapacityExceeded);
            }
            self.taken.store(taken + additional_bytes, Ordering::Release);
            Ok(())
        })
    }
}

const NOW: UnixMillis = UnixMillis::new(1_000);

fn id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(NonZeroU64::new(segment).expect("nonzero"), offset)
}

fn a_token() -> ProcessInstanceToken {
    ProcessInstanceToken::from_str(&format!("linux:{}:9182734", "0".repeat(32))).expect("a well-formed process token")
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

fn a_grant() -> AuthorityGrant {
    let principal = Principal {
        profile_user: AuthorityText::new("p").expect("well-formed text"),
        durable_session_id: id("r-session"),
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

fn create_input() -> CreateInput {
    CreateInput {
        session_id: id("r-session"),
        host_identity: "host-1".to_string(),
        shell: "/bin/sh".to_string(),
        cwd: "/workspace".to_string(),
        command: None,
        timeout_ms: None,
        backend: Backend::Native,
        dimensions: Dimensions::new(24, 80).expect("a well-formed size"),
        persistence: StartPersistence::new(a_grant(), HolderProof::new([7u8; 32]).expect("nonzero")),
        now_ms: NOW.as_millis(),
    }
}

fn a_session_with(options: Options) -> DurableSession {
    block_on(DurableSession::create(
        writable_capability(),
        create_input(),
        options,
        &FixedEntropy(0xab),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts")
}

fn a_session() -> DurableSession {
    a_session_with(Options::default())
}

fn small_segments() -> Options {
    Options {
        segment_bytes: 4,
        ..Options::default()
    }
}

fn reserve() -> u64 {
    checkpoint_reserve_bytes(Dimensions::new(24, 80).expect("a well-formed size"))
}

fn checkpoint_for(payload: &[u8], at: RawCursor) -> CheckpointEnvelope {
    CheckpointEnvelope::new(
        NonZeroU16::new(1).expect("nonzero"),
        at,
        NonZeroU32::new(u32::try_from(payload.len()).expect("small")).expect("nonzero"),
        CheckpointChecksum::of(payload),
    )
    .expect("a small checkpoint")
}

fn append(session: &mut DurableSession, bytes: &[u8]) {
    block_on(session.append(bytes, NOW, &AlwaysAdmits)).expect("output appends");
}

fn store_checkpoint(session: &mut DurableSession, payload: &[u8]) {
    let envelope = checkpoint_for(payload, session.output_cursor());
    block_on(session.store_checkpoint(envelope, payload, NOW, &AlwaysAdmits)).expect("a checkpoint stores");
}

fn file_exists(session: &mut DurableSession, name: &str) -> bool {
    let name = ManagedName::new(name.to_string()).expect("a well-formed name");
    block_on(
        session
            .state
            .open_file_read_only(ManagedChildKind::TerminalState, &name),
    )
    .is_ok()
}

#[test]
fn creating_a_session_writes_its_journal_proof_authority_and_record() {
    let mut session = a_session();
    assert_eq!(Lifecycle::Starting, session.record.lifecycle);
    assert_eq!("abababababababababababababababab", session.record.backend_identity);
    assert_eq!(id("r-session"), session.record.owner_session_id);
    assert_eq!(1, session.record.journal_files.len());
    assert_eq!(cursor(1, 0), session.output_cursor());
    assert!(session.journal.is_some());
    assert!(!session.registered);
    assert!(file_exists(&mut session, &journal_name(&id("r-session"), 1)));
    assert_eq!(0, session.record.monitor_count);
    let scope = block_on(session.load_recovery_execution_scope()).expect("the authority reads back");
    assert_eq!("/workspace", scope.workspace_root);
}

#[test]
fn creating_a_session_the_profile_refuses_fails_before_writing() {
    let result = block_on(DurableSession::create(
        writable_capability(),
        create_input(),
        Options::default(),
        &FixedEntropy(0),
        &AlwaysRefuses,
    ));
    assert!(matches!(result, Err(StoreError::CapacityExceeded)));
}

#[test]
fn creating_a_session_whose_reserve_exceeds_its_own_limit_is_refused() {
    let options = Options {
        per_session_limit: 1,
        ..Options::default()
    };
    let result = block_on(DurableSession::create(
        writable_capability(),
        create_input(),
        options,
        &FixedEntropy(0),
        &AlwaysAdmits,
    ));
    assert!(matches!(result, Err(StoreError::CapacityExceeded)));
}

#[test]
fn creating_a_session_honours_an_injected_crash_after_the_journal() {
    let options = Options {
        fail_at: Some(FailurePoint::AfterJournalCreate),
        ..Options::default()
    };
    let result = block_on(DurableSession::create(
        writable_capability(),
        create_input(),
        options,
        &FixedEntropy(0),
        &AlwaysAdmits,
    ));
    assert!(matches!(
        result,
        Err(StoreError::InjectedCrash(FailurePoint::AfterJournalCreate))
    ));
}

#[test]
fn appending_output_advances_the_cursor_and_the_journal_extent() {
    let mut session = a_session();
    append(&mut session, b"hello");
    assert_eq!(cursor(1, 5), session.output_cursor());
    assert_eq!(5, session.record.journal_payload_bytes);
    let extent = session.record.journal_files[0];
    assert_eq!(cursor(1, 5), extent.range.end());
    assert_eq!(CheckpointChecksum::of(b"hello"), extent.checksum);
    append(&mut session, b"");
    assert_eq!(cursor(1, 5), session.output_cursor());
}

#[test]
fn appending_output_crossing_a_segment_boundary_rolls_to_a_fresh_file() {
    let mut session = a_session_with(small_segments());
    append(&mut session, b"abcdefgh");
    assert_eq!(cursor(1, 8), session.output_cursor());
    let files = &session.record.journal_files;
    assert_eq!(2, files.len());
    assert_eq!((1, 4), (files[0].file_id, files[0].payload_bytes));
    assert_eq!(cursor(1, 4), files[1].range.start());
    assert_eq!(cursor(1, 8), files[1].range.end());
    assert_eq!(CheckpointChecksum::of(b"efgh"), files[1].checksum);
    assert!(file_exists(&mut session, &journal_name(&id("r-session"), 2)));
}

#[test]
fn appending_output_honours_an_injected_failure() {
    let mut session = a_session_with(Options {
        fail_at: Some(FailurePoint::Append),
        ..Options::default()
    });
    let result = block_on(session.append(b"x", NOW, &AlwaysAdmits));
    assert!(matches!(result, Err(StoreError::InjectedFailure(FailurePoint::Append))));
}

#[test]
fn appending_past_the_session_limit_without_a_checkpoint_is_refused() {
    let mut session = a_session_with(Options {
        per_session_limit: reserve() + 4,
        segment_bytes: 4,
        ..Options::default()
    });
    append(&mut session, b"abcd");
    let result = block_on(session.append(b"e", NOW, &AlwaysAdmits));
    assert!(matches!(result, Err(StoreError::CapacityExceeded)));
}

#[test]
fn appending_past_the_session_limit_evicts_journal_a_checkpoint_covers() {
    let mut session = a_session_with(Options {
        per_session_limit: reserve() + 8,
        segment_bytes: 4,
        ..Options::default()
    });
    append(&mut session, b"abcdefgh");
    store_checkpoint(&mut session, b"screen");
    append(&mut session, b"ijkl");
    assert_eq!(cursor(1, 12), session.output_cursor());
    assert_eq!(cursor(1, 4), session.available_cursor());
    assert_eq!(8, session.record.journal_payload_bytes);
    assert_eq!(0, session.record.journal_cleanup_through);
    assert!(!file_exists(&mut session, &journal_name(&id("r-session"), 1)));
}

#[test]
fn appending_past_the_profile_limit_evicts_then_asks_again() {
    let profile = AdmitsUpTo {
        limit: 8,
        taken: std::sync::atomic::AtomicU64::new(0),
    };
    let mut session = a_session_with(small_segments());
    block_on(session.append(b"abcdefgh", NOW, &profile)).expect("fits");
    store_checkpoint(&mut session, b"screen");
    let result = block_on(session.append(b"ijkl", NOW, &profile));
    assert!(matches!(result, Err(StoreError::CapacityExceeded)));
    assert_eq!(1, session.record.journal_files.len());
}

#[test]
fn marking_a_session_started_records_its_process_and_an_event() {
    let mut session = a_session();
    block_on(session.mark_started("42".to_string(), &a_token(), NOW)).expect("starts");
    assert_eq!(Lifecycle::Running, session.record.lifecycle);
    assert_eq!(Some("42".to_string()), session.record.pid);
    assert_eq!(Some(a_token().as_str().to_string()), session.record.process_token);
    assert_eq!(2, session.record.next_event_id);
    let event = block_on(session.load_event(1)).expect("reads").expect("written");
    assert_eq!(HostEvent::Lifecycle, event.kind);
    let again = block_on(session.mark_started("43".to_string(), &a_token(), NOW));
    assert!(matches!(again, Err(StoreError::InvalidLifecycle)));
}

#[test]
fn a_session_opened_with_a_timeout_gets_its_deadline_when_the_child_starts() {
    let mut session = block_on(DurableSession::create(
        writable_capability(),
        CreateInput {
            timeout_ms: Some(SessionTimeout::new(5_000).expect("five seconds is a length")),
            ..create_input()
        },
        Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts");
    assert_eq!(None, session.timeout_at_ms(), "nothing runs before it starts");

    block_on(session.mark_started("42".to_string(), &a_token(), NOW)).expect("starts");
    assert_eq!(Some(NOW.as_millis() + 5_000), session.timeout_at_ms());

    block_on(session.mark_timed_out(NOW)).expect("marks");
    assert!(session.record.timed_out);
    block_on(session.mark_timed_out(NOW)).expect("saying so twice is saying it once");
}

#[test]
fn a_session_with_no_deadline_has_no_timeout_to_have_run_past() {
    let mut session = a_session();
    assert!(matches!(
        block_on(session.mark_timed_out(NOW)),
        Err(StoreError::InvalidLifecycle)
    ));
}

#[test]
fn persisting_a_termination_moves_to_exited_and_writes_an_event() {
    let mut session = a_session();
    block_on(session.persist_termination(PersistedTermination::Exited(3), NOW)).expect("terminates");
    assert_eq!(Lifecycle::Exited, session.record.lifecycle);
    assert_eq!(Some(PersistedTermination::Exited(3)), session.record.termination);
    assert_eq!(2, session.record.next_event_id);
    let invalid = block_on(session.persist_termination(PersistedTermination::Exited(300), NOW));
    assert!(matches!(invalid, Err(StoreError::Termination(_))));
}

#[test]
fn persisting_a_loss_moves_to_lost_and_lets_the_journal_go() {
    let mut session = a_session();
    block_on(session.persist_lost(NOW)).expect("lost");
    assert_eq!(Lifecycle::Lost, session.record.lifecycle);
    assert!(session.journal.is_none());
    assert!(is_completed(session.record.lifecycle));
}

#[test]
fn persisting_a_loss_honours_an_injected_failure_before_touching_anything() {
    let mut session = a_session_with(Options {
        fail_at: Some(FailurePoint::Finalization),
        ..Options::default()
    });
    let result = block_on(session.persist_lost(NOW));
    assert!(matches!(
        result,
        Err(StoreError::InjectedFailure(FailurePoint::Finalization))
    ));
    assert!(session.journal.is_some());
}

#[test]
fn finalizing_a_running_session_as_exited_moves_it_there_without_an_event() {
    let mut session = a_session();
    block_on(session.mark_started("42".to_string(), &a_token(), NOW)).expect("starts");
    let events_before = session.record.next_event_id;

    block_on(session.finalize_exited(NOW)).expect("finalizes");

    assert_eq!(Lifecycle::Exited, session.record.lifecycle);
    assert_eq!(None, session.record.termination);
    assert_eq!(events_before, session.record.next_event_id);
}

#[test]
fn finalizing_an_already_exited_session_is_a_no_op() {
    let mut session = a_session();
    block_on(session.persist_termination(PersistedTermination::Exited(0), NOW)).expect("terminates");
    let before = session.record.clone();

    block_on(session.finalize_exited(NOW)).expect("finalizes");

    assert_eq!(before, session.record);
}

#[test]
fn writes_after_a_committed_close_intent_are_refused() {
    let mut session = a_session();
    let transaction = CloseTransaction {
        schema_version: CLOSE_TRANSACTION_SCHEMA_VERSION,
        updated_at_ms: NOW.as_millis(),
        initiator_verifier: None,
        authority_generation: AuthorityGeneration::first(),
        authority_event: DurableEvent {
            id: 1,
            kind: HostEvent::AuthorityRevoked,
            lifecycle: Lifecycle::Starting,
            cursor: cursor(1, 0),
            created_at_ms: NOW.as_millis(),
        },
        lifecycle_event: None,
    };
    block_on(write_close_transaction(
        &mut session.state,
        &id("r-session"),
        &transaction,
    ))
    .expect("a close transaction writes");
    let result = block_on(session.mark_started("1".to_string(), &a_token(), NOW));
    assert!(matches!(result, Err(StoreError::CloseIntentCommitted)));
}

#[test]
fn releasing_handles_keeps_the_journal_while_the_session_lives() {
    let mut session = a_session();
    session.release_completed_handles();
    assert!(session.journal.is_some());
}

#[test]
fn storing_a_checkpoint_records_it_and_retires_the_one_before() {
    let mut session = a_session();
    append(&mut session, b"hello");
    store_checkpoint(&mut session, b"screen");
    assert!(matches!(session.record.screen_recovery, ScreenRecovery::Available(_)));
    assert_eq!(1, session.record.checkpoint_generation);
    assert_eq!(6, session.record.checkpoint_payload_bytes);
    assert_eq!(None, session.checkpoint_due_cursor());
    store_checkpoint(&mut session, b"screen2");
    assert_eq!(2, session.record.checkpoint_generation);
    assert_eq!(None, session.record.checkpoint_cleanup_generation);
    assert!(!file_exists(&mut session, &checkpoint_name(&id("r-session"), 1)));
    assert!(file_exists(&mut session, &checkpoint_name(&id("r-session"), 2)));
}

#[test]
fn storing_a_checkpoint_past_the_output_or_with_the_wrong_payload_is_refused() {
    let mut session = a_session();
    let ahead = checkpoint_for(b"screen", cursor(1, 9));
    let result = block_on(session.store_checkpoint(ahead, b"screen", NOW, &AlwaysAdmits));
    assert!(matches!(result, Err(StoreError::InvalidCheckpoint)));
    let mismatched = checkpoint_for(b"screen", cursor(1, 0));
    let result = block_on(session.store_checkpoint(mismatched, b"other!", NOW, &AlwaysAdmits));
    assert!(matches!(result, Err(StoreError::Checkpoint(_))));
}

#[test]
fn storing_a_checkpoint_the_session_has_no_room_for_is_refused() {
    let mut session = a_session_with(Options {
        per_session_limit: reserve() + 1,
        ..Options::default()
    });
    append(&mut session, b"x");
    let payload = vec![b's'; usize::try_from(reserve()).expect("small") + 1];
    let envelope = checkpoint_for(&payload, session.output_cursor());
    let result = block_on(session.store_checkpoint(envelope, &payload, NOW, &AlwaysAdmits));
    assert!(matches!(result, Err(StoreError::CapacityExceeded)));
}

#[test]
fn loading_a_checkpoint_with_none_saved_is_none() {
    let mut session = a_session();
    assert!(block_on(session.load_checkpoint()).expect("reads").is_none());
}

#[test]
fn loading_a_checkpoint_brings_back_what_was_stored() {
    let mut session = a_session();
    append(&mut session, b"hello");
    store_checkpoint(&mut session, b"screen");
    let checkpoint = block_on(session.load_checkpoint())
        .expect("reads")
        .expect("a checkpoint was stored");
    assert_eq!(b"screen".to_vec(), checkpoint.payload);
}

#[test]
fn loading_a_checkpoint_whose_file_went_missing_is_refused() {
    let mut session = a_session();
    append(&mut session, b"hello");
    store_checkpoint(&mut session, b"screen");
    let name = ManagedName::new(checkpoint_name(&id("r-session"), 1)).expect("well-formed");
    block_on(session.state.delete(ManagedChildKind::TerminalState, &name)).expect("deletes");
    assert!(matches!(
        block_on(session.load_checkpoint()),
        Err(StoreError::MissingCheckpoint)
    ));
}

#[test]
fn a_checkpoint_is_due_once_output_moves_a_segment_past_the_last_one() {
    let mut session = a_session_with(small_segments());
    assert_eq!(None, session.checkpoint_due_cursor());
    append(&mut session, b"abc");
    assert_eq!(None, session.checkpoint_due_cursor());
    append(&mut session, b"d");
    assert_eq!(Some(cursor(1, 4)), session.checkpoint_due_cursor());
    store_checkpoint(&mut session, b"screen");
    assert_eq!(None, session.checkpoint_due_cursor());
    block_on(session.begin_raw_gap(NOW)).expect("a gap begins");
    append(&mut session, b"e");
    assert_eq!(Some(cursor(2, 1)), session.checkpoint_due_cursor());
}

#[test]
fn marking_the_screen_unavailable_for_the_reason_already_recorded_at_generation_zero_is_a_no_op() {
    let mut session = a_session();
    let before = session.record.clone();

    block_on(session.mark_screen_unavailable(ScreenUnavailableReason::Missing, NOW)).expect("a no-op still answers");

    assert_eq!(before, session.record);
}

#[test]
fn marking_the_screen_unavailable_records_the_reason_and_clears_the_checkpoint() {
    let mut session = a_session();

    block_on(session.mark_screen_unavailable(ScreenUnavailableReason::RawGap, NOW)).expect("marks unavailable");

    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::RawGap),
        session.record.screen_recovery
    );
    assert_eq!(0, session.record.checkpoint_payload_bytes);
    assert_eq!(0, session.record.checkpoint_generation);
    assert_eq!(NOW.as_millis(), session.record.updated_at_ms);
}

#[test]
fn marking_the_screen_unavailable_over_a_saved_checkpoint_schedules_it_for_cleanup() {
    let mut session = a_session();
    store_checkpoint(&mut session, b"screen");
    let stored_generation = session.record.checkpoint_generation;
    assert_ne!(0, stored_generation);

    block_on(session.mark_screen_unavailable(ScreenUnavailableReason::RawGap, NOW)).expect("marks unavailable");

    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::RawGap),
        session.record.screen_recovery
    );
    assert_eq!(None, session.record.checkpoint_cleanup_generation);
    let name =
        ManagedName::new(checkpoint_name(&session.record.session_id, stored_generation)).expect("a well-formed name");
    assert!(
        block_on(
            session
                .state
                .open_file_read_only(ManagedChildKind::TerminalState, &name)
        )
        .is_err()
    );
}

#[test]
fn marking_the_screen_unavailable_at_a_nonzero_generation_for_the_same_reason_still_writes() {
    let mut session = a_session();
    store_checkpoint(&mut session, b"screen");
    session.record.screen_recovery = ScreenRecovery::Unavailable(ScreenUnavailableReason::RawGap);
    let before_updated_at = session.record.updated_at_ms;

    block_on(session.mark_screen_unavailable(ScreenUnavailableReason::RawGap, UnixMillis::new(NOW.as_millis() + 1)))
        .expect("marks unavailable");

    assert_ne!(before_updated_at, session.record.updated_at_ms);
}

#[test]
fn loading_an_event_that_was_never_written_is_none() {
    let mut session = a_session();
    assert!(block_on(session.load_event(9)).expect("reads").is_none());
}

#[test]
fn appending_events_numbers_them_and_cleans_up_acknowledged_ones() {
    let mut session = a_session();
    assert_eq!(
        1,
        block_on(session.append_event(HostEvent::Output, NOW)).expect("writes")
    );
    assert_eq!(
        2,
        block_on(session.append_event(HostEvent::Output, NOW)).expect("writes")
    );
    session.record.acknowledged_event_id = 1;
    block_on(session.retry_event_cleanup()).expect("cleans");
    assert_eq!(1, session.record.event_cleanup_through);
    assert!(block_on(session.load_event(1)).expect("reads").is_none());
    assert!(block_on(session.load_event(2)).expect("reads").is_some());
}

#[test]
fn acknowledging_an_event_not_yet_written_is_refused() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    assert!(matches!(
        block_on(session.acknowledge(2, NOW)),
        Err(StoreError::UnknownEventId)
    ));
}

#[test]
fn acknowledging_an_event_advances_the_record_and_cleans_up() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.acknowledge(1, NOW)).expect("acknowledges");
    assert_eq!(1, session.record.acknowledged_event_id);
    assert_eq!(1, session.record.event_cleanup_through);
    assert!(block_on(session.load_event(1)).expect("reads").is_none());
}

#[test]
fn acknowledging_an_already_acknowledged_event_just_retries_cleanup() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.acknowledge(1, NOW)).expect("acknowledges");
    block_on(session.acknowledge(1, NOW)).expect("acknowledges again");
    assert_eq!(1, session.record.acknowledged_event_id);
}

#[test]
fn acknowledging_honours_an_injected_failure() {
    let mut session = a_session_with(Options {
        fail_at: Some(FailurePoint::Acknowledgement),
        ..Options::default()
    });
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    assert!(matches!(
        block_on(session.acknowledge(1, NOW)),
        Err(StoreError::InjectedFailure(FailurePoint::Acknowledgement))
    ));
    assert_eq!(0, session.record.acknowledged_event_id);
}

#[test]
fn acknowledging_honours_an_injected_crash_after_the_record() {
    let mut session = a_session_with(Options {
        fail_at: Some(FailurePoint::AfterAcknowledgementRecord),
        ..Options::default()
    });
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    assert!(matches!(
        block_on(session.acknowledge(1, NOW)),
        Err(StoreError::InjectedCrash(FailurePoint::AfterAcknowledgementRecord))
    ));
    assert_eq!(1, session.record.acknowledged_event_id);
}

#[test]
fn replaying_events_asked_for_zero_or_past_the_retention_limit_is_refused() {
    let mut session = a_session();
    assert!(matches!(
        block_on(session.replay_events(0, 0)),
        Err(StoreError::InvalidEventReplayLimit)
    ));
    let too_many = usize::try_from(EVENT_RETENTION_LIMIT + 1).expect("small");
    assert!(matches!(
        block_on(session.replay_events(0, too_many)),
        Err(StoreError::InvalidEventReplayLimit)
    ));
}

#[test]
fn replaying_events_at_the_exhausted_id_is_refused() {
    let mut session = a_session();
    assert!(matches!(
        block_on(session.replay_events(u64::MAX, 10)),
        Err(StoreError::EventIdExhausted)
    ));
}

#[test]
fn replaying_events_brings_them_back_in_order() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    let replay = block_on(session.replay_events(0, 10)).expect("replays");
    assert_eq!(vec![1, 2, 3], replay.events.iter().map(|e| e.id).collect::<Vec<_>>());
    assert_eq!(0, replay.gap_through);
    assert_eq!(4, replay.next_event_id);
}

#[test]
fn replaying_events_skips_ahead_of_what_acknowledgement_already_retired() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.acknowledge(2, NOW)).expect("acknowledges");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    let replay = block_on(session.replay_events(0, 10)).expect("replays");
    assert_eq!(vec![3], replay.events.iter().map(|e| e.id).collect::<Vec<_>>());
}

#[test]
fn replaying_events_stops_at_the_requested_limit() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    let replay = block_on(session.replay_events(0, 2)).expect("replays");
    assert_eq!(vec![1, 2], replay.events.iter().map(|e| e.id).collect::<Vec<_>>());
    assert_eq!(3, replay.next_event_id);
}

#[test]
fn replaying_a_missing_event_is_refused() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    let name = ManagedName::new(event_name(&id("r-session"), 1)).expect("well-formed");
    block_on(session.state.delete(ManagedChildKind::TerminalState, &name)).expect("deletes");
    assert!(matches!(
        block_on(session.replay_events(0, 10)),
        Err(StoreError::MissingDurableEvent)
    ));
}

#[test]
fn resizing_updates_dimensions_and_gives_up_the_saved_checkpoint() {
    let mut session = a_session();
    append(&mut session, b"hello");
    store_checkpoint(&mut session, b"screen");
    let next = Dimensions::new(30, 100).expect("a well-formed size");
    block_on(session.resize(next, NOW, &AlwaysAdmits)).expect("resizes");
    assert_eq!(next, session.record.dimensions);
    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::ResizeUncheckpointed),
        session.record.screen_recovery
    );
    assert_eq!(0, session.record.checkpoint_generation);
    assert_eq!(Some(1), session.record.checkpoint_cleanup_generation);
    assert!(!session.record.raw_replay_exact);
    store_checkpoint(&mut session, b"screen");
    assert_eq!(1, session.record.checkpoint_generation);
    assert_eq!(None, session.record.checkpoint_cleanup_generation);
}

#[test]
fn resizing_beyond_what_the_session_or_profile_can_hold_is_refused() {
    let mut session = a_session_with(Options {
        per_session_limit: reserve(),
        ..Options::default()
    });
    let bigger = Dimensions::new(50, 200).expect("a well-formed size");
    assert!(matches!(
        session.check_resize_capacity(bigger),
        Err(StoreError::CapacityExceeded)
    ));
    let result = block_on(session.resize(bigger, NOW, &AlwaysAdmits));
    assert!(matches!(result, Err(StoreError::CapacityExceeded)));
    let mut roomy = a_session();
    let result = block_on(roomy.resize(bigger, NOW, &AlwaysRefuses));
    assert!(matches!(result, Err(StoreError::CapacityExceeded)));
    assert_eq!(
        Dimensions::new(24, 80).expect("a well-formed size"),
        roomy.record.dimensions
    );
}

#[test]
fn contains_finds_a_pattern_across_journal_files() {
    let mut session = a_session_with(small_segments());
    append(&mut session, b"abcdefgh");
    assert!(block_on(session.contains(b"cdef", cursor(1, 0))).expect("reads"));
    assert!(block_on(session.contains(b"gh", cursor(1, 6))).expect("reads"));
    assert!(!block_on(session.contains(b"abc", cursor(1, 1))).expect("reads"));
    assert!(!block_on(session.contains(b"xyz", cursor(1, 0))).expect("reads"));
    assert!(!block_on(session.contains(b"a", cursor(1, 9))).expect("reads"));
    assert!(matches!(
        block_on(session.contains(b"", cursor(1, 0))),
        Err(StoreError::InvalidMatchPattern)
    ));
}

#[test]
fn contains_skips_over_a_raw_gap() {
    let mut session = a_session();
    append(&mut session, b"abc");
    block_on(session.begin_raw_gap(NOW)).expect("a gap begins");
    append(&mut session, b"def");
    assert!(block_on(session.contains(b"def", cursor(1, 0))).expect("reads"));
    assert!(!block_on(session.contains(b"cdef", cursor(1, 0))).expect("reads"));
    assert!(block_on(session.contains(b"abc", cursor(1, 0))).expect("reads"));
}

#[test]
fn contains_reports_a_journal_segment_that_went_missing() {
    let mut session = a_session();
    append(&mut session, b"abc");
    let name = ManagedName::new(journal_name(&id("r-session"), 1)).expect("well-formed");
    block_on(session.state.delete(ManagedChildKind::TerminalState, &name)).expect("deletes");
    assert!(matches!(
        block_on(session.contains(b"abc", cursor(1, 0))),
        Err(StoreError::MissingJournalSegment)
    ));
}

#[test]
fn reading_zero_bytes_is_refused() {
    let mut session = a_session();
    assert!(matches!(
        block_on(session.read(cursor(1, 0), 0)),
        Err(StoreError::InvalidReadLength)
    ));
}

#[test]
fn reading_past_the_output_is_refused() {
    let mut session = a_session();
    append(&mut session, b"abc");
    assert!(matches!(
        block_on(session.read(cursor(1, 4), 10)),
        Err(StoreError::InvalidCursor)
    ));
}

#[test]
fn reading_brings_back_output_written_across_journal_files() {
    let mut session = a_session_with(small_segments());
    append(&mut session, b"abcdefgh");
    let page = block_on(session.read(cursor(1, 0), 100)).expect("reads");
    assert_eq!(b"abcdefgh".to_vec(), page.output);
    assert_eq!(Some(RawRange::new(cursor(1, 0), cursor(1, 8)).unwrap()), page.range);
    assert_eq!(None, page.gap);
}

#[test]
fn reading_stops_at_a_frame_limit() {
    let mut session = a_session();
    append(&mut session, b"abcdefgh");
    let page = block_on(session.read(cursor(1, 0), 3)).expect("reads");
    assert_eq!(b"abc".to_vec(), page.output);
    assert_eq!(Some(RawRange::new(cursor(1, 0), cursor(1, 3)).unwrap()), page.range);
}

#[test]
fn reading_at_the_output_cursor_brings_back_nothing() {
    let mut session = a_session();
    append(&mut session, b"abc");
    let page = block_on(session.read(cursor(1, 3), 10)).expect("reads");
    assert!(page.output.is_empty());
    assert_eq!(None, page.range);
    assert_eq!(None, page.gap);
}

#[test]
fn reading_from_before_a_raw_gap_stops_there_without_reporting_it() {
    let mut session = a_session();
    append(&mut session, b"abc");
    block_on(session.begin_raw_gap(NOW)).expect("a gap begins");
    append(&mut session, b"def");
    let page = block_on(session.read(cursor(1, 0), 10)).expect("reads");
    assert_eq!(b"abc".to_vec(), page.output);
    assert_eq!(None, page.gap);
}

#[test]
fn reading_from_within_a_raw_gap_jumps_to_where_output_resumes() {
    let mut session = a_session();
    append(&mut session, b"abc");
    let gap = block_on(session.begin_raw_gap(NOW)).expect("a gap begins");
    append(&mut session, b"def");
    let page = block_on(session.read(gap.missing_from(), 10)).expect("reads");
    assert_eq!(b"def".to_vec(), page.output);
    assert_eq!(Some(gap), page.gap);
}

#[test]
fn reading_reports_a_journal_segment_that_went_missing() {
    let mut session = a_session();
    append(&mut session, b"abc");
    let name = ManagedName::new(journal_name(&id("r-session"), 1)).expect("well-formed");
    block_on(session.state.delete(ManagedChildKind::TerminalState, &name)).expect("deletes");
    assert!(matches!(
        block_on(session.read(cursor(1, 0), 10)),
        Err(StoreError::MissingJournalSegment)
    ));
}

#[test]
fn beginning_a_raw_gap_moves_to_the_next_segment_and_collapses_an_earlier_gap() {
    let mut session = a_session();
    append(&mut session, b"hello");
    store_checkpoint(&mut session, b"screen");
    let gap = block_on(session.begin_raw_gap(NOW)).expect("a gap begins");
    assert_eq!(cursor(1, 5), gap.missing_from());
    assert_eq!(cursor(2, 0), gap.available_from());
    assert_eq!(cursor(2, 0), session.output_cursor());
    assert_eq!(cursor(1, 0), session.available_cursor());
    assert_eq!(2, session.record.journal_files.len());
    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::RawGap),
        session.record.screen_recovery
    );
    assert_eq!(None, session.record.checkpoint_cleanup_generation);
    assert!(!file_exists(&mut session, &checkpoint_name(&id("r-session"), 1)));
    append(&mut session, b"x");
    let collapsed = block_on(session.begin_raw_gap(NOW)).expect("a second gap begins");
    assert_eq!(cursor(1, 0), collapsed.missing_from());
    assert_eq!(cursor(3, 0), collapsed.available_from());
    assert_eq!(cursor(3, 0), session.available_cursor());
    assert_eq!(1, session.record.journal_files.len());
    assert_eq!(3, session.record.journal_files[0].file_id);
    assert_eq!(0, session.record.journal_payload_bytes);
    assert_eq!(0, session.record.journal_cleanup_through);
    assert!(!file_exists(&mut session, &journal_name(&id("r-session"), 1)));
    assert!(!file_exists(&mut session, &journal_name(&id("r-session"), 2)));
    assert!(file_exists(&mut session, &journal_name(&id("r-session"), 3)));
}

#[test]
fn beginning_a_raw_gap_needs_a_live_session() {
    let mut session = a_session();
    block_on(session.persist_lost(NOW)).expect("lost");
    assert!(matches!(
        block_on(session.begin_raw_gap(NOW)),
        Err(StoreError::InvalidLifecycle)
    ));
}

#[test]
fn evicting_covered_journals_drops_the_full_files_a_checkpoint_covers() {
    let mut session = a_session_with(small_segments());
    assert!(matches!(
        block_on(session.evict_live_covered_journals()),
        Err(StoreError::InvalidEviction)
    ));
    append(&mut session, b"abcdefghij");
    store_checkpoint(&mut session, b"screen");
    block_on(session.evict_live_covered_journals()).expect("evicts");
    assert_eq!(1, session.record.journal_files.len());
    assert_eq!(3, session.record.journal_files[0].file_id);
    assert_eq!(cursor(1, 8), session.available_cursor());
    let gap = session.record.raw_gap.expect("eviction leaves a gap");
    assert_eq!((cursor(1, 0), cursor(1, 8)), (gap.missing_from(), gap.available_from()));
    assert_eq!(2, session.record.journal_payload_bytes);
    assert!(!file_exists(&mut session, &journal_name(&id("r-session"), 2)));
    assert!(matches!(
        block_on(session.evict_live_covered_journals()),
        Err(StoreError::InvalidEviction)
    ));
    assert!(matches!(
        block_on(session.commit_journal_eviction(0)),
        Err(StoreError::InvalidEviction)
    ));
}

#[test]
fn evicting_every_journal_file_lets_the_handle_go() {
    let mut session = a_session_with(small_segments());
    append(&mut session, b"abcd");
    block_on(session.commit_journal_eviction(1)).expect("evicts");
    assert!(session.record.journal_files.is_empty());
    assert!(session.journal.is_none());
    assert_eq!(cursor(1, 4), session.available_cursor());
    assert_eq!(0, session.record.journal_payload_bytes);
    assert!(!file_exists(&mut session, &journal_name(&id("r-session"), 1)));
}

#[test]
fn evicting_a_live_sessions_output_is_refused() {
    let mut session = a_session();
    append(&mut session, b"hello");
    assert!(matches!(
        block_on(session.evict_completed_output()),
        Err(StoreError::InvalidEviction)
    ));
}

#[test]
fn evicting_a_completed_session_with_no_journal_payload_is_refused() {
    let mut session = a_session();
    block_on(session.persist_lost(NOW)).expect("lost");
    assert!(matches!(
        block_on(session.evict_completed_output()),
        Err(StoreError::InvalidEviction)
    ));
}

#[test]
fn evicting_a_completed_sessions_output_drops_every_journal_file() {
    let mut session = a_session();
    append(&mut session, b"hello");
    block_on(session.persist_lost(NOW)).expect("lost");
    block_on(session.evict_completed_output()).expect("evicts");
    assert!(session.record.journal_files.is_empty());
    assert_eq!(0, session.record.journal_payload_bytes);
    assert_eq!(cursor(1, 5), session.available_cursor());
}

#[test]
fn evicting_a_live_sessions_checkpoint_is_refused() {
    let mut session = a_session();
    append(&mut session, b"hello");
    store_checkpoint(&mut session, b"screen");
    assert!(matches!(
        block_on(session.evict_completed_checkpoint()),
        Err(StoreError::InvalidEviction)
    ));
}

#[test]
fn evicting_a_completed_session_with_no_checkpoint_is_refused() {
    let mut session = a_session();
    block_on(session.persist_lost(NOW)).expect("lost");
    assert!(matches!(
        block_on(session.evict_completed_checkpoint()),
        Err(StoreError::InvalidEviction)
    ));
}

#[test]
fn evicting_a_completed_sessions_checkpoint_marks_its_screen_retention_evicted() {
    let mut session = a_session();
    append(&mut session, b"hello");
    store_checkpoint(&mut session, b"screen");
    let previous_generation = session.record.checkpoint_generation;
    block_on(session.persist_lost(NOW)).expect("lost");
    block_on(session.evict_completed_checkpoint()).expect("evicts");
    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::RetentionEvicted),
        session.record.screen_recovery
    );
    assert_eq!(0, session.record.checkpoint_payload_bytes);
    assert_eq!(0, session.record.checkpoint_generation);
    assert_eq!(None, session.record.checkpoint_cleanup_generation);
    assert!(!file_exists(
        &mut session,
        &checkpoint_name(&id("r-session"), previous_generation)
    ));
}

#[test]
fn resuming_a_session_carries_its_record_without_opening_a_journal() {
    let record = a_session().record;
    let options = Options::default();
    let resumed = DurableSession::resume(record.clone(), writable_capability(), None, options);
    assert_eq!(record, resumed.record);
    assert!(resumed.journal.is_none());
    assert!(!resumed.registered);
}

#[test]
fn a_session_whose_child_started_cannot_be_rolled_back() {
    let mut session = a_session();
    block_on(session.mark_started("42".to_string(), &a_token(), NOW)).expect("starts");
    assert!(matches!(
        session.into_unreleased_start(),
        Err(StoreError::InvalidLifecycle)
    ));
}

#[test]
fn a_session_past_starting_cannot_be_rolled_back() {
    let mut session = a_session();
    block_on(session.persist_lost(NOW)).expect("lost");
    assert!(matches!(
        session.into_unreleased_start(),
        Err(StoreError::InvalidLifecycle)
    ));
}

#[test]
fn an_unreleased_start_hands_back_its_record_and_capability() {
    let session = a_session();
    let record = session.record.clone();
    let (returned_record, _state) = session.into_unreleased_start().expect("still starting");
    assert_eq!(record, returned_record);
}

#[test]
fn a_revoked_authority_cannot_recover_an_execution_scope() {
    let mut session = a_session();
    let proof = HolderProof::new([7u8; 32]).expect("nonzero");
    block_on(authority_store::write_authority(
        &mut session.state,
        &id("r-session"),
        &a_grant(),
        &proof,
        true,
    ))
    .expect("rewrites");
    session.record.authority_revoked = true;
    assert!(matches!(
        block_on(session.load_recovery_execution_scope()),
        Err(StoreError::AuthorityRevoked)
    ));
}

#[test]
fn a_proof_that_does_not_verify_cannot_recover_an_execution_scope() {
    let mut session = a_session();
    let other = HolderProof::new([9u8; 32]).expect("nonzero");
    block_on(proof_store::write_proof(&mut session.state, &id("r-session"), &other)).expect("rewrites");
    assert!(matches!(
        block_on(session.load_recovery_execution_scope()),
        Err(StoreError::InvalidHolderProof)
    ));
}

#[test]
fn facts_describe_the_record() {
    let session = a_session();
    let facts = session.facts();
    assert_eq!(id("r-session"), facts.session_id);
    assert_eq!(Lifecycle::Starting, facts.lifecycle);
    assert_eq!(PersistenceLevel::Durable, facts.persistence);
    assert_eq!(AllowedControls::default(), facts.next_actions);
}

#[test]
fn the_record_accessor_returns_the_same_record_facts_is_built_from() {
    let session = a_session();
    assert_eq!(session.record.session_id, session.record().session_id);
    assert_eq!(session.record.lifecycle, session.record().lifecycle);
    assert_eq!(session.record.backend, session.record().backend);
}

#[test]
fn failure_points_match_only_the_configured_one() {
    let session = a_session_with(Options {
        fail_at: Some(FailurePoint::AfterEventWrite),
        ..Options::default()
    });
    assert!(session.close_failure_at(FailurePoint::AfterEventWrite));
    assert!(!session.close_failure_at(FailurePoint::AfterCloseCleanup));
}

#[test]
fn journal_checksums_match_the_bytes_on_disk() {
    let mut session = a_session();
    append(&mut session, b"hello");
    let checksum = block_on(session.journal_checksum(1, 5)).expect("reads");
    assert_eq!(CheckpointChecksum::of(b"hello"), checksum);
    assert!(matches!(
        block_on(session.journal_checksum(1, 4)),
        Err(StoreError::CorruptJournalSegment)
    ));
}

struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

fn a_process_owner() -> ProcessOwner {
    ProcessOwner::new(7, a_token().as_str()).expect("a well-formed process owner")
}

#[test]
fn persisting_attention_without_the_human_write_lease_drops_any_takeover_owner() {
    let mut session = a_session();
    block_on(
        session.persist_attention_with_owner(
            AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a takeover holding the lease is a state"),
            &a_process_owner(),
            NOW,
        ),
    )
    .expect("a human takeover with its owner persists");

    block_on(session.persist_attention(AttentionState::idle(), NOW)).expect("attention persists");

    assert_eq!(AttentionState::idle(), session.record.attention);
    assert_eq!(None, session.record.takeover_owner_pid);
    assert_eq!(None, session.record.takeover_owner_process_token);
}

#[test]
fn persisting_attention_with_the_human_write_lease_carries_the_current_takeover_owner_forward() {
    let mut session = a_session();
    let owner = a_process_owner();
    block_on(
        session.persist_attention_with_owner(
            AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a takeover holding the lease is a state"),
            &owner,
            NOW,
        ),
    )
    .expect("a human takeover with its owner persists");

    let unchanged = AttentionState::new(Attention::UserTakeover, WriteLease::Human)
        .expect("a takeover holding the lease is a state");
    block_on(session.persist_attention(unchanged, NOW)).expect("attention persists");

    assert_eq!(Some(owner.pid().to_string()), session.record.takeover_owner_pid);
    assert_eq!(
        Some(owner.token().to_string()),
        session.record.takeover_owner_process_token
    );
}

#[test]
fn persisting_the_same_attention_and_owner_again_is_a_no_op() {
    let mut session = a_session();
    let before = session.record.updated_at_ms;
    block_on(session.persist_attention(AttentionState::idle(), NOW)).expect("attention persists");
    assert_eq!(before, session.record.updated_at_ms);
}

#[test]
fn verifying_a_missing_process_owner_is_refused() {
    let session = a_session();
    assert!(matches!(
        session.verify_takeover_owner(None),
        Err(StoreError::InvalidAuthorityClaim)
    ));
}

#[test]
fn verifying_a_process_owner_that_does_not_match_the_record_is_refused() {
    let mut session = a_session();
    block_on(
        session.persist_attention_with_owner(
            AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a takeover holding the lease is a state"),
            &a_process_owner(),
            NOW,
        ),
    )
    .expect("a human takeover with its owner persists");
    let stranger = ProcessOwner::new(9, a_token().as_str()).expect("a well-formed process owner");
    assert!(matches!(
        session.verify_takeover_owner(Some(&stranger)),
        Err(StoreError::LeaseConflict)
    ));
}

#[test]
fn verifying_the_matching_process_owner_succeeds() {
    let mut session = a_session();
    let owner = a_process_owner();
    block_on(
        session.persist_attention_with_owner(
            AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a takeover holding the lease is a state"),
            &owner,
            NOW,
        ),
    )
    .expect("a human takeover with its owner persists");
    assert!(session.verify_takeover_owner(Some(&owner)).is_ok());
}

#[test]
fn a_session_with_no_takeover_owner_has_nothing_to_reconcile() {
    let mut session = a_session();
    assert!(!block_on(session.reconcile_takeover_owner(&UnavailableProcesses, NOW)).expect("reconciles"));
}

#[test]
fn a_takeover_owner_the_host_no_longer_shows_running_is_cleared_on_reconciliation() {
    let mut session = a_session();
    let owner = a_process_owner();
    block_on(
        session.persist_attention_with_owner(
            AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a takeover holding the lease is a state"),
            &owner,
            NOW,
        ),
    )
    .expect("a human takeover with its owner persists");

    let different_run =
        ProcessInstanceToken::from_str(&format!("linux:{}:1", "1".repeat(32))).expect("a well-formed process token");
    let processes = Capturing(Ok(different_run));
    assert!(block_on(session.reconcile_takeover_owner(&processes, NOW)).expect("reconciles"));
    assert_eq!(AttentionState::idle(), session.record.attention);
    assert_eq!(None, session.record.takeover_owner_pid);
    assert_eq!(None, session.record.takeover_owner_process_token);
}

#[test]
fn revoking_an_active_session_bumps_the_generation_and_clears_attention() {
    let mut session = a_session();
    let owner = a_process_owner();
    block_on(
        session.persist_attention_with_owner(
            AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a takeover holding the lease is a state"),
            &owner,
            NOW,
        ),
    )
    .expect("a human takeover with its owner persists");
    let previous_generation = session.record.authority_generation;
    assert!(!session.record.authority_revoked);

    block_on(session.revoke(NOW)).expect("revokes");

    assert!(session.record.authority_revoked);
    assert_eq!(
        previous_generation.next().expect("nonzero"),
        session.record.authority_generation
    );
    assert_eq!(AttentionState::idle(), session.record.attention);
    assert_eq!(None, session.record.takeover_owner_pid);
    assert_eq!(None, session.record.takeover_owner_process_token);
}

#[test]
fn revoking_an_already_revoked_session_only_clears_attention() {
    let mut session = a_session();
    block_on(session.revoke(NOW)).expect("revokes");
    let generation_after_first_revoke = session.record.authority_generation;

    assert!(block_on(session.revoke(NOW)).is_ok());

    assert_eq!(generation_after_first_revoke, session.record.authority_generation);
}

#[test]
fn revoke_honours_an_injected_failure() {
    let options = Options {
        fail_at: Some(FailurePoint::Revoke),
        ..Options::default()
    };
    let mut session = a_session_with(options);
    assert!(matches!(
        block_on(session.revoke(NOW)),
        Err(StoreError::InjectedFailure(FailurePoint::Revoke))
    ));
}

#[test]
fn revoke_honours_an_injected_crash_after_the_authority_write() {
    let mut session = a_session();
    let previous_generation = session.record.authority_generation;
    session.options.fail_at = Some(FailurePoint::AfterAuthorityWrite);

    assert!(matches!(
        block_on(session.revoke(NOW)),
        Err(StoreError::InjectedCrash(FailurePoint::AfterAuthorityWrite))
    ));

    assert!(!session.record.authority_revoked);
    assert_eq!(previous_generation, session.record.authority_generation);
}

#[test]
fn revoke_runs_out_of_generations_to_hand_out() {
    let mut session = a_session();
    session.record.authority_generation = AuthorityGeneration::new(NonZeroU64::MAX);
    assert!(matches!(
        block_on(session.revoke(NOW)),
        Err(StoreError::AuthorityGenerationExhausted(_))
    ));
}

struct CatalogAlwaysAdmits;

#[async_trait::async_trait(?Send)]
impl OwnerCatalogVerifier for CatalogAlwaysAdmits {
    async fn verify_owner_catalog_claim(&self, _claim: &OwnerCatalogAuthorityClaim) -> Result<(), StoreError> {
        Ok(())
    }
}

struct CatalogAlwaysRefuses;

#[async_trait::async_trait(?Send)]
impl OwnerCatalogVerifier for CatalogAlwaysRefuses {
    async fn verify_owner_catalog_claim(&self, _claim: &OwnerCatalogAuthorityClaim) -> Result<(), StoreError> {
        Err(StoreError::ActorRoleMismatch)
    }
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

fn a_grant_with(controls: AllowedControls) -> AuthorityGrant {
    AuthorityGrant::new(
        a_grant().principal().clone(),
        ActorRole::Human,
        controls,
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a well-formed grant")
}

fn an_agent_grant() -> AuthorityGrant {
    AuthorityGrant::new(
        a_grant().principal().clone(),
        ActorRole::Agent,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a well-formed grant")
}

fn an_agent_claim() -> AuthorityClaim {
    let grant = an_agent_grant();
    AuthorityClaim {
        principal: grant.principal().clone(),
        actor: grant.actor(),
        generation: grant.generation(),
        proof: HolderProof::new([3u8; 32]).expect("nonzero"),
        process_owner: None,
    }
}

fn create_input_with(grant: AuthorityGrant, proof: HolderProof) -> CreateInput {
    CreateInput {
        persistence: StartPersistence::new(grant, proof),
        ..create_input()
    }
}

fn a_session_with_grant(grant: AuthorityGrant, proof: HolderProof) -> DurableSession {
    block_on(DurableSession::create(
        writable_capability(),
        create_input_with(grant, proof),
        Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts")
}

#[test]
fn resolving_a_matching_claim_grants_the_grants_controls() {
    let mut session = a_session();
    let authorization = block_on(session.resolve_claim(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
        .expect("a matching claim resolves");
    assert_eq!(ActorRole::Human, authorization.actor);
    assert_eq!(AllowedControls::full(), authorization.controls);
}

#[test]
fn resolving_a_claim_for_a_different_principal_is_refused() {
    let mut session = a_session();
    let mut claim = a_claim();
    claim.principal.profile_user = AuthorityText::new("someone-else").expect("well-formed text");
    assert!(matches!(
        block_on(session.resolve_claim(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::PrincipalMismatch)
    ));
}

#[test]
fn resolving_a_claim_from_the_wrong_actor_is_refused() {
    let mut session = a_session();
    let mut claim = a_claim();
    claim.actor = ActorRole::Agent;
    assert!(matches!(
        block_on(session.resolve_claim(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::ActorRoleMismatch)
    ));
}

#[test]
fn resolving_a_claim_at_a_stale_generation_is_refused() {
    let mut session = a_session();
    let mut claim = a_claim();
    claim.generation = claim.generation.next().expect("nonzero");
    assert!(matches!(
        block_on(session.resolve_claim(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::StaleAuthorityGeneration)
    ));
}

#[test]
fn resolving_a_claim_with_the_wrong_proof_is_refused() {
    let mut session = a_session();
    let mut claim = a_claim();
    claim.proof = HolderProof::new([9u8; 32]).expect("nonzero");
    assert!(matches!(
        block_on(session.resolve_claim(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::InvalidHolderProof)
    ));
}

#[test]
fn resolving_a_claim_against_a_revoked_authority_is_refused() {
    let mut session = a_session();
    block_on(session.revoke(NOW)).expect("revokes");
    assert!(matches!(
        block_on(session.resolve_claim(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::AuthorityRevoked)
    ));
}

#[test]
fn a_human_takeover_claim_over_an_agent_owned_session_is_checked_against_the_owner_catalog() {
    let mut session = a_session_with_grant(an_agent_grant(), HolderProof::new([3u8; 32]).expect("nonzero"));
    let claim = AuthorityClaim {
        actor: ActorRole::Human,
        ..an_agent_claim()
    };

    let authorization = block_on(session.resolve_claim(&claim, &CatalogAlwaysAdmits, &UnavailableProcesses, NOW))
        .expect("the owner catalog admits the takeover");
    assert_eq!(ActorRole::Human, authorization.actor);
    assert_eq!(AllowedControls::human_takeover(), authorization.controls);

    assert!(matches!(
        block_on(session.resolve_claim(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::ActorRoleMismatch)
    ));
}

#[test]
fn verify_claim_admits_a_well_formed_claim() {
    let mut session = a_session();
    assert!(
        block_on(session.verify_claim(
            &a_claim(),
            Action::Read,
            &CatalogAlwaysRefuses,
            &UnavailableProcesses,
            NOW
        ))
        .is_ok()
    );
}

#[test]
fn authorizing_an_action_the_controls_do_not_admit_is_refused() {
    let mut session = a_session_with_grant(a_grant_with(AllowedControls::READ), a_claim().proof);
    assert!(matches!(
        block_on(session.authorize(
            &a_claim(),
            Action::Write,
            &CatalogAlwaysRefuses,
            &UnavailableProcesses,
            NOW
        )),
        Err(StoreError::ControlDenied(Action::Write))
    ));
}

#[test]
fn authorizing_a_human_claim_while_a_different_owner_holds_the_lease_is_refused() {
    let mut session = a_session();
    block_on(
        session.persist_attention_with_owner(
            AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a takeover holding the lease is a state"),
            &a_process_owner(),
            NOW,
        ),
    )
    .expect("a human takeover with its owner persists");

    let mut claim = a_claim();
    claim.process_owner = Some(ProcessOwner::new(9, a_token().as_str()).expect("a well-formed process owner"));

    assert!(matches!(
        block_on(session.authorize(&claim, Action::Read, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::LeaseConflict)
    ));
}

#[test]
fn acquiring_the_write_lease_as_a_human_persists_a_takeover_with_its_owner() {
    let mut session = a_session();
    let owner = a_process_owner();
    let mut claim = a_claim();
    claim.process_owner = Some(owner.clone());

    let authorization =
        block_on(session.acquire_write_lease(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
            .expect("a human claim with an owner acquires the write lease");

    assert_eq!(ActorRole::Human, authorization.actor);
    assert_eq!(
        AttentionState::new(Attention::UserTakeover, WriteLease::Human).expect("a state"),
        session.record.attention
    );
    assert_eq!(Some(owner.pid().to_string()), session.record.takeover_owner_pid);
}

#[test]
fn acquiring_the_write_lease_as_a_human_without_a_process_owner_is_refused() {
    let mut session = a_session();
    assert!(matches!(
        block_on(session.acquire_write_lease(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::InvalidAuthorityClaim)
    ));
}

#[test]
fn acquiring_the_write_lease_while_somebody_else_already_holds_it_is_refused() {
    let mut session = a_session();
    block_on(
        session.persist_attention_with_owner(
            AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a takeover holding the lease is a state"),
            &a_process_owner(),
            NOW,
        ),
    )
    .expect("a human takeover with its owner persists");

    let mut claim = a_claim();
    claim.process_owner = Some(ProcessOwner::new(9, a_token().as_str()).expect("a well-formed process owner"));

    assert!(matches!(
        block_on(session.acquire_write_lease(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::LeaseConflict)
    ));
}

#[test]
fn acquiring_the_write_lease_as_the_matching_agent_needs_no_owner() {
    let mut session = a_session_with_grant(an_agent_grant(), HolderProof::new([3u8; 32]).expect("nonzero"));

    let authorization =
        block_on(session.acquire_write_lease(&an_agent_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
            .expect("the matching agent acquires the write lease");

    assert_eq!(ActorRole::Agent, authorization.actor);
    assert_eq!(WriteLease::Agent, session.record.attention.write_lease());
    assert_eq!(Attention::Background, session.record.attention.attention());
}

#[test]
fn cancelling_a_claim_clears_whatever_the_actor_holds() {
    let mut session = a_session();
    let owner = a_process_owner();
    let mut claim = a_claim();
    claim.process_owner = Some(owner);
    block_on(session.acquire_write_lease(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
        .expect("acquires the write lease");

    block_on(session.cancel_claim(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)).expect("cancels");

    assert_eq!(AttentionState::idle(), session.record.attention);
    assert_eq!(None, session.record.takeover_owner_pid);
}

#[test]
fn cancelling_a_claim_honours_an_injected_failure() {
    let options = Options {
        fail_at: Some(FailurePoint::Cancellation),
        ..Options::default()
    };
    let mut session = a_session_with(options);
    assert!(matches!(
        block_on(session.cancel_claim(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::InjectedFailure(FailurePoint::Cancellation))
    ));
}

#[test]
fn releasing_the_write_lease_after_holding_it_clears_it() {
    let mut session = a_session();
    let owner = a_process_owner();
    let mut claim = a_claim();
    claim.process_owner = Some(owner);
    block_on(session.acquire_write_lease(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
        .expect("acquires the write lease");

    let authorization =
        block_on(session.release_write_lease(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
            .expect("releases the write lease");

    assert_eq!(ActorRole::Human, authorization.actor);
    assert_eq!(WriteLease::None, session.record.attention.write_lease());
}

#[test]
fn authorizing_a_write_while_holding_the_lease_succeeds() {
    let mut session = a_session();
    let owner = a_process_owner();
    let mut claim = a_claim();
    claim.process_owner = Some(owner);
    block_on(session.acquire_write_lease(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
        .expect("acquires the write lease");

    assert!(block_on(session.authorize_write(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)).is_ok());
}

#[test]
fn authorizing_a_write_without_holding_the_lease_is_refused() {
    let mut session = a_session();
    assert!(matches!(
        block_on(session.authorize_write(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::LeaseConflict)
    ));
}

#[test]
fn beginning_a_wait_as_the_agent_marks_the_session_waiting() {
    let mut session = a_session_with_grant(an_agent_grant(), HolderProof::new([3u8; 32]).expect("nonzero"));

    block_on(session.begin_wait(&an_agent_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
        .expect("the agent begins waiting");

    assert_eq!(Attention::AgentWait, session.record.attention.attention());
}

#[test]
fn beginning_a_wait_as_a_human_does_not_change_attention() {
    let mut session = a_session();
    block_on(session.begin_wait(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
        .expect("a human may wait too");
    assert_eq!(AttentionState::idle(), session.record.attention);
}

#[test]
fn finishing_an_agent_wait_returns_the_session_to_the_background() {
    let mut session = a_session_with_grant(an_agent_grant(), HolderProof::new([3u8; 32]).expect("nonzero"));
    block_on(session.begin_wait(&an_agent_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
        .expect("the agent begins waiting");

    block_on(session.finish_wait(ActorRole::Agent, false, NOW)).expect("finishes waiting");

    assert_eq!(AttentionState::idle(), session.record.attention);
}

#[test]
fn finishing_a_wait_with_cancelled_also_cancels_what_the_actor_holds() {
    let mut session = a_session();
    let owner = a_process_owner();
    let mut claim = a_claim();
    claim.process_owner = Some(owner);
    block_on(session.acquire_write_lease(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
        .expect("acquires the write lease");

    block_on(session.finish_wait(ActorRole::Human, true, NOW)).expect("finishes waiting");

    assert_eq!(AttentionState::idle(), session.record.attention);
}

#[test]
fn revoking_via_a_claim_authorizes_then_revokes() {
    let mut session = a_session();
    block_on(session.revoke_claim(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW))
        .expect("revokes via the claim");
    assert!(session.record.authority_revoked);
}

#[test]
fn revoking_via_an_unauthorized_claim_is_refused_and_does_not_revoke() {
    let mut session = a_session();
    let mut claim = a_claim();
    claim.actor = ActorRole::Agent;
    assert!(matches!(
        block_on(session.revoke_claim(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW)),
        Err(StoreError::ActorRoleMismatch)
    ));
    assert!(!session.record.authority_revoked);
}

fn an_authority_revoked_event(session: &DurableSession) -> DurableEvent {
    DurableEvent {
        id: session.record.next_event_id,
        kind: HostEvent::AuthorityRevoked,
        lifecycle: session.record.lifecycle,
        cursor: session.record.output_cursor,
        created_at_ms: NOW.as_millis(),
    }
}

#[test]
fn committing_a_fresh_close_event_writes_it_and_advances_next_event_id() {
    let mut session = a_session();
    let event = an_authority_revoked_event(&session);

    block_on(session.commit_close_event(event)).expect("commits");

    assert_eq!(2, session.record.next_event_id);
    assert_eq!(Some(event), block_on(session.load_event(event.id)).expect("reads back"));
}

#[test]
fn committing_the_same_close_event_twice_is_idempotent() {
    let mut session = a_session();
    let event = an_authority_revoked_event(&session);
    block_on(session.commit_close_event(event)).expect("commits");
    let next_event_id_after_first = session.record.next_event_id;

    block_on(session.commit_close_event(event)).expect("commits again");

    assert_eq!(next_event_id_after_first, session.record.next_event_id);
}

#[test]
fn committing_a_close_event_that_conflicts_with_what_is_on_disk_is_refused() {
    let mut session = a_session();
    let event = an_authority_revoked_event(&session);
    block_on(session.commit_close_event(event)).expect("commits");
    let mut conflicting = event;
    conflicting.kind = HostEvent::Lifecycle;

    assert!(matches!(
        block_on(session.commit_close_event(conflicting)),
        Err(StoreError::InvalidCloseTransaction)
    ));
}

#[test]
fn committing_a_close_event_ahead_of_what_the_record_has_seen_is_refused() {
    let mut session = a_session();
    let mut event = an_authority_revoked_event(&session);
    event.id = session.record.next_event_id + 4;

    assert!(matches!(
        block_on(session.commit_close_event(event)),
        Err(StoreError::InvalidCloseTransaction)
    ));
}

#[test]
fn committing_a_close_event_at_the_last_possible_id_is_refused() {
    let mut session = a_session();
    let mut event = an_authority_revoked_event(&session);
    session.record.next_event_id = u64::MAX;
    event.id = u64::MAX;

    assert!(matches!(
        block_on(session.commit_close_event(event)),
        Err(StoreError::EventIdExhausted)
    ));
}

fn a_close_transaction(session: &DurableSession, authority_generation: AuthorityGeneration) -> CloseTransaction {
    CloseTransaction {
        schema_version: CLOSE_TRANSACTION_SCHEMA_VERSION,
        updated_at_ms: NOW.as_millis(),
        initiator_verifier: None,
        authority_generation,
        authority_event: an_authority_revoked_event(session),
        lifecycle_event: None,
    }
}

#[test]
fn reconciling_close_authority_bumps_the_generation_revokes_and_commits_the_event() {
    let mut session = a_session();
    let next_generation = session.record.authority_generation.next().expect("nonzero");
    let transaction = a_close_transaction(&session, next_generation);

    block_on(session.reconcile_close_authority(&transaction)).expect("reconciles");

    assert_eq!(next_generation, session.record.authority_generation);
    assert!(session.record.authority_revoked);
    assert_eq!(2, session.record.next_event_id);
}

#[test]
fn reconciling_close_authority_already_revoked_at_the_same_generation_still_commits_the_event() {
    let mut session = a_session();
    block_on(session.revoke(NOW)).expect("revokes");
    let generation = session.record.authority_generation;
    let transaction = a_close_transaction(&session, generation);

    assert!(block_on(session.reconcile_close_authority(&transaction)).is_ok());

    assert_eq!(generation, session.record.authority_generation);
    assert!(session.record.authority_revoked);
}

#[test]
fn reconciling_close_authority_refuses_a_transaction_the_authority_on_disk_has_moved_past() {
    let mut session = a_session();
    block_on(session.revoke(NOW)).expect("revokes");
    let stale_generation = AuthorityGeneration::first();
    let transaction = a_close_transaction(&session, stale_generation);

    assert!(matches!(
        block_on(session.reconcile_close_authority(&transaction)),
        Err(StoreError::InvalidCloseTransaction)
    ));
}

#[test]
fn reconciling_close_authority_refuses_a_transaction_the_record_has_already_moved_past() {
    let mut session = a_session();
    block_on(session.revoke(NOW)).expect("revokes");
    let on_disk_generation = session.record.authority_generation;
    let transaction = a_close_transaction(&session, on_disk_generation);
    session.record.authority_generation = on_disk_generation.next().expect("nonzero");

    assert!(matches!(
        block_on(session.reconcile_close_authority(&transaction)),
        Err(StoreError::InvalidCloseTransaction)
    ));
}

#[test]
fn reconciling_close_authority_honours_an_injected_crash_after_the_authority_write() {
    let mut session = a_session();
    let next_generation = session.record.authority_generation.next().expect("nonzero");
    let transaction = a_close_transaction(&session, next_generation);
    session.options.fail_at = Some(FailurePoint::AfterCloseAuthorityWrite);

    assert!(matches!(
        block_on(session.reconcile_close_authority(&transaction)),
        Err(StoreError::InjectedCrash(FailurePoint::AfterCloseAuthorityWrite))
    ));
}

#[test]
fn reconciling_close_authority_honours_an_injected_crash_after_the_record_write() {
    let mut session = a_session();
    let next_generation = session.record.authority_generation.next().expect("nonzero");
    let transaction = a_close_transaction(&session, next_generation);
    session.options.fail_at = Some(FailurePoint::AfterCloseRecordWrite);

    assert!(matches!(
        block_on(session.reconcile_close_authority(&transaction)),
        Err(StoreError::InjectedCrash(FailurePoint::AfterCloseRecordWrite))
    ));
}

#[test]
fn reconciling_close_authority_honours_an_injected_crash_after_the_authority_event() {
    let mut session = a_session();
    let next_generation = session.record.authority_generation.next().expect("nonzero");
    let transaction = a_close_transaction(&session, next_generation);
    session.options.fail_at = Some(FailurePoint::AfterCloseAuthorityEvent);

    assert!(matches!(
        block_on(session.reconcile_close_authority(&transaction)),
        Err(StoreError::InjectedCrash(FailurePoint::AfterCloseAuthorityEvent))
    ));
}

fn a_pending_close_transaction(session: &DurableSession) -> CloseTransaction {
    let next_generation = session.record.authority_generation.next().expect("nonzero");
    a_close_transaction(session, next_generation)
}

fn write_a_pending_close_transaction(session: &mut DurableSession) -> CloseTransaction {
    let transaction = a_pending_close_transaction(session);
    block_on(write_close_transaction(
        &mut session.state,
        &session.record.session_id,
        &transaction,
    ))
    .expect("a close transaction writes");
    transaction
}

#[test]
fn begin_close_starts_a_close_for_an_authorized_claim() {
    let mut session = a_session();

    let outcome = block_on(session.begin_close(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW));

    assert!(matches!(outcome, CloseCommitOutcome::Candidate(None)));
    assert!(session.record.authority_revoked);
}

#[test]
fn begin_close_is_indeterminate_when_the_close_transaction_on_disk_does_not_hang_together() {
    let mut session = a_session();
    let name = ManagedName::new(close_transaction_name(&session.record.session_id)).expect("a well-formed name");
    block_on(
        session
            .state
            .atomic_replace(ManagedChildKind::TerminalState, &name, b"not a close transaction"),
    )
    .expect("garbage bytes still write");

    let outcome = block_on(session.begin_close(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW));

    assert!(matches!(
        outcome,
        CloseCommitOutcome::Indeterminate(StoreError::LoadCloseTransaction(_))
    ));
}

#[test]
fn begin_close_rejoins_a_matching_transaction_already_in_flight() {
    let mut session = a_session();
    let mut transaction = a_pending_close_transaction(&session);
    transaction.initiator_verifier = Some(close_initiator_verifier(&a_claim()));
    block_on(write_close_transaction(
        &mut session.state,
        &session.record.session_id,
        &transaction,
    ))
    .expect("a close transaction writes");

    let outcome = block_on(session.begin_close(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW));

    assert!(matches!(outcome, CloseCommitOutcome::Candidate(None)));
    assert_eq!(transaction.authority_generation, session.record.authority_generation);
}

#[test]
fn begin_close_refuses_a_transaction_with_no_initiator_verifier() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);

    let outcome = block_on(session.begin_close(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW));

    assert!(matches!(
        outcome,
        CloseCommitOutcome::Previous(StoreError::AuthorityRevoked)
    ));
}

#[test]
fn begin_close_refuses_a_transaction_from_a_different_initiator() {
    let mut session = a_session();
    let mut transaction = a_pending_close_transaction(&session);
    transaction.initiator_verifier = Some(close_initiator_verifier(&an_agent_claim()));
    block_on(write_close_transaction(
        &mut session.state,
        &session.record.session_id,
        &transaction,
    ))
    .expect("a close transaction writes");

    let outcome = block_on(session.begin_close(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW));

    assert!(matches!(
        outcome,
        CloseCommitOutcome::Previous(StoreError::InvalidHolderProof)
    ));
}

#[test]
fn begin_close_refuses_a_session_already_closed_with_no_transaction_pending() {
    let mut session = a_session();
    session.record.lifecycle = Lifecycle::Closed;

    let outcome = block_on(session.begin_close(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW));

    assert!(matches!(
        outcome,
        CloseCommitOutcome::Previous(StoreError::AuthorityRevoked)
    ));
}

#[test]
fn begin_close_refuses_an_unauthorized_claim() {
    let claim = a_claim();
    let mut session = a_session_with_grant(a_grant_with(AllowedControls::READ), claim.proof);

    let outcome = block_on(session.begin_close(&claim, &CatalogAlwaysRefuses, &UnavailableProcesses, NOW));

    assert!(matches!(
        outcome,
        CloseCommitOutcome::Previous(StoreError::ControlDenied(Action::Close))
    ));
}

#[test]
fn begin_close_honours_an_injected_failure() {
    let options = Options {
        fail_at: Some(FailurePoint::Close),
        ..Options::default()
    };
    let mut session = a_session_with(options);

    let outcome = block_on(session.begin_close(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW));

    assert!(matches!(
        outcome,
        CloseCommitOutcome::Previous(StoreError::InjectedFailure(FailurePoint::Close))
    ));
}

#[test]
fn begin_close_runs_out_of_generations_to_hand_out() {
    let mut session = a_session();
    session.record.authority_generation = AuthorityGeneration::new(NonZeroU64::MAX);

    let outcome = block_on(session.begin_close(&a_claim(), &CatalogAlwaysRefuses, &UnavailableProcesses, NOW));

    assert!(matches!(
        outcome,
        CloseCommitOutcome::Previous(StoreError::AuthorityGenerationExhausted(_))
    ));
}

#[test]
fn reconciling_a_close_transaction_with_none_pending_is_a_no_op() {
    let mut session = a_session();

    let repaired = block_on(session.reconcile_close_transaction(NOW)).expect("no transaction");

    assert!(!repaired);
    assert_ne!(Lifecycle::Closed, session.record.lifecycle);
}

#[test]
fn reconciling_a_close_transaction_closes_the_session_and_leaves_it_on_disk() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);

    let repaired = block_on(session.reconcile_close_transaction(NOW)).expect("reconciles");

    assert!(repaired);
    assert_eq!(Lifecycle::Closed, session.record.lifecycle);
    assert!(session.record.authority_revoked);
    assert!(
        block_on(session.close_cleanup_pending()).expect("reads back"),
        "the transaction stays on disk for finish_close"
    );
}

#[test]
fn reconciling_a_close_transaction_is_idempotent() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);
    block_on(session.reconcile_close_transaction(NOW)).expect("reconciles once");
    let next_event_id_after_first = session.record.next_event_id;

    let repaired = block_on(session.reconcile_close_transaction(NOW)).expect("reconciles again");

    assert!(repaired);
    assert_eq!(next_event_id_after_first, session.record.next_event_id);
}

#[test]
fn reconciling_a_close_transaction_honours_an_injected_failure_before_recovery_runs_out_of_memory() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);
    session.options.fail_at = Some(FailurePoint::BeforeCloseRecoveryOom);

    assert!(matches!(
        block_on(session.reconcile_close_transaction(NOW)),
        Err(StoreError::InjectedFailure(FailurePoint::BeforeCloseRecoveryOom))
    ));
}

#[test]
fn reconciling_a_close_transaction_honours_an_injected_failure_before_recovery_runs_out_of_capability() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);
    session.options.fail_at = Some(FailurePoint::BeforeCloseRecoveryCapability);

    assert!(matches!(
        block_on(session.reconcile_close_transaction(NOW)),
        Err(StoreError::InjectedFailure(FailurePoint::BeforeCloseRecoveryCapability))
    ));
}

#[test]
fn reconciling_a_close_transaction_honours_an_injected_crash_after_the_lifecycle_record() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);
    session.options.fail_at = Some(FailurePoint::AfterCloseLifecycleRecord);

    assert!(matches!(
        block_on(session.reconcile_close_transaction(NOW)),
        Err(StoreError::InjectedCrash(FailurePoint::AfterCloseLifecycleRecord))
    ));
    assert_eq!(
        Lifecycle::Closed,
        session.record.lifecycle,
        "the record already took the close transition before this crash fires"
    );
}

#[test]
fn reconciling_a_close_transaction_honours_an_injected_crash_after_the_lifecycle_event() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);
    session.options.fail_at = Some(FailurePoint::AfterCloseLifecycleEvent);

    assert!(matches!(
        block_on(session.reconcile_close_transaction(NOW)),
        Err(StoreError::InjectedCrash(FailurePoint::AfterCloseLifecycleEvent))
    ));
    assert_eq!(Lifecycle::Closed, session.record.lifecycle);
}

#[test]
fn finishing_a_close_deletes_the_transaction_and_releases_completed_handles() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);

    block_on(session.finish_close(NOW)).expect("finishes");

    assert_eq!(Lifecycle::Closed, session.record.lifecycle);
    assert!(!block_on(session.close_cleanup_pending()).expect("reads back"));
}

#[test]
fn finishing_a_close_honours_an_injected_crash_after_cleanup() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);
    session.options.fail_at = Some(FailurePoint::AfterCloseCleanup);

    assert!(matches!(
        block_on(session.finish_close(NOW)),
        Err(StoreError::InjectedCrash(FailurePoint::AfterCloseCleanup))
    ));
}

#[test]
fn finishing_a_close_with_no_transaction_and_a_session_never_closed_is_refused() {
    let mut session = a_session();

    assert!(matches!(
        block_on(session.finish_close(NOW)),
        Err(StoreError::CloseIntentNotFound)
    ));
}

#[test]
fn finishing_a_close_already_reconciled_and_left_on_disk_just_cleans_up() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);
    block_on(session.reconcile_close_transaction(NOW)).expect("reconciles, leaves it on disk");

    block_on(session.finish_close(NOW)).expect("cleans up what is left");

    assert!(!block_on(session.close_cleanup_pending()).expect("reads back"));
}

#[test]
fn finishing_a_close_already_closed_with_no_transaction_left_just_releases_handles() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);
    block_on(session.reconcile_close_transaction(NOW)).expect("reconciles, leaves it on disk");
    block_on(delete_close_transaction(&mut session.state, &session.record.session_id))
        .expect("clears the leftover transaction out from under finish_close");

    block_on(session.finish_close(NOW)).expect("nothing left to reconcile");

    assert_eq!(Lifecycle::Closed, session.record.lifecycle);
}

#[test]
fn isolating_an_invalid_close_transaction_writes_a_fresh_one_and_closes_the_session() {
    let mut session = a_session();
    let starting_generation = session.record.authority_generation;

    block_on(session.isolate_invalid_close_transaction(NOW)).expect("isolates and reconciles");

    assert_eq!(Lifecycle::Closed, session.record.lifecycle);
    assert!(session.record.authority_revoked);
    assert!(session.record.authority_generation > starting_generation);
}

#[test]
fn isolating_an_invalid_close_transaction_replaces_one_reconciliation_would_have_refused() {
    let mut session = a_session();
    block_on(session.revoke(NOW)).expect("revokes, bumping the generation once");
    let stale = a_close_transaction(&session, AuthorityGeneration::first());
    block_on(write_close_transaction(
        &mut session.state,
        &session.record.session_id,
        &stale,
    ))
    .expect("a close transaction writes");
    assert!(matches!(
        block_on(session.reconcile_close_transaction(NOW)),
        Err(StoreError::InvalidCloseTransaction)
    ));

    block_on(session.isolate_invalid_close_transaction(NOW)).expect("isolates and reconciles");

    assert_eq!(Lifecycle::Closed, session.record.lifecycle);
    let fresh = block_on(load_close_transaction(&mut session.state, &session.record.session_id))
        .expect("reads back")
        .expect("reconcile_close_transaction_with_cleanup(false) leaves it on disk");
    assert!(fresh.authority_generation > stale.authority_generation);
}

#[test]
fn close_cleanup_is_not_pending_with_no_transaction_on_disk() {
    let mut session = a_session();

    assert!(!block_on(session.close_cleanup_pending()).expect("reads back"));
}

#[test]
fn close_cleanup_is_pending_once_a_transaction_is_written() {
    let mut session = a_session();
    write_a_pending_close_transaction(&mut session);

    assert!(block_on(session.close_cleanup_pending()).expect("reads back"));
}

#[test]
fn checkpoint_load_classification_names_each_contract_fault() {
    assert_eq!(
        Some(ScreenUnavailableReason::Missing),
        checkpoint_load_unavailable_reason(&StoreError::MissingCheckpoint)
    );
    assert_eq!(
        Some(ScreenUnavailableReason::UnsupportedSchema),
        checkpoint_load_unavailable_reason(&StoreError::DecodeCheckpoint(
            DecodeCheckpointError::UnsupportedSchema { found: 2 }
        ))
    );
    assert_eq!(
        Some(ScreenUnavailableReason::Corrupt),
        checkpoint_load_unavailable_reason(&StoreError::DecodeCheckpoint(DecodeCheckpointError::ChecksumMismatch))
    );
    assert_eq!(
        Some(ScreenUnavailableReason::Corrupt),
        checkpoint_load_unavailable_reason(&StoreError::DecodeCheckpoint(DecodeCheckpointError::TooLarge(
            CheckpointTooLargeError { length: 1 }
        )))
    );
    assert_eq!(
        Some(ScreenUnavailableReason::Corrupt),
        checkpoint_load_unavailable_reason(&StoreError::DecodeCheckpoint(DecodeCheckpointError::Invalid))
    );
    assert_eq!(
        Some(ScreenUnavailableReason::Corrupt),
        checkpoint_load_unavailable_reason(&StoreError::InvalidCheckpoint)
    );
}

#[test]
fn checkpoint_load_classification_passes_transient_faults_through() {
    assert_eq!(None, checkpoint_load_unavailable_reason(&StoreError::InvalidLifecycle));
    assert_eq!(
        None,
        checkpoint_load_unavailable_reason(&StoreError::Store(ChildStoreError::LockBusy))
    );
}

#[test]
fn recovery_authority_classification_isolates_only_definitive_evidence() {
    for fault in [
        StoreError::LoadAuthority(LoadAuthorityError::NotFound),
        StoreError::LoadAuthority(LoadAuthorityError::Invalid(InvalidAuthorityRecordError)),
        StoreError::Authority(InvalidAuthorityRecordError),
        StoreError::ReadProof(ReadProofError::NotFound),
        StoreError::ReadProof(ReadProofError::Invalid),
        StoreError::InvalidHolderProof,
        StoreError::AuthorityRevoked,
        StoreError::Store(ChildStoreError::PathUnsafe),
        StoreError::LoadAuthority(LoadAuthorityError::Store(ChildStoreError::PathUnsafe)),
        StoreError::ReadProof(ReadProofError::Store(ChildStoreError::PathUnsafe)),
    ] {
        assert!(
            is_definitive_recovery_authority_error(&fault),
            "{fault:?} should be definitive"
        );
    }
}

#[test]
fn recovery_authority_classification_lets_transient_faults_through() {
    for fault in [
        StoreError::Store(ChildStoreError::LockBusy),
        StoreError::Store(ChildStoreError::PermissionsUnsupported),
        StoreError::LoadAuthority(LoadAuthorityError::Store(ChildStoreError::LockBusy)),
        StoreError::InvalidLifecycle,
        StoreError::LeaseConflict,
    ] {
        assert!(
            !is_definitive_recovery_authority_error(&fault),
            "{fault:?} should not be definitive"
        );
    }
}

#[test]
fn reconciling_the_checkpoint_with_none_saved_is_a_no_op() {
    let mut session = a_session();
    let before = session.record.clone();

    block_on(session.reconcile_checkpoint(NOW)).expect("reconciles");

    assert_eq!(before, session.record);
}

#[test]
fn reconciling_the_checkpoint_leaves_a_contiguous_one_alone() {
    let mut session = a_session();
    append(&mut session, b"hello");
    store_checkpoint(&mut session, b"screen");
    let before = session.record.screen_recovery;

    block_on(session.reconcile_checkpoint(NOW)).expect("reconciles");

    assert_eq!(before, session.record.screen_recovery);
}

#[test]
fn reconciling_the_checkpoint_marks_it_unavailable_once_a_gap_opens_in_front_of_it() {
    let mut session = a_session_with(small_segments());
    append(&mut session, b"ab");
    store_checkpoint(&mut session, b"screen");
    append(&mut session, b"cd");
    append(&mut session, b"efgh");
    assert_eq!(2, session.record.journal_files.len());
    let retained = session.record.journal_files[1];
    session.record.journal_files = vec![retained];
    session.record.available_from = cursor(1, 4);
    session.record.raw_gap = Some(RawGap::new(cursor(1, 0), cursor(1, 4)).expect("a well-formed gap"));
    session.record.journal_payload_bytes = 4;

    block_on(session.reconcile_checkpoint(NOW)).expect("reconciles");

    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::RawGap),
        session.record.screen_recovery
    );
}

#[test]
fn reconciling_the_checkpoint_marks_it_unavailable_once_its_file_goes_missing() {
    let mut session = a_session();
    append(&mut session, b"hello");
    store_checkpoint(&mut session, b"screen");
    let name =
        ManagedName::new(checkpoint_name(&id("r-session"), session.record.checkpoint_generation)).expect("well-formed");
    block_on(session.state.delete(ManagedChildKind::TerminalState, &name)).expect("deletes");

    block_on(session.reconcile_checkpoint(NOW)).expect("reconciles");

    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
        session.record.screen_recovery
    );
}

fn a_grant_at(generation: AuthorityGeneration) -> AuthorityGrant {
    AuthorityGrant::new(
        a_grant().principal().clone(),
        ActorRole::Human,
        AllowedControls::full(),
        generation,
        Vec::new(),
    )
    .expect("a well-formed grant")
}

#[test]
fn reconciling_authority_that_already_matches_is_a_no_op() {
    let mut session = a_session();
    let before = session.record.clone();

    let repaired = block_on(session.reconcile_authority()).expect("reconciles");

    assert!(!repaired);
    assert_eq!(before, session.record);
}

#[test]
fn reconciling_authority_refuses_a_record_ahead_of_a_stale_disk_generation() {
    let mut session = a_session();
    session.record.authority_generation = session
        .record
        .authority_generation
        .next()
        .expect("a generation follows the first");

    assert!(matches!(
        block_on(session.reconcile_authority()),
        Err(StoreError::Authority(InvalidAuthorityRecordError))
    ));
}

#[test]
fn reconciling_authority_refuses_a_record_that_claims_a_revocation_the_disk_does_not_show() {
    let mut session = a_session();
    session.record.authority_revoked = true;

    assert!(matches!(
        block_on(session.reconcile_authority()),
        Err(StoreError::Authority(InvalidAuthorityRecordError))
    ));
}

#[test]
fn reconciling_authority_carries_forward_a_generation_the_disk_moved_to() {
    let mut session = a_session();
    let proof = HolderProof::new([7u8; 32]).expect("nonzero");
    let next_generation = AuthorityGeneration::first()
        .next()
        .expect("a generation follows the first");
    block_on(authority_store::write_authority(
        &mut session.state,
        &id("r-session"),
        &a_grant_at(next_generation),
        &proof,
        false,
    ))
    .expect("rewrites");

    let repaired = block_on(session.reconcile_authority()).expect("reconciles");

    assert!(repaired);
    assert_eq!(next_generation, session.record.authority_generation);
    assert!(!session.record.authority_revoked);
}

#[test]
fn reconciling_authority_clears_a_takeover_a_revoke_left_standing() {
    let mut session = a_session();
    let owner = a_process_owner();
    block_on(
        session.persist_attention_with_owner(
            AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a takeover holding the lease is a state"),
            &owner,
            NOW,
        ),
    )
    .expect("a human takeover with its owner persists");
    block_on(session.revoke(NOW)).expect("revokes");
    session.record.attention = AttentionState::new(Attention::UserTakeover, WriteLease::Human)
        .expect("a takeover holding the lease is a state");
    session.record.takeover_owner_pid = Some(owner.pid().to_string());
    session.record.takeover_owner_process_token = Some(owner.token().to_string());

    let repaired = block_on(session.reconcile_authority()).expect("reconciles");

    assert!(repaired);
    assert_eq!(AttentionState::idle(), session.record.attention);
    assert_eq!(None, session.record.takeover_owner_pid);
    assert_eq!(None, session.record.takeover_owner_process_token);
}

#[test]
fn reconciling_authority_rolls_back_the_record_when_the_save_is_injected_to_fail() {
    let options = Options {
        fail_at: Some(FailurePoint::ReconcileAuthority),
        ..Options::default()
    };
    let mut session = a_session_with(options);
    let before = session.record.clone();
    let proof = HolderProof::new([7u8; 32]).expect("nonzero");
    let next_generation = AuthorityGeneration::first()
        .next()
        .expect("a generation follows the first");
    block_on(authority_store::write_authority(
        &mut session.state,
        &id("r-session"),
        &a_grant_at(next_generation),
        &proof,
        false,
    ))
    .expect("rewrites");

    assert!(matches!(
        block_on(session.reconcile_authority()),
        Err(StoreError::InjectedFailure(FailurePoint::ReconcileAuthority))
    ));
    assert_eq!(before, session.record);
}

#[test]
fn reconciling_unreferenced_artifacts_with_nothing_stray_changes_nothing() {
    let mut session = a_session();

    assert!(!block_on(session.reconcile_unreferenced_artifacts()).expect("reconciles"));
}

#[test]
fn reconciling_unreferenced_artifacts_removes_a_journal_file_the_record_no_longer_lists() {
    let mut session = a_session();
    append(&mut session, b"hello");
    let stray = ManagedName::new(journal_name(&id("r-session"), 99)).expect("well-formed");
    block_on(
        session
            .state
            .atomic_replace(ManagedChildKind::TerminalState, &stray, b"stray"),
    )
    .expect("writes");

    let repaired = block_on(session.reconcile_unreferenced_artifacts()).expect("reconciles");

    assert!(repaired);
    assert!(
        block_on(
            session
                .state
                .open_file_read_only(ManagedChildKind::TerminalState, &stray)
        )
        .is_err()
    );
    assert!(file_exists(&mut session, &journal_name(&id("r-session"), 1)));
}

#[test]
fn reconciling_unreferenced_artifacts_removes_a_checkpoint_the_record_moved_past() {
    let mut session = a_session();
    store_checkpoint(&mut session, b"screen");
    let current_generation = session.record.checkpoint_generation;
    let stray = ManagedName::new(checkpoint_name(&id("r-session"), current_generation + 1)).expect("well-formed");
    block_on(
        session
            .state
            .atomic_replace(ManagedChildKind::TerminalState, &stray, b"stray"),
    )
    .expect("writes");

    let repaired = block_on(session.reconcile_unreferenced_artifacts()).expect("reconciles");

    assert!(repaired);
    assert!(
        block_on(
            session
                .state
                .open_file_read_only(ManagedChildKind::TerminalState, &stray)
        )
        .is_err()
    );
    assert!(file_exists(
        &mut session,
        &checkpoint_name(&id("r-session"), current_generation)
    ));
}

#[test]
fn reconciling_events_with_nothing_stray_or_missing_changes_nothing() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");

    let repaired = block_on(session.reconcile_events()).expect("reconciles");

    assert!(!repaired);
    assert_eq!(0, session.record.event_gap_through);
}

#[test]
fn reconciling_events_removes_an_event_file_past_what_the_record_still_covers() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    let stray = ManagedName::new(event_name(&id("r-session"), 10)).expect("well-formed");
    block_on(
        session
            .state
            .atomic_replace(ManagedChildKind::TerminalState, &stray, b"{}"),
    )
    .expect("writes");

    let repaired = block_on(session.reconcile_events()).expect("reconciles");

    assert!(repaired);
    assert!(
        block_on(
            session
                .state
                .open_file_read_only(ManagedChildKind::TerminalState, &stray)
        )
        .is_err()
    );
}

#[test]
fn reconciling_events_opens_a_gap_over_an_event_that_will_not_load() {
    let mut session = a_session();
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    block_on(session.append_event(HostEvent::Output, NOW)).expect("writes");
    let missing = ManagedName::new(event_name(&id("r-session"), 2)).expect("well-formed");
    block_on(session.state.delete(ManagedChildKind::TerminalState, &missing)).expect("deletes");

    let repaired = block_on(session.reconcile_events()).expect("reconciles");

    assert!(repaired);
    assert_eq!(2, session.record.event_gap_through);
}

#[test]
fn reconciling_events_refuses_once_the_cleanup_target_runs_out_of_generations() {
    let mut session = a_session();
    session.record.acknowledged_event_id = u64::MAX;
    session.record.event_cleanup_through = u64::MAX;

    assert!(matches!(
        block_on(session.reconcile_events()),
        Err(StoreError::EventIdExhausted)
    ));
}

#[test]
fn reconciling_journals_with_every_file_intact_changes_nothing() {
    let mut session = a_session_with(small_segments());
    append(&mut session, b"ab");
    append(&mut session, b"cd");
    append(&mut session, b"efgh");

    let repaired = block_on(session.reconcile_journals()).expect("reconciles");

    assert!(!repaired);
    assert_eq!(2, session.record.journal_files.len());
}

#[test]
fn reconciling_journals_discards_a_corrupted_leading_file_and_opens_a_gap_over_it() {
    let mut session = a_session_with(small_segments());
    append(&mut session, b"ab");
    store_checkpoint(&mut session, b"screen");
    append(&mut session, b"cd");
    append(&mut session, b"efgh");
    assert_eq!(2, session.record.journal_files.len());
    let checkpoint_generation = session.record.checkpoint_generation;

    let corrupted = ManagedName::new(journal_name(&id("r-session"), 1)).expect("well-formed");
    block_on(
        session
            .state
            .atomic_replace(ManagedChildKind::TerminalState, &corrupted, b"XX"),
    )
    .expect("writes");

    let repaired = block_on(session.reconcile_journals()).expect("reconciles");

    assert!(repaired);
    assert_eq!(1, session.record.journal_files.len());
    assert_eq!(cursor(1, 4), session.record.available_from);
    assert_eq!(
        Some(RawGap::new(cursor(1, 0), cursor(1, 4)).expect("a well-formed gap")),
        session.record.raw_gap
    );
    assert_eq!(0, session.record.journal_cleanup_through);
    assert_eq!(
        ScreenRecovery::Unavailable(ScreenUnavailableReason::RawGap),
        session.record.screen_recovery
    );
    assert_eq!(None, session.record.checkpoint_cleanup_generation);
    assert_eq!(0, session.record.checkpoint_generation);
    assert!(!file_exists(
        &mut session,
        &checkpoint_name(&id("r-session"), checkpoint_generation)
    ));
}

#[test]
fn reconciling_journals_still_repairs_a_file_that_grew_past_its_declared_length() {
    let mut session = a_session();
    append(&mut session, b"hello");
    let name = ManagedName::new(journal_name(&id("r-session"), 1)).expect("well-formed");
    let mut padded = block_on(async {
        let file = session
            .state
            .open_file_read_only(ManagedChildKind::TerminalState, &name)
            .await
            .expect("opens");
        file.read_to_end(64).await.expect("reads")
    });
    padded.extend_from_slice(b"garbage");
    block_on(
        session
            .state
            .atomic_replace(ManagedChildKind::TerminalState, &name, &padded),
    )
    .expect("writes");

    let repaired = block_on(session.reconcile_journals()).expect("reconciles");

    assert!(repaired);
    assert_eq!(1, session.record.journal_files.len());
    assert_eq!(None, session.record.raw_gap);
    let bytes = block_on(async {
        let file = session
            .state
            .open_file_read_only(ManagedChildKind::TerminalState, &name)
            .await
            .expect("opens");
        file.read_to_end(64).await.expect("reads")
    });
    assert_eq!(b"hello".to_vec(), bytes);
}
