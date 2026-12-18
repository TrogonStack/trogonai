use std::sync::atomic::{AtomicUsize, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::{ConversationLanguage, EffortName, ReasoningEffort};
use trogonai_harness_types::time::UnixMillis;

use crate::durable_state::DurableSessionPreferences;
use crate::event_log::{Envelope, Event, PreferencesChanged, SessionStarted, encode_frame};
use crate::layout::WorkspaceRoot;
use crate::log_markers::{AuthorityKind, AuthoritySource, PublicationKind};
use crate::projection::{Checkpoint, encode_checkpoint, encode_manifest, event_file_stat_fingerprint};

use super::*;

fn session() -> SessionId {
    SessionId::new("s1").expect("a static session id")
}

fn directory() -> Arc<MemoryPrivateDir> {
    let dir = MemoryPrivateDir::new();
    dir.put_file(SESSION_LOCK_FILE, Vec::new(), Mode::PRIVATE_FILE);
    dir
}

fn held(dir: &Arc<MemoryPrivateDir>) -> WritableSessionDir {
    let store = PrivateStore::new(dir.clone());
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let lock = block_on(store.lock(
        &session_lock_name(),
        Duration::from_millis(LOCK_DEADLINE_MS),
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .expect("nobody else holds a fresh directory");
    WritableSessionDir::new(store, session(), Some(lock))
}

fn unpark(writable: &mut WritableSessionDir) -> Result<(), SessionLockError> {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    block_on(writable.unpark(&clock, &timer, &CancelToken::new()))
}

#[test]
fn a_run_that_holds_the_session_is_not_parked() {
    let writable = held(&directory());

    assert!(!writable.is_parked());
    assert_eq!(writable.session_id().as_str(), "s1");
}

#[test]
fn writer_leases_survive_moves_but_not_park_unpark_or_drop() {
    let dir = directory();
    let writable = held(&dir);
    let first = writable.writer_lease().unwrap();
    let mut moved = writable;
    assert_eq!(first.with_writer(|| 17), Some(17));
    moved.park();
    assert!(first.with_writer(|| ()).is_none());
    unpark(&mut moved).unwrap();
    let second = moved.writer_lease().unwrap();
    assert!(!first.same_generation(&second));
    assert!(first.with_writer(|| ()).is_none());
    assert_eq!(second.with_writer(|| 23), Some(23));
    drop(moved);
    assert!(second.with_writer(|| ()).is_none());
    let _next = held(&dir);
}

#[test]
fn parking_revokes_waiters_and_keeps_the_lock_until_admitted_io_finishes() {
    let dir = directory();
    let mut writable = held(&dir);
    let lease = writable.writer_lease().unwrap();
    let generation = lease.generation.upgrade().unwrap();
    let (entered, entering) = std::sync::mpsc::sync_channel(1);
    let (release, releasing) = std::sync::mpsc::sync_channel(1);
    let (parked, parking) = std::sync::mpsc::sync_channel(1);
    std::thread::scope(|scope| {
        let lease_ref = &lease;
        let operation = scope.spawn(move || {
            lease_ref.with_writer(|| {
                entered.send(()).unwrap();
                releasing.recv().unwrap();
            })
        });
        entering.recv_timeout(Duration::from_secs(5)).unwrap();
        let parking_owner = scope.spawn(move || {
            writable.park();
            parked.send(()).unwrap();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !generation.revoked.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "parking never revoked the generation"
            );
            std::thread::yield_now();
        }
        assert!(
            lease
                .with_writer(|| panic!("a revoked operation must not run"))
                .is_none()
        );
        assert!(matches!(parking.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        release.send(()).unwrap();
        assert_eq!(operation.join().unwrap(), Some(()));
        parking_owner.join().unwrap();
        parking.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    assert!(lease.with_writer(|| ()).is_none());
    let _next = held(&dir);
}

#[test]
fn parking_lets_the_next_run_have_the_session() {
    let dir = directory();
    let mut writable = held(&dir);

    writable.park();

    assert!(writable.is_parked());
    let other = held(&dir);
    assert!(!other.is_parked(), "the lock was really let go of");
}

#[test]
fn unparking_takes_the_session_back() {
    let mut writable = held(&directory());
    writable.park();

    unpark(&mut writable).expect("nobody took it in the meantime");

    assert!(!writable.is_parked());
}

#[test]
fn unparking_a_session_that_was_never_parked_changes_nothing() {
    let mut writable = held(&directory());

    unpark(&mut writable).expect("already held");

    assert!(!writable.is_parked());
}

#[test]
fn a_session_somebody_else_took_while_parked_is_busy() {
    let dir = directory();
    let mut writable = held(&dir);
    writable.park();
    dir.hold_lock(SESSION_LOCK_FILE);

    let refused = unpark(&mut writable).expect_err("somebody else has it");

    assert_eq!(refused, SessionLockError::Busy);
    assert_eq!(refused.name(), "SessionBusy");
    assert!(writable.is_parked(), "a refusal leaves the run parked");
}

#[test]
fn a_host_with_no_locks_at_all_is_told_apart_from_a_busy_one() {
    assert_eq!(
        SessionLockError::from(LockError::Unsupported).name(),
        "SessionLockUnsupported"
    );
    assert_eq!(
        SessionLockError::from(LockError::Cancelled).name(),
        "SessionLockCancelled"
    );
    assert_eq!(
        SessionLockError::from(LockError::Unavailable(DurableError::PathUnsafe)).name(),
        "PathUnsafe"
    );
}

/// Something watching that refuses one named point and counts the rest.
struct StopsAt {
    point: Boundary,
    reached: AtomicUsize,
    locks: AtomicUsize,
}

impl StopsAt {
    fn new(point: Boundary) -> Self {
        Self {
            point,
            reached: AtomicUsize::new(0),
            locks: AtomicUsize::new(0),
        }
    }
}

impl CrashPoints for StopsAt {
    fn at(&self, point: Boundary) -> Result<(), InterruptedError> {
        self.reached.fetch_add(1, Ordering::Relaxed);
        if point == self.point {
            return Err(InterruptedError(point));
        }
        Ok(())
    }

    fn locking(&self, _kind: LockKind) {
        self.locks.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn a_run_with_nobody_watching_passes_every_point() {
    let watching = NoCrashPoints;

    assert!(watching.at(Boundary::AfterEventSync).is_ok());
    watching.locking(LockKind::Commit);
}

#[test]
fn a_watcher_stops_the_run_only_at_the_point_it_named() {
    let watching = StopsAt::new(Boundary::AfterWatermarkRename);

    watching
        .at(Boundary::AfterEventSync)
        .expect("a point it does not care about");
    let stopped = watching
        .at(Boundary::AfterWatermarkRename)
        .expect_err("the point it named");

    assert_eq!(stopped, InterruptedError(Boundary::AfterWatermarkRename));
    assert_eq!(stopped.to_string(), "the run was stopped at after_watermark_rename");
    assert_eq!(watching.reached.load(Ordering::Relaxed), 2);
}

#[test]
fn a_watcher_is_told_which_lock_is_about_to_be_waited_for() {
    let watching = StopsAt::new(Boundary::AfterEventAppend);

    watching.locking(LockKind::Session);
    watching.locking(LockKind::Commit);

    assert_eq!(watching.locks.load(Ordering::Relaxed), 2);
    assert_eq!(LockKind::Session.label(), "session");
    assert_eq!(LockKind::Commit.label(), "commit");
}

#[test]
fn the_settings_a_run_writes_under_are_the_references_own() {
    let options = Options::default();

    assert_eq!(options.session_lock_deadline, Duration::from_millis(LOCK_DEADLINE_MS));
    assert_eq!(options.commit_lock_deadline, Duration::from_millis(LOCK_DEADLINE_MS));
    assert_eq!(options.checkpoint_interval, 32);
    assert_eq!(options.compaction_frame_threshold, 4096);
    assert_eq!(options.compaction_byte_threshold, 128 * 1024 * 1024);
    assert!(options.resolve_authority_intent);
    assert!(options.crash_points.at(Boundary::LatestBarrierCompleted).is_ok());
}

#[test]
fn every_point_is_spelled_the_way_the_contract_spells_it() {
    let every = [
        Boundary::AfterEventAppend,
        Boundary::AfterEventSync,
        Boundary::AfterCommitIntentSync,
        Boundary::AfterWatermarkRename,
        Boundary::AfterTargetNamespaceSync,
        Boundary::AfterCommitIntentRemove,
        Boundary::AfterAuthorityIntentSync,
        Boundary::AfterAuthorityMarkerRename,
        Boundary::AfterAuthorityNamespaceSync,
        Boundary::AfterAuthorityIntentRemove,
        Boundary::AfterCompactionTempSync,
        Boundary::AfterCompactionWatermarkSync,
        Boundary::AfterCompactionIntentSync,
        Boundary::AfterCompactionLogRename,
        Boundary::AfterCompactionNamespaceSync,
        Boundary::AfterCompactionLiveConfirmation,
        Boundary::AfterCompactionIntentRemove,
        Boundary::BeforeRecoveryProposedValidation,
        Boundary::BeforeRecoveryPriorValidation,
        Boundary::BeforeRecoveryLatestPublication,
        Boundary::LatestBarrierContended,
        Boundary::LatestBarrierCompleted,
        Boundary::BeforeStagedSessionPublish,
        Boundary::BeforeStagedSessionLock,
    ];

    let mut seen = std::collections::BTreeSet::new();
    for point in every {
        assert!(point.label().is_ascii() && !point.label().is_empty(), "{point}");
        assert!(seen.insert(point.label()), "two points share a name: {point}");
    }
    assert_eq!(seen.len(), 24);
}

fn named(seed: u8) -> EventIdentifier {
    let mut bytes = [0u8; EventIdentifier::BYTES];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = seed.wrapping_add(u8::try_from(index).expect("a small index"));
    }
    EventIdentifier::from_bytes(bytes)
}

fn at(number: u64) -> NonZeroU64 {
    NonZeroU64::new(number).expect("a number a log counts with")
}

fn position(seq: u64, bytes: u64) -> CommitPosition {
    CommitPosition {
        log_generation: named(0x11),
        through_seq: at(seq),
        through_event_id: named(0x51),
        through_event_log_bytes: at(bytes),
    }
}

fn authority_marker(session: &str) -> AuthorityMarker {
    AuthorityMarker {
        session_id: SessionId::new(session).expect("a session name"),
        authority_id: named(0x01),
        source: AuthoritySource::NativeCreate,
    }
}

fn publication_intent() -> PublicationIntent {
    PublicationIntent {
        session_id: session(),
        operation_id: named(0x21),
        kind: PublicationKind::WatermarkAdvance,
        prior: position(1, 64),
        proposed: position(2, 128),
    }
}

fn authority_intent() -> AuthorityIntent {
    AuthorityIntent {
        session_id: session(),
        operation_id: named(0x31),
        kind: AuthorityKind::SessionCreate,
        authority_id: named(0x41),
        prior: None,
        proposed: position(2, 128),
    }
}

fn manifest() -> Manifest {
    Manifest {
        id: session(),
        authority_id: named(0x01),
        log_generation: named(0x11),
        created_at: UnixMillis::new(100),
        updated_at: UnixMillis::new(200),
        origin_workspace_root: WorkspaceRoot::new("/w").expect("an absolute root"),
        workspace_root: WorkspaceRoot::new("/w").expect("an absolute root"),
        conversation_language: ConversationLanguage::new("en").expect("a language"),
        history_len: 4,
        total_input_tokens: 10,
        total_output_tokens: 20,
        last_event_seq: at(9),
        event_log_bytes: at(4096),
        event_log_stat_fingerprint: ContentHash::from_bytes([0x55; 32]),
        generation_base_seq: at(1),
        generation_base_bytes: at(512),
        checkpoint: None,
        preferences: DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort level")),
            fast_mode: true,
        },
    }
}

fn wrote(dir: &Arc<MemoryPrivateDir>, name: &str, bytes: impl Into<Vec<u8>>) {
    dir.put_file(name, bytes, Mode::PRIVATE_FILE);
}

#[test]
fn a_marker_nobody_wrote_is_missing_rather_than_empty() {
    let dir = MemoryPrivateDir::new();

    assert_eq!(
        block_on(load_authority(dir.as_ref(), &session())),
        Err(MarkerError::NotFound)
    );
}

#[test]
fn the_authority_a_directory_holds_is_the_one_that_was_written() {
    let dir = MemoryPrivateDir::new();
    let marker = authority_marker("s1");
    wrote(&dir, AUTHORITY_FILE, marker.encode().expect("a marker that fits"));

    assert_eq!(block_on(load_authority(dir.as_ref(), &session())), Ok(marker));
}

#[test]
fn an_authority_naming_another_session_is_not_this_directorys() {
    let dir = MemoryPrivateDir::new();
    wrote(
        &dir,
        AUTHORITY_FILE,
        authority_marker("s2").encode().expect("a marker that fits"),
    );

    assert_eq!(
        block_on(load_authority(dir.as_ref(), &session())),
        Err(MarkerError::InvalidFormat)
    );
}

#[test]
fn a_marker_longer_than_one_may_be_is_not_one_trogonai_wrote() {
    let dir = MemoryPrivateDir::new();
    wrote(&dir, AUTHORITY_FILE, vec![b' '; AUTHORITY_MAX_BYTES + 1]);

    assert_eq!(
        block_on(load_authority(dir.as_ref(), &session())),
        Err(MarkerError::InvalidFormat)
    );
}

#[test]
fn a_marker_that_is_a_link_somewhere_is_not_followed() {
    let dir = MemoryPrivateDir::new();
    dir.put_symlink(AUTHORITY_FILE);

    assert_eq!(
        block_on(load_authority(dir.as_ref(), &session())),
        Err(MarkerError::PathUnsafe)
    );
}

#[test]
fn a_marker_something_else_also_names_is_not_the_only_way_in() {
    let dir = MemoryPrivateDir::new();
    dir.put_linked_file(
        AUTHORITY_FILE,
        authority_marker("s1").encode().expect("a marker that fits"),
        Mode::PRIVATE_FILE,
        2,
    );

    assert_eq!(
        block_on(load_authority(dir.as_ref(), &session())),
        Err(MarkerError::PathUnsafe)
    );
}

#[test]
fn what_the_directory_says_the_session_looks_like_survives_the_round_trip() {
    let dir = MemoryPrivateDir::new();
    let held = manifest();
    wrote(
        &dir,
        MANIFEST_FILE,
        encode_manifest(&held).expect("a manifest that fits"),
    );

    assert_eq!(block_on(load_manifest(dir.as_ref())), Ok(held));
}

#[test]
fn a_manifest_that_is_not_text_at_all_is_not_one_trogonai_wrote() {
    let dir = MemoryPrivateDir::new();
    wrote(&dir, MANIFEST_FILE, vec![0xff, 0xfe]);

    assert_eq!(block_on(load_manifest(dir.as_ref())), Err(MarkerError::InvalidFormat));
}

#[test]
fn nothing_written_down_is_nothing_being_there() {
    let dir = MemoryPrivateDir::new();

    assert_eq!(block_on(entry_exists(dir.as_ref(), PUBLICATION_INTENT_FILE)), Ok(false));
}

#[test]
fn a_directory_beside_the_log_is_something_being_there() {
    let dir = MemoryPrivateDir::new();
    dir.put_dir("events", Mode::PRIVATE_DIR);

    assert_eq!(block_on(entry_exists(dir.as_ref(), "events")), Ok(true));
}

#[test]
fn a_name_that_leads_somewhere_else_is_something_being_there_and_refused() {
    let dir = MemoryPrivateDir::new();
    dir.put_symlink(PUBLICATION_INTENT_FILE);

    assert_eq!(
        block_on(entry_exists(dir.as_ref(), PUBLICATION_INTENT_FILE)),
        Err(MarkerError::PathUnsafe)
    );
}

#[test]
fn a_name_that_is_not_a_leaf_never_reaches_the_host() {
    let dir = MemoryPrivateDir::new();

    assert_eq!(
        block_on(entry_exists(dir.as_ref(), "../elsewhere")),
        Err(MarkerError::PathUnsafe)
    );
}

#[test]
fn an_intent_that_was_never_written_lets_the_run_go_on() {
    let dir = MemoryPrivateDir::new();

    assert_eq!(
        block_on(require_intent_absent(dir.as_ref(), AUTHORITY_INTENT_FILE)),
        Ok(())
    );
    assert_eq!(
        block_on(require_intent_absent(dir.as_ref(), PUBLICATION_INTENT_FILE)),
        Ok(())
    );
}

#[test]
fn a_half_taken_authority_stops_the_run_at_its_own_boundary() {
    let dir = MemoryPrivateDir::new();
    wrote(
        &dir,
        AUTHORITY_INTENT_FILE,
        authority_intent().encode().expect("an intent that fits"),
    );

    assert_eq!(
        block_on(require_intent_absent(dir.as_ref(), AUTHORITY_INTENT_FILE)),
        Err(MarkerError::AuthorityBoundaryUnavailable)
    );
}

#[test]
fn a_half_published_commit_stops_the_run_at_a_different_one() {
    let dir = MemoryPrivateDir::new();
    wrote(
        &dir,
        PUBLICATION_INTENT_FILE,
        publication_intent().encode().expect("an intent that fits"),
    );

    assert_eq!(
        block_on(require_intent_absent(dir.as_ref(), PUBLICATION_INTENT_FILE)),
        Err(MarkerError::CommitBoundaryUnavailable)
    );
}

#[test]
fn an_intent_nobody_can_read_is_a_bad_format_rather_than_a_boundary() {
    let dir = MemoryPrivateDir::new();
    wrote(&dir, PUBLICATION_INTENT_FILE, "{");

    assert_eq!(
        block_on(require_intent_absent(dir.as_ref(), PUBLICATION_INTENT_FILE)),
        Err(MarkerError::InvalidFormat)
    );
}

#[test]
fn the_intents_are_read_back_as_the_records_they_were_written_as() {
    let dir = MemoryPrivateDir::new();
    let authority = authority_intent();
    let publication = publication_intent();
    wrote(
        &dir,
        AUTHORITY_INTENT_FILE,
        authority.encode().expect("an intent that fits"),
    );
    wrote(
        &dir,
        PUBLICATION_INTENT_FILE,
        publication.encode().expect("an intent that fits"),
    );

    assert_eq!(block_on(load_authority_intent(dir.as_ref())), Ok(authority));
    assert_eq!(block_on(load_publication_intent(dir.as_ref())), Ok(publication));
}

#[test]
fn every_refusal_is_spelled_the_way_the_contract_spells_it() {
    assert_eq!(MarkerError::NotFound.name(), "FileNotFound");
    assert_eq!(MarkerError::InvalidFormat.name(), "InvalidSessionFormat");
    assert_eq!(MarkerError::PathUnsafe.name(), "SessionPathUnsafe");
    assert_eq!(
        MarkerError::AuthorityBoundaryUnavailable.name(),
        "SessionAuthorityBoundaryUnavailable"
    );
    assert_eq!(
        MarkerError::CommitBoundaryUnavailable.name(),
        "SessionCommitBoundaryUnavailable"
    );
    assert_eq!(
        MarkerError::Host(HostFailureError::NotFound).name(),
        HostFailureError::NotFound.name()
    );
}

fn started(name: &str) -> Event {
    Event::SessionStarted(SessionStarted {
        id: SessionId::new(name).expect("a session name"),
        created_at: UnixMillis::new(10),
        origin_workspace_root: WorkspaceRoot::new("/w").expect("an absolute root"),
        workspace_root: WorkspaceRoot::new("/w").expect("an absolute root"),
        conversation_language: ConversationLanguage::new("en").expect("a language"),
        preferences: DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        },
        subagent_child: false,
    })
}

fn frame(generation: EventIdentifier, seq: u64, id: EventIdentifier, event: Event) -> String {
    encode_frame(&Envelope {
        log_generation: generation,
        seq: at(seq),
        event_id: id,
        timestamp: UnixMillis::new(10),
        event,
    })
    .expect("a frame this wrote")
}

const GENERATION: u8 = 0x70;

/// A directory holding a two-frame log, and both boundaries that log ends.
fn logged() -> (Arc<MemoryPrivateDir>, CommitPosition, CommitPosition) {
    let dir = MemoryPrivateDir::new();
    let generation = named(GENERATION);
    let first = frame(generation, 1, named(0x71), started("s1"));
    let second = frame(
        generation,
        2,
        named(0x72),
        Event::PreferencesChanged(PreferencesChanged {
            fast_mode: Some(true),
            ..PreferencesChanged::default()
        }),
    );
    let after_first = at(first.len() as u64);
    let after_second = at((first.len() + second.len()) as u64);
    wrote(&dir, EVENTS_FILE, first + &second);
    (
        dir,
        CommitPosition {
            log_generation: generation,
            through_seq: at(1),
            through_event_id: named(0x71),
            through_event_log_bytes: after_first,
        },
        CommitPosition {
            log_generation: generation,
            through_seq: at(2),
            through_event_id: named(0x72),
            through_event_log_bytes: after_second,
        },
    )
}

fn mark(dir: &Arc<MemoryPrivateDir>, position: CommitPosition) {
    let watermark = DecodedWatermark {
        session_id: session(),
        position,
    };
    wrote(
        dir,
        &watermark_name(position.log_generation),
        watermark.encode().expect("a watermark that fits"),
    );
}

#[test]
fn the_run_a_log_is_on_is_the_one_its_first_frame_names() {
    let (dir, _, position) = logged();

    assert_eq!(block_on(live_generation(dir.as_ref())), Ok(position.log_generation));
}

#[test]
fn a_directory_with_no_log_has_no_run_to_name() {
    let dir = MemoryPrivateDir::new();

    assert_eq!(block_on(live_generation(dir.as_ref())), Err(MarkerError::NotFound));
}

#[test]
fn a_log_that_never_ends_its_first_frame_is_not_one_trogonai_wrote() {
    let dir = MemoryPrivateDir::new();
    wrote(&dir, EVENTS_FILE, "{\"seq\":1}");

    assert_eq!(block_on(live_generation(dir.as_ref())), Err(MarkerError::InvalidFormat));
}

#[test]
fn a_watermark_the_log_agrees_with_is_where_the_log_stands() {
    let (dir, _, position) = logged();
    mark(&dir, position);

    assert_eq!(block_on(load_current_position(dir.as_ref(), &session())), Ok(position));
    assert_eq!(
        block_on(inspect_commit_watermark(dir.as_ref(), &session())),
        Ok(CommitWatermarkInspection::believed(position))
    );
}

#[test]
fn what_the_watermark_says_can_be_read_without_asking_the_log() {
    let (dir, _, position) = logged();
    let claimed = CommitPosition {
        through_seq: at(9),
        ..position
    };
    mark(&dir, claimed);

    assert_eq!(
        block_on(load_current_position_reference(dir.as_ref(), &session())),
        Ok(claimed)
    );
    assert_eq!(
        block_on(load_current_position(dir.as_ref(), &session())),
        Err(MarkerError::InvalidFormat)
    );
}

#[test]
fn a_run_with_no_watermark_at_all_has_nothing_to_believe() {
    let (dir, ..) = logged();

    assert_eq!(
        block_on(inspect_commit_watermark(dir.as_ref(), &session())),
        Ok(CommitWatermarkInspection::nothing_to_believe(
            CommitWatermarkStatus::Missing
        ))
    );
}

#[test]
fn a_watermark_that_is_not_one_is_a_finding_rather_than_a_refusal() {
    let (dir, _, position) = logged();
    wrote(&dir, &watermark_name(position.log_generation), "{");

    assert_eq!(
        block_on(inspect_commit_watermark(dir.as_ref(), &session())),
        Ok(CommitWatermarkInspection::nothing_to_believe(
            CommitWatermarkStatus::Invalid
        ))
    );
}

#[test]
fn a_watermark_belonging_to_somebody_else_is_told_apart_from_a_broken_one() {
    let (dir, _, position) = logged();
    let watermark = DecodedWatermark {
        session_id: SessionId::new("s2").expect("a session name"),
        position,
    };
    wrote(
        &dir,
        &watermark_name(position.log_generation),
        watermark.encode().expect("a watermark that fits"),
    );

    assert_eq!(
        block_on(inspect_commit_watermark(dir.as_ref(), &session())),
        Ok(CommitWatermarkInspection::nothing_to_believe(
            CommitWatermarkStatus::Mismatched
        ))
    );
}

#[test]
fn a_watermark_the_log_does_not_end_where_it_says_is_mismatched() {
    let (dir, _, position) = logged();
    mark(
        &dir,
        CommitPosition {
            through_event_id: named(0x7f),
            ..position
        },
    );

    assert_eq!(
        block_on(inspect_commit_watermark(dir.as_ref(), &session())),
        Ok(CommitWatermarkInspection::nothing_to_believe(
            CommitWatermarkStatus::Mismatched
        ))
    );
}

#[test]
fn a_watermark_nobody_can_reach_without_leaving_the_directory_is_refused() {
    let (dir, _, position) = logged();
    dir.put_symlink(&watermark_name(position.log_generation));

    assert_eq!(
        block_on(inspect_commit_watermark(dir.as_ref(), &session())),
        Err(MarkerError::PathUnsafe)
    );
}

#[test]
fn a_position_all_three_agree_with_is_the_boundary_the_log_ends() {
    let (dir, _, position) = logged();
    mark(&dir, position);

    assert_eq!(
        block_on(validate_commit_position(dir.as_ref(), &session(), position)),
        Ok(position.boundary())
    );
    assert_eq!(
        block_on(validate_live_position(dir.as_ref(), &session(), position)),
        Ok(position.boundary())
    );
}

#[test]
fn a_position_from_another_run_of_the_log_is_not_this_ones() {
    let (dir, _, position) = logged();
    mark(&dir, position);
    let elsewhere = CommitPosition {
        log_generation: named(0x7e),
        ..position
    };

    assert_eq!(
        block_on(validate_commit_position(dir.as_ref(), &session(), elsewhere)),
        Err(MarkerError::InvalidFormat)
    );
    assert_eq!(
        block_on(validate_live_position(dir.as_ref(), &session(), elsewhere)),
        Err(MarkerError::InvalidFormat)
    );
}

#[test]
fn a_position_the_watermark_does_not_name_is_refused_even_when_the_log_ends_there() {
    let (dir, earlier, position) = logged();
    mark(&dir, position);

    assert_eq!(
        block_on(validate_live_position(dir.as_ref(), &session(), earlier)),
        Err(MarkerError::InvalidFormat)
    );
    assert_eq!(
        block_on(validate_commit_position(dir.as_ref(), &session(), earlier)),
        Err(MarkerError::InvalidFormat)
    );
}

const AUTHORITY: u8 = 0x80;

/// Everything a directory holds when its run stopped mid-commit: the log,
/// the authority that wrote it, and the manifest describing where it got to.
/// No watermark, which is what makes it a directory worth recovering.
struct Recoverable {
    dir: Arc<MemoryPrivateDir>,
    writable: WritableSessionDir,
    state: DurableSessionState,
    position: CommitPosition,
}

fn recoverable() -> Recoverable {
    let dir = directory();
    let generation = named(GENERATION);
    let first = frame(generation, 1, named(0x71), started("s1"));
    let second = frame(
        generation,
        2,
        named(0x72),
        Event::PreferencesChanged(PreferencesChanged {
            fast_mode: Some(true),
            ..PreferencesChanged::default()
        }),
    );
    let text = first + &second;
    let bytes = at(text.len() as u64);
    wrote(&dir, EVENTS_FILE, text.clone());
    wrote(
        &dir,
        AUTHORITY_FILE,
        AuthorityMarker {
            session_id: session(),
            authority_id: named(AUTHORITY),
            source: AuthoritySource::NativeCreate,
        }
        .encode()
        .expect("a marker that fits"),
    );

    let state = replay_exact_position(&text, generation, at(2), bytes)
        .expect("a log this test just wrote")
        .state;
    let stat = block_on(async {
        let file = open_marker_file(dir.as_ref(), EVENTS_FILE)
            .await
            .expect("a log this test just wrote");
        event_stat(file.as_ref(), bytes.get())
            .await
            .expect("a log this test just wrote")
    });
    let manifest = Manifest {
        id: session(),
        authority_id: named(AUTHORITY),
        log_generation: generation,
        created_at: state.created_at,
        updated_at: state.updated_at,
        origin_workspace_root: state.origin_workspace_root.clone(),
        workspace_root: state.workspace_root.clone(),
        conversation_language: state.conversation_language.clone(),
        history_len: state.history.len() as u64,
        total_input_tokens: state.total_input_tokens,
        total_output_tokens: state.total_output_tokens,
        last_event_seq: at(2),
        event_log_bytes: bytes,
        event_log_stat_fingerprint: event_file_stat_fingerprint(&stat, bytes.get())
            .expect("a log this test just wrote"),
        generation_base_seq: at(1),
        generation_base_bytes: at(1),
        checkpoint: None,
        preferences: state.preferences.clone(),
    };
    wrote(
        &dir,
        MANIFEST_FILE,
        encode_manifest(&manifest).expect("a manifest that fits"),
    );

    let writable = held(&dir);
    Recoverable {
        dir,
        writable,
        state,
        position: CommitPosition {
            log_generation: generation,
            through_seq: at(2),
            through_event_id: named(0x72),
            through_event_log_bytes: bytes,
        },
    }
}

fn recover(writable: &WritableSessionDir) -> Result<DurableSessionState, BoundaryRecoveryError> {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    block_on(recover_manifest_boundary(
        writable,
        &Options::default(),
        &clock,
        &timer,
        &CancelToken::new(),
    ))
}

#[test]
fn the_boundary_the_manifest_names_is_the_session_that_comes_back() {
    let held = recoverable();

    assert_eq!(recover(&held.writable), Ok(held.state));
}

#[test]
fn a_directory_whose_watermark_still_stands_needs_no_recovering() {
    let held = recoverable();
    mark(&held.dir, held.position);

    assert_eq!(recover(&held.writable), Err(BoundaryRecoveryError::RecoveryNotNeeded));
}

#[test]
fn a_run_that_parked_the_session_may_not_repair_it() {
    let mut held = recoverable();
    held.writable.park();

    assert_eq!(recover(&held.writable), Err(BoundaryRecoveryError::SessionBusy));
}

#[test]
fn a_half_taken_authority_stops_the_repair_before_it_starts() {
    let held = recoverable();
    wrote(
        &held.dir,
        AUTHORITY_INTENT_FILE,
        authority_intent().encode().expect("an intent that fits"),
    );

    assert_eq!(
        recover(&held.writable),
        Err(BoundaryRecoveryError::Marker(MarkerError::AuthorityBoundaryUnavailable))
    );
}

#[test]
fn a_half_published_commit_stops_the_repair_once_the_boundary_is_held() {
    let held = recoverable();
    wrote(
        &held.dir,
        PUBLICATION_INTENT_FILE,
        publication_intent().encode().expect("an intent that fits"),
    );

    assert_eq!(
        recover(&held.writable),
        Err(BoundaryRecoveryError::Marker(MarkerError::CommitBoundaryUnavailable))
    );
}

#[test]
fn a_manifest_written_by_another_run_is_not_this_directorys() {
    let held = recoverable();
    wrote(
        &held.dir,
        AUTHORITY_FILE,
        AuthorityMarker {
            session_id: session(),
            authority_id: named(0x8f),
            source: AuthoritySource::NativeCreate,
        }
        .encode()
        .expect("a marker that fits"),
    );

    assert_eq!(
        recover(&held.writable),
        Err(BoundaryRecoveryError::Marker(MarkerError::InvalidFormat))
    );
}

#[test]
fn a_log_that_has_moved_on_since_the_manifest_is_not_one_it_describes() {
    let held = recoverable();
    let grown = format!(
        "{}{}",
        String::from_utf8(held.dir.read(EVENTS_FILE).expect("a log this test wrote")).expect("text this test wrote"),
        frame(
            named(GENERATION),
            3,
            named(0x73),
            Event::PreferencesChanged(PreferencesChanged {
                fast_mode: Some(false),
                ..PreferencesChanged::default()
            }),
        )
    );
    wrote(&held.dir, EVENTS_FILE, grown);

    assert_eq!(
        recover(&held.writable),
        Err(BoundaryRecoveryError::Marker(MarkerError::InvalidFormat))
    );
}

#[test]
fn a_repair_that_cannot_hold_the_boundary_says_so() {
    let held = recoverable();
    wrote(&held.dir, COMMIT_LOCK_FILE, Vec::new());
    held.dir.hold_lock(COMMIT_LOCK_FILE);

    assert_eq!(
        recover(&held.writable),
        Err(BoundaryRecoveryError::CommitBoundaryUnavailable)
    );
}

#[test]
fn every_repair_refusal_is_spelled_the_way_the_contract_spells_it() {
    assert_eq!(BoundaryRecoveryError::SessionBusy.name(), "SessionBusy");
    assert_eq!(
        BoundaryRecoveryError::CommitBoundaryUnavailable.name(),
        "SessionCommitBoundaryUnavailable"
    );
    assert_eq!(
        BoundaryRecoveryError::CommitLockCancelled.name(),
        "SessionCommitLockCancelled"
    );
    assert_eq!(
        BoundaryRecoveryError::RecoveryNotNeeded.name(),
        "SessionRecoveryNotNeeded"
    );
    assert_eq!(
        BoundaryRecoveryError::Marker(MarkerError::InvalidFormat).name(),
        "InvalidSessionFormat"
    );
}

fn recording() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    (Tracer::disabled().with_sink(sink.clone()), sink)
}

/// A directory whose log has two frames, whose manifest describes the second,
/// and whose checkpoint was taken through the first.
struct Opened {
    dir: Arc<MemoryPrivateDir>,
    state: DurableSessionState,
    position: CommitPosition,
    checkpoint_bytes: u64,
}

/// What a test wrote beside the log.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Beside {
    Nothing,
    Manifest,
    Checkpointed,
    MissingCheckpoint,
}

fn opened(beside: Beside) -> Opened {
    let dir = directory();
    let generation = named(GENERATION);
    let first = frame(generation, 1, named(0x71), started("s1"));
    let second = frame(
        generation,
        2,
        named(0x72),
        Event::PreferencesChanged(PreferencesChanged {
            fast_mode: Some(true),
            ..PreferencesChanged::default()
        }),
    );
    let text = first.clone() + &second;
    let bytes = at(text.len() as u64);
    let through_first = at(first.len() as u64);
    wrote(&dir, EVENTS_FILE, text.clone());

    let checkpoint = Checkpoint {
        session_id: session(),
        log_generation: generation,
        through_seq: at(1),
        through_event_id: named(0x71),
        through_event_log_bytes: through_first,
        state: replay_exact_position(&first, generation, at(1), through_first)
            .expect("a log this test just wrote")
            .state,
    };
    let encoded = encode_checkpoint(&checkpoint).expect("a checkpoint that fits");
    let vouched = matches!(beside, Beside::Checkpointed | Beside::MissingCheckpoint);
    if beside == Beside::Checkpointed {
        wrote(&dir, CHECKPOINT_FILE, encoded.clone());
    }

    let state = replay_exact_position(&text, generation, at(2), bytes)
        .expect("a log this test just wrote")
        .state;
    let stat = block_on(async {
        let file = open_marker_file(dir.as_ref(), EVENTS_FILE)
            .await
            .expect("a log this test just wrote");
        event_stat(file.as_ref(), bytes.get())
            .await
            .expect("a log this test just wrote")
    });
    let manifest = Manifest {
        id: session(),
        authority_id: named(AUTHORITY),
        log_generation: generation,
        created_at: state.created_at,
        updated_at: state.updated_at,
        origin_workspace_root: state.origin_workspace_root.clone(),
        workspace_root: state.workspace_root.clone(),
        conversation_language: state.conversation_language.clone(),
        history_len: state.history.len() as u64,
        total_input_tokens: state.total_input_tokens,
        total_output_tokens: state.total_output_tokens,
        last_event_seq: at(2),
        event_log_bytes: bytes,
        event_log_stat_fingerprint: event_file_stat_fingerprint(&stat, bytes.get())
            .expect("a log this test just wrote"),
        generation_base_seq: at(1),
        generation_base_bytes: at(1),
        checkpoint: vouched.then(|| ManifestCheckpoint {
            seq: at(1),
            digest: ContentHash::of(encoded.as_bytes()),
        }),
        preferences: state.preferences.clone(),
    };
    if beside != Beside::Nothing {
        wrote(
            &dir,
            MANIFEST_FILE,
            encode_manifest(&manifest).expect("a manifest that fits"),
        );
    }

    Opened {
        dir,
        state,
        position: CommitPosition {
            log_generation: generation,
            through_seq: at(2),
            through_event_id: named(0x72),
            through_event_log_bytes: bytes,
        },
        checkpoint_bytes: through_first.get(),
    }
}

fn open(held: &Opened, tracer: &Tracer) -> Result<OpenState, MarkerError> {
    block_on(load_open_state(
        held.dir.as_ref(),
        &session(),
        named(AUTHORITY),
        held.position,
        tracer,
    ))
}

#[test]
fn a_checkpoint_the_manifest_still_vouches_for_is_where_the_session_comes_from() {
    let held = opened(Beside::Checkpointed);

    let state = open(&held, &Tracer::disabled()).expect("a directory this test just wrote");

    assert_eq!(state.state, held.state);
    assert_eq!(state.source, ReplaySource::Checkpoint);
    assert_eq!(state.projection_status, ProjectionStatus::Current);
    assert_eq!(
        state.tail_bytes,
        held.position.through_event_log_bytes.get() - held.checkpoint_bytes
    );
    assert_eq!(state.checkpoint.map(|checkpoint| checkpoint.seq), Some(at(1)));
}

#[test]
fn a_manifest_with_no_checkpoint_still_says_where_the_run_of_the_log_begins() {
    let held = opened(Beside::Manifest);

    let state = open(&held, &Tracer::disabled()).expect("a directory this test just wrote");

    assert_eq!(state.state, held.state);
    assert_eq!(state.source, ReplaySource::EventLog);
    assert_eq!(state.projection_status, ProjectionStatus::Current);
    assert_eq!(state.checkpoint, None);
    assert_eq!(state.generation_base_seq, at(1));
    assert_eq!(state.generation_base_bytes, at(1));
    assert_eq!(state.tail_bytes, held.position.through_event_log_bytes.get());
}

#[test]
fn a_directory_with_nothing_written_beside_the_log_replays_the_whole_thing() {
    let held = opened(Beside::Nothing);
    let (tracer, sink) = recording();

    let state = open(&held, &tracer).expect("a log this test just wrote");

    assert_eq!(state.state, held.state);
    assert_eq!(state.source, ReplaySource::EventLog);
    assert_eq!(state.projection_status, ProjectionStatus::Stale);
    assert_eq!(state.checkpoint, None);
    assert_eq!(state.generation_base_seq, held.position.through_seq);
    assert_eq!(state.generation_base_bytes, held.position.through_event_log_bytes);
    assert!(sink.lines().iter().any(|line| line.contains("reason=FileNotFound")));
}

#[test]
fn a_manifest_about_another_boundary_of_the_same_log_is_not_believed() {
    let held = opened(Beside::Checkpointed);
    let position = CommitPosition {
        through_seq: at(1),
        through_event_id: named(0x71),
        through_event_log_bytes: at(held.checkpoint_bytes),
        ..held.position
    };
    let held = Opened { position, ..held };
    let (tracer, sink) = recording();

    let state = open(&held, &tracer).expect("a log this test just wrote");

    assert_eq!(state.source, ReplaySource::EventLog);
    assert_eq!(state.projection_status, ProjectionStatus::Stale);
    assert_eq!(state.checkpoint, None);
    assert!(sink.lines().iter().any(|line| line.contains("reason=StaleManifest")));
}

#[test]
fn a_log_that_has_grown_past_the_manifest_leaves_the_checkpoint_unbelieved() {
    let held = opened(Beside::Checkpointed);
    let grown = format!(
        "{}{}",
        String::from_utf8(held.dir.read(EVENTS_FILE).expect("a log this test wrote")).expect("text this test wrote"),
        frame(
            named(GENERATION),
            3,
            named(0x73),
            Event::PreferencesChanged(PreferencesChanged {
                fast_mode: Some(false),
                ..PreferencesChanged::default()
            }),
        )
    );
    wrote(&held.dir, EVENTS_FILE, grown);
    let (tracer, sink) = recording();

    let state = open(&held, &tracer).expect("a log this test just wrote");

    assert_eq!(state.state, held.state);
    assert_eq!(state.source, ReplaySource::EventLog);
    assert_eq!(state.projection_status, ProjectionStatus::Stale);
    assert_eq!(state.checkpoint, None);
    assert!(
        sink.lines()
            .iter()
            .any(|line| line.contains("reason=StaleEventFileFingerprint"))
    );
}

#[test]
fn a_checkpoint_the_manifest_does_not_vouch_for_sends_the_run_back_to_the_log() {
    let held = opened(Beside::Checkpointed);
    let corrupted = String::from_utf8(held.dir.read(CHECKPOINT_FILE).expect("a checkpoint this test wrote"))
        .expect("text this test wrote")
        .replace("\"schema_version\":1", "\"schema_version\":1 ");
    wrote(&held.dir, CHECKPOINT_FILE, corrupted);
    let (tracer, sink) = recording();

    let state = open(&held, &tracer).expect("a log this test just wrote");

    assert_eq!(state.state, held.state);
    assert_eq!(state.source, ReplaySource::EventLog);
    assert_eq!(state.projection_status, ProjectionStatus::Stale);
    assert_eq!(state.checkpoint, None);
    assert!(
        sink.lines()
            .iter()
            .any(|line| line.contains("reason=CheckpointHashMismatch"))
    );
}

#[test]
fn a_checkpoint_the_manifest_vouches_for_that_is_not_there_is_a_reason_to_read_the_log() {
    let held = opened(Beside::MissingCheckpoint);
    let (tracer, sink) = recording();

    let state = open(&held, &tracer).expect("a log this test just wrote");

    assert_eq!(state.state, held.state);
    assert_eq!(state.source, ReplaySource::EventLog);
    assert_eq!(state.projection_status, ProjectionStatus::Stale);
    assert!(sink.lines().iter().any(|line| line.contains("reason=FileNotFound")));
}

#[test]
fn a_log_that_does_not_reach_the_boundary_is_the_one_refusal_opening_still_makes() {
    let held = opened(Beside::Checkpointed);
    wrote(&held.dir, EVENTS_FILE, "{}\n");

    assert_eq!(open(&held, &Tracer::disabled()), Err(MarkerError::InvalidFormat));
}

#[test]
fn where_a_session_came_back_from_is_spelled_the_way_the_contract_spells_it() {
    assert_eq!(ReplaySource::Checkpoint.label(), "checkpoint");
    assert_eq!(ReplaySource::EventLog.label(), "event_log");
}

/// A directory whose log stands at a watermark, under an authority.
struct Started {
    dir: Arc<MemoryPrivateDir>,
    writable: WritableSessionDir,
    position: CommitPosition,
}

fn admitted(with_authority: bool) -> Started {
    let (dir, _, live) = logged();
    mark(&dir, live);
    if with_authority {
        wrote(
            &dir,
            AUTHORITY_FILE,
            AuthorityMarker {
                session_id: session(),
                authority_id: named(AUTHORITY),
                source: AuthoritySource::NativeCreate,
            }
            .encode()
            .expect("a marker that fits"),
        );
    }
    let writable = held(&dir);
    Started {
        dir,
        writable,
        position: live,
    }
}

fn intent_for(position: CommitPosition) -> AuthorityIntent {
    AuthorityIntent {
        session_id: session(),
        operation_id: named(0x31),
        kind: AuthorityKind::SessionCreate,
        authority_id: named(AUTHORITY),
        prior: None,
        proposed: position,
    }
}

fn intended(started: &Started, intent: &AuthorityIntent) {
    wrote(
        &started.dir,
        AUTHORITY_INTENT_FILE,
        intent.encode().expect("an intent that fits"),
    );
}

fn settle(started: &Started, options: &Options) -> Result<AuthorityMarker, AuthorityResolutionError> {
    block_on(resolve_authority_intent(&started.writable, options))
}

fn litter(started: &Started) -> bool {
    started.dir.names().iter().any(|name| name == AUTHORITY_INTENT_FILE)
}

#[test]
fn a_directory_with_no_intent_hands_back_the_authority_it_holds() {
    let started = admitted(true);

    assert_eq!(
        settle(&started, &Options::default())
            .expect("a directory this test just wrote")
            .authority_id,
        named(AUTHORITY)
    );
}

#[test]
fn a_half_taken_authority_a_run_may_not_settle_stops_that_run() {
    let started = admitted(true);
    intended(&started, &intent_for(started.position));
    let options = Options {
        resolve_authority_intent: false,
        ..Options::default()
    };

    assert_eq!(
        settle(&started, &options),
        Err(AuthorityResolutionError::BoundaryUnavailable)
    );
    assert!(litter(&started));
}

#[test]
fn an_intent_naming_another_session_is_not_this_directorys_to_settle() {
    let started = admitted(true);
    intended(
        &started,
        &AuthorityIntent {
            session_id: SessionId::new("s2").expect("a static session id"),
            ..intent_for(started.position)
        },
    );

    assert_eq!(
        settle(&started, &Options::default()),
        Err(AuthorityResolutionError::Marker(MarkerError::InvalidFormat))
    );
}

#[test]
fn a_migration_intent_is_not_something_a_start_settles() {
    let started = admitted(true);
    intended(
        &started,
        &AuthorityIntent {
            kind: AuthorityKind::LegacyToV3,
            ..intent_for(started.position)
        },
    );

    assert_eq!(
        settle(&started, &Options::default()),
        Err(AuthorityResolutionError::Marker(MarkerError::InvalidFormat))
    );
}

#[test]
fn an_intent_with_no_authority_beside_it_is_a_start_that_never_happened() {
    let started = admitted(false);
    intended(&started, &intent_for(started.position));

    assert_eq!(
        settle(&started, &Options::default()),
        Err(AuthorityResolutionError::NotFound)
    );
    assert!(!litter(&started));
}

#[test]
fn an_intent_the_authority_beside_it_does_not_answer_to_is_not_one_to_settle() {
    let started = admitted(true);
    intended(
        &started,
        &AuthorityIntent {
            authority_id: named(0x4f),
            ..intent_for(started.position)
        },
    );

    assert_eq!(
        settle(&started, &Options::default()),
        Err(AuthorityResolutionError::Marker(MarkerError::InvalidFormat))
    );
    assert!(litter(&started));
}

#[test]
fn an_intent_naming_a_boundary_the_log_does_not_stand_at_is_not_settled() {
    let started = admitted(true);
    let (_, early, _) = logged();
    intended(&started, &intent_for(early));

    assert_eq!(
        settle(&started, &Options::default()),
        Err(AuthorityResolutionError::Marker(MarkerError::InvalidFormat))
    );
    assert!(litter(&started));
}

#[test]
fn a_settled_intent_leaves_only_the_authority_behind() {
    let started = admitted(true);
    intended(&started, &intent_for(started.position));

    assert_eq!(
        settle(&started, &Options::default())
            .expect("a directory this test just wrote")
            .authority_id,
        named(AUTHORITY)
    );
    assert!(!litter(&started));
}

/// A directory whose log stood at `prior` and was publishing `proposed`.
struct Publishing {
    dir: Arc<MemoryPrivateDir>,
    writable: WritableSessionDir,
    prior: CommitPosition,
    proposed: CommitPosition,
}

/// Which of the two boundaries the directory's watermark still names.
#[derive(Clone, Copy)]
enum Standing {
    Prior,
    Proposed,
}

fn publishing(kind: PublicationKind, standing: Standing) -> Publishing {
    let (dir, prior, proposed) = logged();
    mark(
        &dir,
        match standing {
            Standing::Prior => prior,
            Standing::Proposed => proposed,
        },
    );
    wrote(
        &dir,
        PUBLICATION_INTENT_FILE,
        PublicationIntent {
            session_id: session(),
            operation_id: named(0x21),
            kind,
            prior,
            proposed,
        }
        .encode()
        .expect("an intent that fits"),
    );
    let writable = held(&dir);
    Publishing {
        dir,
        writable,
        prior,
        proposed,
    }
}

fn cut_back_to(dir: &Arc<MemoryPrivateDir>, position: CommitPosition) {
    let log = dir.read(EVENTS_FILE).expect("a log this test wrote");
    let kept = position.through_event_log_bytes.get() as usize;
    wrote(dir, EVENTS_FILE, log[..kept].to_vec());
}

fn logged_bytes(dir: &Arc<MemoryPrivateDir>) -> u64 {
    dir.read(EVENTS_FILE).expect("a log this test wrote").len() as u64
}

fn published(held: &Publishing, tracer: &Tracer) -> Result<CommitPosition, PublicationResolutionError> {
    block_on(resolve_publication_intent(&held.writable, &Options::default(), tracer))
}

fn pending(held: &Publishing) -> bool {
    held.dir.names().iter().any(|name| name == PUBLICATION_INTENT_FILE)
}

#[test]
fn a_directory_with_no_intent_stands_where_its_watermark_says() {
    let (dir, _, live) = logged();
    mark(&dir, live);
    let writable = held(&dir);
    let held = Publishing {
        dir,
        writable,
        prior: live,
        proposed: live,
    };

    assert_eq!(published(&held, &Tracer::disabled()), Ok(live));
}

#[test]
fn an_intent_naming_another_session_is_not_this_directorys_to_publish() {
    let held = publishing(PublicationKind::WatermarkAdvance, Standing::Proposed);
    wrote(
        &held.dir,
        PUBLICATION_INTENT_FILE,
        PublicationIntent {
            session_id: SessionId::new("s2").expect("a static session id"),
            operation_id: named(0x21),
            kind: PublicationKind::WatermarkAdvance,
            prior: held.prior,
            proposed: held.proposed,
        }
        .encode()
        .expect("an intent that fits"),
    );

    assert_eq!(
        published(&held, &Tracer::disabled()),
        Err(PublicationResolutionError::Marker(MarkerError::InvalidFormat))
    );
}

#[test]
fn an_advance_the_log_stands_at_is_the_one_that_was_published() {
    let held = publishing(PublicationKind::WatermarkAdvance, Standing::Proposed);

    assert_eq!(published(&held, &Tracer::disabled()), Ok(held.proposed));
    assert!(!pending(&held));
}

#[test]
fn an_advance_the_log_never_reached_is_rolled_back_to_where_it_stood() {
    let held = publishing(PublicationKind::WatermarkAdvance, Standing::Proposed);
    cut_back_to(&held.dir, held.prior);
    let (tracer, sink) = recording();

    assert_eq!(published(&held, &tracer), Ok(held.prior));
    assert!(!pending(&held));
    assert_eq!(
        block_on(load_current_position(
            held.dir.as_ref(),
            &SessionId::new("s1").expect("a static session id")
        )),
        Ok(held.prior)
    );
    assert!(
        sink.lines()
            .iter()
            .any(|line| line.contains("event=publication_recovery_rollback"))
    );
}

#[test]
fn a_log_that_grew_past_the_watermark_is_cut_back_to_it() {
    let held = publishing(PublicationKind::WatermarkAdvance, Standing::Prior);

    assert_eq!(published(&held, &Tracer::disabled()), Ok(held.prior));
    assert_eq!(logged_bytes(&held.dir), held.prior.through_event_log_bytes.get());
    assert!(!pending(&held));
}

/// Settles `held`'s publication once with the run stopped at `point`, which must leave the
/// directory exactly as it was, then once more with nobody stopping it.
fn stopped_then_settled(held: &Publishing, point: Boundary) -> Result<CommitPosition, PublicationResolutionError> {
    let before = (held.dir.names(), logged_bytes(&held.dir));
    let stopping = Options {
        crash_points: Arc::new(StopsAt::new(point)),
        ..Options::default()
    };

    assert_eq!(
        block_on(resolve_publication_intent(
            &held.writable,
            &stopping,
            &Tracer::disabled()
        )),
        Err(PublicationResolutionError::Interrupted(InterruptedError(point)))
    );
    assert_eq!(
        (held.dir.names(), logged_bytes(&held.dir)),
        before,
        "a run stopped at {point} changed nothing"
    );
    assert!(pending(held));

    published(held, &Tracer::disabled())
}

#[test]
fn a_run_stopped_before_checking_the_advance_it_was_settling_settles_it_next_time() {
    let held = publishing(PublicationKind::WatermarkAdvance, Standing::Proposed);

    assert_eq!(
        stopped_then_settled(&held, Boundary::BeforeRecoveryProposedValidation),
        Ok(held.proposed)
    );
    assert!(!pending(&held));
}

#[test]
fn a_run_stopped_before_checking_the_boundary_it_rolls_back_to_rolls_back_next_time() {
    let held = publishing(PublicationKind::WatermarkAdvance, Standing::Proposed);
    cut_back_to(&held.dir, held.prior);

    assert_eq!(
        stopped_then_settled(&held, Boundary::BeforeRecoveryPriorValidation),
        Ok(held.prior)
    );
    assert!(!pending(&held));
}

#[test]
fn a_run_stopped_before_checking_the_boundary_its_watermark_names_cuts_back_next_time() {
    let held = publishing(PublicationKind::WatermarkAdvance, Standing::Prior);

    assert_eq!(
        stopped_then_settled(&held, Boundary::BeforeRecoveryPriorValidation),
        Ok(held.prior)
    );
    assert_eq!(logged_bytes(&held.dir), held.prior.through_event_log_bytes.get());
    assert!(!pending(&held));
}

#[test]
fn a_watermark_at_neither_boundary_leaves_the_commit_undecided() {
    let held = publishing(PublicationKind::WatermarkAdvance, Standing::Prior);
    mark(
        &held.dir,
        CommitPosition {
            through_event_id: named(0x7f),
            ..held.prior
        },
    );

    assert_eq!(
        published(&held, &Tracer::disabled()),
        Err(PublicationResolutionError::CommitIndeterminate)
    );
    assert!(pending(&held));
}

#[test]
fn a_replacement_whose_new_run_is_the_live_one_is_the_one_that_landed() {
    let held = publishing(PublicationKind::LogGenerationReplace, Standing::Proposed);

    assert_eq!(published(&held, &Tracer::disabled()), Ok(held.proposed));
    assert!(!pending(&held));
}

fn replacing(held: &Publishing, proposed: CommitPosition) {
    wrote(
        &held.dir,
        PUBLICATION_INTENT_FILE,
        PublicationIntent {
            session_id: session(),
            operation_id: named(0x21),
            kind: PublicationKind::LogGenerationReplace,
            prior: held.prior,
            proposed,
        }
        .encode()
        .expect("an intent that fits"),
    );
}

#[test]
fn a_replacement_that_never_landed_leaves_the_old_run_standing() {
    let held = publishing(PublicationKind::LogGenerationReplace, Standing::Prior);
    replacing(
        &held,
        CommitPosition {
            log_generation: named(0x90),
            ..held.proposed
        },
    );

    assert_eq!(published(&held, &Tracer::disabled()), Ok(held.prior));
    assert_eq!(logged_bytes(&held.dir), held.prior.through_event_log_bytes.get());
    assert!(!pending(&held));
}

#[test]
fn a_replacement_between_two_runs_the_log_is_not_on_leaves_the_commit_undecided() {
    let held = publishing(PublicationKind::LogGenerationReplace, Standing::Prior);
    replacing(
        &held,
        CommitPosition {
            log_generation: named(0x90),
            ..held.proposed
        },
    );
    mark(
        &held.dir,
        CommitPosition {
            through_event_id: named(0x7f),
            ..held.prior
        },
    );

    assert_eq!(
        published(&held, &Tracer::disabled()),
        Err(PublicationResolutionError::CommitIndeterminate)
    );
    assert!(pending(&held));
}

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("an absolute root")
}

fn preparation() -> CommitPreparation {
    CommitPreparation {
        session_id: session(),
        previous_workspace_root: root("/w"),
        next_workspace_root: root("/w2"),
        commit_lock_deadline: Duration::from_millis(LOCK_DEADLINE_MS),
    }
}

fn committed_state() -> DurableSessionState {
    DurableSessionState::new(
        session(),
        root("/w"),
        UnixMillis::new(100),
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort level")),
            fast_mode: true,
        },
    )
}

struct Indifferent;

impl CommitLifecycle for Indifferent {}

#[derive(Default)]
struct Attentive {
    prepared: Vec<CommitPreparation>,
    published: Vec<WorkspaceRoot>,
    aborts: usize,
    refuse_prepare: bool,
    refuse_publish: bool,
}

#[async_trait::async_trait]
impl CommitLifecycle for Attentive {
    async fn prepare(&mut self, commit: &CommitPreparation) -> Result<(), CommitLifecycleError> {
        self.prepared.push(commit.clone());
        if self.refuse_prepare {
            return Err(CommitLifecycleError::new("CommitLockBusy"));
        }
        Ok(())
    }

    async fn publish(&mut self, state: &DurableSessionState) -> Result<(), CommitLifecycleError> {
        self.published.push(state.workspace_root.clone());
        if self.refuse_publish {
            return Err(CommitLifecycleError::new("LatestPointerUnwritable"));
        }
        Ok(())
    }

    fn abort(&mut self) {
        self.aborts += 1;
    }
}

#[test]
fn a_lifecycle_with_nothing_to_do_lets_every_commit_through() {
    let mut lifecycle = Indifferent;
    assert_eq!(block_on(lifecycle.prepare(&preparation())), Ok(()));
    assert_eq!(block_on(lifecycle.publish(&committed_state())), Ok(()));
    lifecycle.abort();
}

#[test]
fn a_lifecycle_is_told_which_boundary_the_commit_moves_the_session_across() {
    let mut lifecycle = Attentive::default();

    block_on(lifecycle.prepare(&preparation())).expect("a preparation that holds");

    assert_eq!(lifecycle.prepared, vec![preparation()]);
    assert_eq!(lifecycle.prepared[0].previous_workspace_root, root("/w"));
    assert_eq!(lifecycle.prepared[0].next_workspace_root, root("/w2"));
}

#[test]
fn a_lifecycle_is_handed_the_state_the_commit_landed() {
    let mut lifecycle = Attentive::default();

    block_on(lifecycle.publish(&committed_state())).expect("a publication that holds");

    assert_eq!(lifecycle.published, vec![root("/w")]);
}

#[test]
fn a_commit_whose_side_effect_refuses_says_the_word_the_trace_prints() {
    let mut lifecycle = Attentive {
        refuse_prepare: true,
        ..Attentive::default()
    };

    let refusal = block_on(lifecycle.prepare(&preparation())).expect_err("a refusal");

    assert_eq!(refusal.name(), "CommitLockBusy");
    assert_eq!(refusal.to_string(), "the commit's side effect failed: CommitLockBusy");
}

#[test]
fn a_publication_that_refuses_leaves_the_commit_that_already_landed_alone() {
    let mut lifecycle = Attentive {
        refuse_publish: true,
        ..Attentive::default()
    };

    let refusal = block_on(lifecycle.publish(&committed_state())).expect_err("a refusal");

    assert_eq!(refusal.name(), "LatestPointerUnwritable");
    assert_eq!(lifecycle.published, vec![root("/w")]);
}

#[test]
fn a_prepared_commit_that_does_not_land_puts_back_what_it_readied() {
    let mut lifecycle = Attentive::default();

    block_on(lifecycle.prepare(&preparation())).expect("a preparation that holds");
    lifecycle.abort();

    assert_eq!(lifecycle.aborts, 1);
    assert!(lifecycle.published.is_empty());
}
