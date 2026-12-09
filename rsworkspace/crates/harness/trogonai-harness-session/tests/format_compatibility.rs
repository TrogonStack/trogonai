//! Fixtures a previous runtime wrote, read through the production path.
//!
//! `tests/fixtures/` holds real files: a legacy snapshot, an event log v3
//! directory, a conversation v4 directory, torn variants of the two that are
//! still read from disk, and single mutated frames pinning the unknown-key and
//! unknown-kind tolerance `docs/reference/formats.md` documents. Every fixture
//! here is loaded by a test; none is regenerated to make a test pass; a fixture
//! that current code cannot read the way formats.md says is a failing assertion,
//! not a rewritten fixture.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::counting::CountingPrivateDir;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, Timer};
use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_session::ConversationStorageError as Error;
use trogonai_harness_session::LoadedWritableSession;
use trogonai_harness_session::SessionMetadataError;
use trogonai_harness_session::conversation_frame::{
    ConversationEventKind, ConversationFrameError, decode_conversation_frame,
};
use trogonai_harness_session::conversation_recovery::{
    copy_conversation_recovery_prefix, find_conversation_recovery_boundary,
};
use trogonai_harness_session::decode_session_metadata;
use trogonai_harness_session::durable_state::DurableSessionPreferences;
use trogonai_harness_session::durable_state::{DurableHistory, DurableSessionState};
use trogonai_harness_session::event_log::{Event, HistoryTurnCommitted};
use trogonai_harness_session::event_log::{EventLogError, decode_frame};
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{Boundary, FailedTailDisposition, Options};
use trogonai_harness_session::log_markers::{AUTHORITY_FILE, CHECKPOINT_FILE, EVENTS_FILE, MANIFEST_FILE, OpenMode};
use trogonai_harness_session::log_markers::{DecodedWatermark, PUBLICATION_INTENT_FILE};
use trogonai_harness_session::migration::{MigrationSettings, load_schema_v3_read_only};
use trogonai_harness_session::native_embed::NativeEmbedSessionStore;
use trogonai_harness_session::resume::{LegacyImageRepair, WritableResumeError};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::store_types::ResumeTarget;
use trogonai_harness_session::stored_session::SessionFormatError;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_session::writable::migrate::MigrationError;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::service_tier::ServiceTierPreference;
use trogonai_harness_types::{ConversationLanguage, UnixMillis, UserTurn};
use trogonai_harness_types::{ModelId, Profile};

const SESSION: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const ROOT: &str = "/work/repo";
const WATERMARK_NAME: &str = "commit.00000000000000000000000000000000.json";

const LEGACY_SNAPSHOT_V1: &str = include_str!("fixtures/legacy_snapshot_v1.json");
const EVENT_LOG_V3_AUTHORITY: &str = include_str!("fixtures/event_log_v3/authority.json");
const EVENT_LOG_V3_CHECKPOINT: &str = include_str!("fixtures/event_log_v3/checkpoint.json");
const EVENT_LOG_V3_WATERMARK: &str = include_str!("fixtures/event_log_v3/commit.00000000000000000000000000000000.json");
const EVENT_LOG_V3_EVENTS: &str = include_str!("fixtures/event_log_v3/events.jsonl");
const EVENT_LOG_V3_MANIFEST: &str = include_str!("fixtures/event_log_v3/session.json");
const EVENT_LOG_V3_TORN_WATERMARK: &str =
    include_str!("fixtures/event_log_v3_torn/commit.00000000000000000000000000000000.json");
const EVENT_LOG_V3_TORN_EVENTS: &str = include_str!("fixtures/event_log_v3_torn/events.jsonl");
const CONVERSATION_V4_MANIFEST: &str = include_str!("fixtures/conversation_v4/session.json");
const CONVERSATION_V4_EVENTS: &str = include_str!("fixtures/conversation_v4/events.jsonl");
const CONVERSATION_V4_IMAGES_MANIFEST: &str = include_str!("fixtures/conversation_v4_images/session.json");
const CONVERSATION_V4_IMAGES_EVENTS: &str = include_str!("fixtures/conversation_v4_images/events.jsonl");
const CONVERSATION_V4_TORN_MANIFEST: &str = include_str!("fixtures/conversation_v4_torn/session.json");
const CONVERSATION_V4_TORN_EVENTS: &str = include_str!("fixtures/conversation_v4_torn/events.jsonl");
const CONVERSATION_V4_UNKNOWN_EVENT: &str = include_str!("fixtures/conversation_v4_unknown_event.jsonl");
const CONVERSATION_V4_UNKNOWN_ENVELOPE_KEY: &str = include_str!("fixtures/conversation_v4_unknown_envelope_key.jsonl");
const EVENT_LOG_V3_UNKNOWN_KIND: &str = include_str!("fixtures/event_log_v3_unknown_kind.jsonl");
const EVENT_LOG_V3_UNKNOWN_FIELD: &str = include_str!("fixtures/event_log_v3_unknown_field.jsonl");
const CONVERSATION_V4_TORN_CHECKPOINT_EVENTS: &str = include_str!("fixtures/conversation_v4_torn_checkpoint.jsonl");
const LEGACY_SNAPSHOT_V2: &str = include_str!("fixtures/legacy_snapshot_v2.json");
const LEGACY_SNAPSHOT_UNSUPPORTED_SCHEMA: &str = include_str!("fixtures/legacy_snapshot_unsupported_schema.json");
const CONVERSATION_V4_UNSUPPORTED_SCHEMA: &str = include_str!("fixtures/conversation_v4_unsupported_schema.json");
const LEGACY_SNAPSHOT_BACKGROUND_COMMAND: &str = include_str!("fixtures/legacy_snapshot_background_command.json");

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

#[derive(Debug)]
struct FixedSettings;

#[async_trait]
impl MigrationSettings for FixedSettings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

struct NoImageRepair;

#[async_trait(?Send)]
impl LegacyImageRepair for NoImageRepair {
    async fn capture(
        &self,
        _images_dir: &std::path::Path,
        _attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }

    async fn discard(&self, _path: &str) {}
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: NoEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: NoEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    fn wait(&self) -> HeldCommitWait {
        HeldCommitWait {
            within: Duration::from_millis(2000),
            clock: Arc::clone(&self.clock),
            timer: Arc::clone(&self.timer),
            cancel: self.cancel.clone(),
        }
    }
}

/// A fresh home directory and the empty `sessions` folder underneath it, the
/// same shape `SessionsRoot::from_home` expects to find under a profile.
fn home() -> (Arc<MemoryPrivateDir>, Arc<MemoryPrivateDir>) {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    (home, sessions)
}

fn store_in(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let sessions = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable))
        .expect("a root under a fresh home");
    SessionStore::new(
        sessions,
        WorkspaceRoot::new(ROOT).expect("an absolute root"),
        Arc::new(FixedSettings),
    )
}

/// Puts the fixture's session directory in place under `sessions`, holding
/// exactly the files the fixture ships, exactly as it ships them.
fn session_dir_with(sessions: &Arc<MemoryPrivateDir>, files: &[(&str, &str)]) {
    let dir = sessions.put_dir(SESSION, Mode::PRIVATE_DIR);
    for (name, contents) in files {
        dir.put_file(name, contents.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    }
}

fn resumed(home: &Arc<MemoryPrivateDir>, harness: &Harness) -> LoadedWritableSession {
    let store = store_in(home);
    let repair = NoImageRepair;
    block_on(store.resume_for_write(
        &SessionId::new(SESSION).expect("a session id"),
        &ResumeOptions::default(),
        &repair,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("a session resumed from the fixture")
}

fn resume_result(
    home: &Arc<MemoryPrivateDir>,
    harness: &Harness,
) -> Result<LoadedWritableSession, WritableResumeError> {
    let store = store_in(home);
    let repair = NoImageRepair;
    block_on(store.resume_for_write(
        &SessionId::new(SESSION).expect("a session id"),
        &ResumeOptions::default(),
        &repair,
        &harness.wait(),
        &harness.host(),
    ))
}

fn assistant_texts(turns: &[HistoryTurn]) -> Vec<Option<&str>> {
    turns.iter().map(HistoryTurn::assistant_text).collect()
}

#[test]
fn a_legacy_snapshot_imports_with_both_turns_intact() {
    let (home, sessions) = home();
    session_dir_with(&sessions, &[(MANIFEST_FILE, LEGACY_SNAPSHOT_V1)]);
    let harness = Harness::new();

    let session = resumed(&home, &harness);

    let turns = session.state().history.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].user().expect("a user turn").text, "what does the log say");
    assert_eq!(
        assistant_texts(turns),
        vec![Some("it says the session resumed"), Some("the second turn is here too"),]
    );
}

#[test]
fn an_event_log_v3_session_converts_with_both_turns_intact() {
    let (home, sessions) = home();
    session_dir_with(
        &sessions,
        &[
            (EVENTS_FILE, EVENT_LOG_V3_EVENTS),
            (WATERMARK_NAME, EVENT_LOG_V3_WATERMARK),
            (CHECKPOINT_FILE, EVENT_LOG_V3_CHECKPOINT),
            (AUTHORITY_FILE, EVENT_LOG_V3_AUTHORITY),
            (MANIFEST_FILE, EVENT_LOG_V3_MANIFEST),
        ],
    );
    let harness = Harness::new();

    let session = resumed(&home, &harness);

    let turns = session.state().history.turns();
    assert_eq!(
        assistant_texts(turns),
        vec![Some("it says the session resumed"), Some("the second turn is here too"),]
    );
}

struct InterruptPublication(trogonai_harness_session::log::Boundary);

impl trogonai_harness_session::log::CrashPoints for InterruptPublication {
    fn at(
        &self,
        point: trogonai_harness_session::log::Boundary,
    ) -> Result<(), trogonai_harness_session::log::InterruptedError> {
        if point == self.0 {
            Err(trogonai_harness_session::log::InterruptedError(point))
        } else {
            Ok(())
        }
    }
}

fn resume_interrupted_v3_publication(admitted: bool, watermark_published: bool) {
    let (home, sessions) = home();
    session_dir_with(
        &sessions,
        &[
            (EVENTS_FILE, EVENT_LOG_V3_EVENTS),
            (WATERMARK_NAME, EVENT_LOG_V3_WATERMARK),
            (CHECKPOINT_FILE, EVENT_LOG_V3_CHECKPOINT),
            (AUTHORITY_FILE, EVENT_LOG_V3_AUTHORITY),
            (MANIFEST_FILE, EVENT_LOG_V3_MANIFEST),
        ],
    );
    let harness = Harness::new();
    let store = store_in(&home);
    let id = SessionId::new(SESSION).expect("the fixture id");
    let mut original = block_on(store.root().resume_for_write(&id, &Options::default(), &harness.host()))
        .expect("the public native writer opens the v3 fixture");
    let prior = original.position();
    let state = original.state();
    let event = Event::HistoryTurnCommitted(HistoryTurnCommitted {
        conversation_language: state.conversation_language.clone(),
        total_input_tokens: state.total_input_tokens,
        total_output_tokens: state.total_output_tokens,
        work_id: None,
        turn: state.history.turns()[0].clone(),
    });
    let timestamp = state.updated_at;
    let interrupted = block_on(original.append_event(
        event,
        timestamp,
        FailedTailDisposition::RetryExpectedTail,
        &Options {
            crash_points: Arc::new(InterruptPublication(if watermark_published {
                Boundary::AfterWatermarkRename
            } else {
                Boundary::AfterCommitIntentSync
            })),
            ..Options::default()
        },
        &harness.host(),
    ));
    assert_eq!(interrupted, Err(CommitError::Indeterminate));
    let directory = original.log().store().handle().clone();
    let intent = block_on(trogonai_harness_session::authority::read_optional_session_file(
        directory.as_ref(),
        PUBLICATION_INTENT_FILE,
        4096,
    ))
    .expect("the pending publication is readable");
    assert!(intent.is_some(), "the interrupted writer leaves its intent");
    let watermark = block_on(trogonai_harness_session::authority::read_optional_session_file(
        directory.as_ref(),
        WATERMARK_NAME,
        4096,
    ))
    .expect("the watermark is readable")
    .expect("the watermark remains present");
    let selected = DecodedWatermark::position_for(&watermark, &id, prior.log_generation)
        .expect("the actual writer left a valid watermark");
    assert_eq!(
        selected.through_seq.get(),
        prior.through_seq.get() + u64::from(watermark_published)
    );
    drop(original);

    let target = ResumeTarget::Id(id.clone());
    let result = if admitted {
        let admission = block_on(store.admit_resume_view(&target, &harness.host()))
            .expect("the cached-view admission takes the original session")
            .expect("a named session has an admission");
        block_on(store.resume_admitted_for_write(
            admission,
            &id,
            &ResumeOptions::default(),
            &NoImageRepair,
            &harness.wait(),
            &harness.host(),
        ))
    } else {
        block_on(store.resume_target_for_write(
            &target,
            &ResumeOptions::default(),
            &NoImageRepair,
            &harness.wait(),
            &harness.host(),
        ))
    };
    let resumed = result.expect("resume settles the native publication before conversion");
    assert_eq!(resumed.state().id, id);
    let mut expected = vec![Some("it says the session resumed"), Some("the second turn is here too")];
    if watermark_published {
        expected.push(Some("it says the session resumed"));
    }
    assert_eq!(assistant_texts(resumed.state().history.turns()), expected);
    assert!(
        block_on(trogonai_harness_session::authority::read_optional_session_file(
            directory.as_ref(),
            PUBLICATION_INTENT_FILE,
            4096,
        ))
        .expect("the publication marker can be checked")
        .is_none(),
        "the native publication is settled before migration"
    );
}

#[test]
fn named_resume_settles_a_v3_commit_before_its_watermark_was_published() {
    resume_interrupted_v3_publication(false, false);
}

#[test]
fn named_resume_settles_a_v3_commit_after_its_watermark_was_published() {
    resume_interrupted_v3_publication(false, true);
}

#[test]
fn admitted_resume_settles_a_v3_commit_before_its_watermark_was_published() {
    resume_interrupted_v3_publication(true, false);
}

#[test]
fn admitted_resume_settles_a_v3_commit_after_its_watermark_was_published() {
    resume_interrupted_v3_publication(true, true);
}

#[test]
fn an_event_log_v3_torn_write_is_recovered_to_its_committed_watermark() {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    dir.put_file(
        EVENTS_FILE,
        EVENT_LOG_V3_TORN_EVENTS.as_bytes().to_vec(),
        Mode::PRIVATE_FILE,
    );
    dir.put_file(
        WATERMARK_NAME,
        EVENT_LOG_V3_TORN_WATERMARK.as_bytes().to_vec(),
        Mode::PRIVATE_FILE,
    );

    let imported = block_on(load_schema_v3_read_only(
        dir.as_ref(),
        &SessionId::new(SESSION).expect("a session id"),
    ))
    .expect("the committed prefix, ignoring the torn trailing frame");

    let turns = imported.state.history.turns();
    assert_eq!(
        assistant_texts(turns),
        vec![Some("it says the session resumed"), Some("the second turn is here too"),]
    );
    assert!(imported.source_bytes < EVENT_LOG_V3_TORN_EVENTS.len() as u64);
}

#[test]
fn a_conversation_v4_session_loads_directly_with_both_turns_intact() {
    let (home, sessions) = home();
    session_dir_with(
        &sessions,
        &[
            (MANIFEST_FILE, CONVERSATION_V4_MANIFEST),
            (EVENTS_FILE, CONVERSATION_V4_EVENTS),
        ],
    );
    let harness = Harness::new();

    let session = resumed(&home, &harness);

    let turns = session.state().history.turns();
    assert_eq!(
        assistant_texts(turns),
        vec![Some("it says the session resumed"), Some("the second turn is here too"),]
    );
}

/// A cold resume must hand the next request the same saved copies the first
/// request had, so each image keeps its digest and its copy resolves under the
/// session's own `images/` directory. An image written before the runtime kept copies,
/// which the harness cannot capture again, is not carried over.
#[test]
fn a_conversation_v4_session_keeps_each_images_saved_copy_across_a_cold_resume() {
    let (home, sessions) = home();
    session_dir_with(
        &sessions,
        &[
            (MANIFEST_FILE, CONVERSATION_V4_IMAGES_MANIFEST),
            (EVENTS_FILE, CONVERSATION_V4_IMAGES_EVENTS),
        ],
    );
    let harness = Harness::new();

    let session = resumed(&home, &harness);

    let images = &session.state().history.turns()[0].user().expect("a user turn").images;
    let images_dir = format!(
        "/home/ada/{}/{}/{SESSION}/images",
        Profile::DIR_NAME,
        Profile::SESSIONS_DIR
    );
    assert_eq!(images.len(), 2);
    for (image, (id, digest)) in images.iter().zip([(1, "a"), (2, "b")]) {
        let digest = digest.repeat(64);
        assert_eq!(image.id, id);
        assert_eq!(image.snapshot_sha256.as_deref(), Some(digest.as_str()));
        assert_eq!(
            image.snapshot_path.as_deref(),
            Some(format!("{images_dir}/image-{id}-{}.bin", &digest[..16]).as_str())
        );
    }
}

/// This fixture's torn tail lands inside an open trailing turn with no
/// recovery checkpoint recorded, so both the ordinary resume path and the
/// dedicated recovery scan give it up entirely rather than guess at it: the
/// conversation format recovers to a *turn boundary*, the last one it saw
/// close, not a byte offset the way event log v3 does. See formats.md's
/// "Torn trailing frame" section under the conversation format.
#[test]
fn a_conversation_v4_torn_write_is_resumed_at_its_last_closed_turn() {
    let (home, sessions) = home();
    session_dir_with(
        &sessions,
        &[
            (MANIFEST_FILE, CONVERSATION_V4_TORN_MANIFEST),
            (EVENTS_FILE, CONVERSATION_V4_TORN_EVENTS),
        ],
    );
    let harness = Harness::new();

    let session = resumed(&home, &harness);

    let turns = session.state().history.turns();
    assert_eq!(turns.len(), 1);
    assert!(matches!(turns[0], HistoryTurn::Assistant(_)));
    assert_eq!(turns[0].assistant_text(), Some("it says the session resumed"));
}

/// The same recovery formats.md names directly: `find_conversation_recovery_boundary`
/// stops short of the torn tail at the last closed turn, and
/// `copy_conversation_recovery_prefix` copies exactly that prefix, appending
/// nothing since the boundary itself did not land inside an open turn.
#[test]
fn conversation_recovery_copies_the_prefix_up_to_the_last_closed_turn() {
    let source_dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    source_dir.put_file(
        EVENTS_FILE,
        CONVERSATION_V4_TORN_EVENTS.as_bytes().to_vec(),
        Mode::PRIVATE_FILE,
    );
    let source = PrivateStore::new(source_dir.clone());

    let boundary =
        block_on(find_conversation_recovery_boundary(&source)).expect("a safe boundary short of the torn tail");
    assert_eq!(boundary.seq, 3);
    assert!(!boundary.turn_open);

    let target_dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    target_dir.put_file(EVENTS_FILE, Vec::new(), Mode::PRIVATE_FILE);
    let target = PrivateStore::new(target_dir.clone());
    block_on(copy_conversation_recovery_prefix(&source, &target, boundary))
        .expect("the committed prefix copies cleanly");

    let copied = target_dir.read(EVENTS_FILE).expect("a copied log");
    assert_eq!(
        copied,
        CONVERSATION_V4_TORN_EVENTS.as_bytes()[..boundary.bytes as usize]
    );
}

#[test]
fn a_frame_naming_a_kind_no_decoder_knows_is_refused() {
    assert!(matches!(
        decode_frame(EVENT_LOG_V3_UNKNOWN_KIND),
        Err(EventLogError::InvalidFrame)
    ));
}

#[test]
fn a_frame_carrying_a_key_no_decoder_expects_is_refused() {
    assert!(matches!(
        decode_frame(EVENT_LOG_V3_UNKNOWN_FIELD),
        Err(EventLogError::InvalidFrame)
    ));
}

#[test]
fn a_conversation_frame_whose_event_carries_an_unknown_key_is_refused() {
    assert!(matches!(
        decode_conversation_frame(CONVERSATION_V4_UNKNOWN_EVENT),
        Err(ConversationFrameError::InvalidFrame)
    ));
}

#[test]
fn a_conversation_frame_carrying_an_unknown_envelope_key_is_read_regardless() {
    let envelope = decode_conversation_frame(CONVERSATION_V4_UNKNOWN_ENVELOPE_KEY).expect("the unknown key is ignored");
    assert_eq!(envelope.seq, 1);
}

/// This fixture's open trailing turn carries a mid-turn `ContextCheckpoint`
/// that covers everything before it with no tool call left pending, so the
/// dedicated recovery scan trusts the checkpoint instead of discarding the
/// whole open turn: the boundary lands inside the open turn, and
/// `copy_conversation_recovery_prefix` appends a synthetic `interrupted`
/// frame to close it. Compare with
/// `conversation_recovery_copies_the_prefix_up_to_the_last_closed_turn`,
/// whose fixture has no mid-turn checkpoint and so never takes this branch.
#[test]
fn conversation_recovery_appends_a_synthetic_interrupted_frame_after_a_checkpointed_open_turn() {
    let source_dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    source_dir.put_file(
        EVENTS_FILE,
        CONVERSATION_V4_TORN_CHECKPOINT_EVENTS.as_bytes().to_vec(),
        Mode::PRIVATE_FILE,
    );
    let source = PrivateStore::new(source_dir.clone());

    let boundary = block_on(find_conversation_recovery_boundary(&source)).expect("a safe boundary at the checkpoint");
    assert_eq!(boundary.seq, 5);
    assert!(boundary.turn_open);

    let target_dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    target_dir.put_file(EVENTS_FILE, Vec::new(), Mode::PRIVATE_FILE);
    let target = PrivateStore::new(target_dir.clone());
    block_on(copy_conversation_recovery_prefix(&source, &target, boundary))
        .expect("the checkpointed prefix copies cleanly, with a synthetic frame appended");

    let copied = target_dir.read(EVENTS_FILE).expect("a copied log");
    let copied_text = String::from_utf8(copied).expect("the copied log is valid utf-8");
    let last_line = copied_text.lines().last().expect("the synthetic frame");
    let envelope = decode_conversation_frame(&format!("{last_line}\n")).expect("a well-formed synthetic frame");
    assert_eq!(envelope.seq, 6);
    assert_eq!(envelope.event, ConversationEventKind::Interrupted);
}

#[test]
fn a_legacy_snapshot_v2_imports_with_both_turns_intact() {
    let (home, sessions) = home();
    session_dir_with(&sessions, &[(MANIFEST_FILE, LEGACY_SNAPSHOT_V2)]);
    let harness = Harness::new();

    let session = resumed(&home, &harness);

    let turns = session.state().history.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].user().expect("a user turn").text, "what does schema two say");
    assert_eq!(
        assistant_texts(turns),
        vec![
            Some("it says schema two resumed"),
            Some("the second turn in schema two is here too"),
        ]
    );
}

/// `SchemaVersion::from_number` is checked before anything else in the
/// record, so a schema newer than this build reads is refused outright, not
/// silently read as whichever version happens to parse. Resuming a legacy
/// snapshot carries it over through `migrate_legacy_locked`, which folds the
/// parse refusal into `MigrationError::Invalid` rather than surfacing
/// `SessionFormatError` on its own.
#[test]
fn a_legacy_snapshot_written_under_a_newer_schema_is_refused() {
    let (home, sessions) = home();
    session_dir_with(&sessions, &[(MANIFEST_FILE, LEGACY_SNAPSHOT_UNSUPPORTED_SCHEMA)]);
    let harness = Harness::new();

    let error = resume_result(&home, &harness).expect_err("a newer schema is refused");
    eprintln!("LEGACY99_TYPED_ERROR77 {error:?}");

    assert!(matches!(
        error,
        WritableResumeError::Migration(MigrationError::Invalid(SessionFormatError::UnsupportedSchema {
            version: 99
        }))
    ));
}

#[test]
fn malformed_schema_claims_cannot_fall_through_to_retained_v3_authority83() {
    for raw in ["-1", "99.0", "\"99\"", "null", "true", "[]", "18446744073709551616"] {
        let text = CONVERSATION_V4_UNSUPPORTED_SCHEMA.replacen(
            "\"schema_version\":99",
            &format!("\"schema_version\":{raw}"),
            1,
        );
        assert_ne!(text, CONVERSATION_V4_UNSUPPORTED_SCHEMA);
        let (home, sessions, dir) = mixed_reader_fixture83(&text);
        let before = installed_files83(&dir);
        let root_names = sessions.names();
        let harness = Harness::new();
        let store = store_in(&home);
        let id = SessionId::new(SESSION).expect("the fixture id");
        let private = PrivateStore::new(dir.clone());
        assert!(
            block_on(trogonai_harness_session::has_conversation_metadata(&private))
                .expect("a malformed schema claim remains on the refusal path")
        );
        assert!(block_on(store.load_read_only_detail(&id, &ResumeOptions::default(), &harness.host(),)).is_err());
        let storage = block_on(store.migrate_legacy_storage_only(
            &id,
            &trogonai_harness_session::store_types::MigrationOptions::default(),
            &harness.wait(),
            &harness.host(),
        ))
        .expect_err("a malformed schema claim is never already current");
        assert!(matches!(
            storage,
            WritableResumeError::Conversation(trogonai_harness_session::ConversationStorageError::Metadata(
                SessionMetadataError::Invalid
            ))
        ));
        let writable = resume_result(&home, &harness).expect_err("no malformed-schema downgrade");
        eprintln!("MALFORMED_READER83 raw={raw} error={writable:?}");
        assert!(matches!(
            writable,
            WritableResumeError::Resume(trogonai_harness_session::writable::SessionResumeError::Conversation(
                trogonai_harness_session::ConversationStorageError::Metadata(SessionMetadataError::Invalid)
            ))
        ));
        assert_installed_files83(&dir, &sessions, &before, &root_names);
    }
}

type InstalledFiles83 = Vec<(String, Option<Vec<u8>>, Option<Mode>)>;

fn mixed_reader_fixture83(manifest: &str) -> (Arc<MemoryPrivateDir>, Arc<MemoryPrivateDir>, Arc<MemoryPrivateDir>) {
    let (home, sessions) = home();
    session_dir_with(
        &sessions,
        &[
            (MANIFEST_FILE, manifest),
            (AUTHORITY_FILE, EVENT_LOG_V3_AUTHORITY),
            (CHECKPOINT_FILE, EVENT_LOG_V3_CHECKPOINT),
            (WATERMARK_NAME, EVENT_LOG_V3_WATERMARK),
            (EVENTS_FILE, EVENT_LOG_V3_EVENTS),
        ],
    );
    let dir = sessions.dir(SESSION).expect("the mixed reader fixture");
    for name in [
        trogonai_harness_session::log_markers::SESSION_LOCK_FILE,
        trogonai_harness_session::log_markers::COMMIT_LOCK_FILE,
    ] {
        dir.put_file(name, Vec::new(), Mode::PRIVATE_FILE);
    }
    (home, sessions, dir)
}

fn installed_files83(dir: &MemoryPrivateDir) -> InstalledFiles83 {
    dir.names()
        .into_iter()
        .map(|name| {
            let bytes = dir.read(&name);
            let mode = dir.mode_of(&name);
            (name, bytes, mode)
        })
        .collect()
}

fn assert_installed_files83(
    dir: &MemoryPrivateDir,
    sessions: &MemoryPrivateDir,
    before: &InstalledFiles83,
    root_names: &[String],
) {
    assert_eq!(installed_files83(dir), *before);
    assert_eq!(sessions.names(), root_names);
}

#[test]
fn unsupported_legacy_envelopes_keep_exact_versions_and_cannot_import_v383() {
    for version in [8_i64, 99, 255, 256, i64::MAX] {
        let mut value: serde_json::Value =
            serde_json::from_str(LEGACY_SNAPSHOT_UNSUPPORTED_SCHEMA).expect("the original fixture");
        value["schema_version"] = version.into();
        let text = serde_json::to_string(&value).expect("only the version changed");
        let (home, sessions, dir) = mixed_reader_fixture83(&text);
        let before = installed_files83(&dir);
        let root_names = sessions.names();
        let error = resume_result(&home, &Harness::new()).expect_err("no older import is admitted");
        eprintln!("LEGACY_REFUSAL83 version={version} error={error:?}");
        assert!(matches!(
            error,
            WritableResumeError::Migration(MigrationError::Invalid(
                SessionFormatError::UnsupportedSchema { version: actual }
            )) if actual == version
        ));
        assert_installed_files83(&dir, &sessions, &before, &root_names);
    }
}

#[test]
fn future_reader_requirements_refuse_read_write_and_storage_only_with_v383() {
    for version in [8_u64, 99, 255, 256, u64::MAX] {
        let mut value: serde_json::Value =
            serde_json::from_str(CONVERSATION_V4_MANIFEST).expect("the preserved v4 fixture");
        value["schema_version"] = version.into();
        let text = serde_json::to_string(&value).expect("only the version changed");
        let (home, sessions, dir) = mixed_reader_fixture83(&text);
        let before = installed_files83(&dir);
        let root_names = sessions.names();
        let harness = Harness::new();
        let store = store_in(&home);
        let id = SessionId::new(SESSION).expect("the fixture id");
        let read = block_on(store.load_read_only_detail(&id, &ResumeOptions::default(), &harness.host()));
        let admission =
            block_on(store.load_read_only_admission_detail(&id, &ResumeOptions::default(), &harness.host()));
        let storage = block_on(store.migrate_legacy_storage_only(
            &id,
            &trogonai_harness_session::store_types::MigrationOptions::default(),
            &harness.wait(),
            &harness.host(),
        ));
        let writable = resume_result(&home, &harness);
        eprintln!(
            "FUTURE_READERS83 version={version} read={} admission={} storage={} writable={}",
            read.is_err(),
            admission.is_err(),
            storage.is_err(),
            writable.is_err()
        );
        assert!(read.is_err());
        assert!(admission.is_err());
        let storage = storage.expect_err("unknown metadata is never already current");
        let writable = writable.expect_err("the older watermark grants no reader support");
        if version <= u64::from(u8::MAX) {
            assert!(matches!(
                storage,
                WritableResumeError::Conversation(trogonai_harness_session::ConversationStorageError::Metadata(
                    SessionMetadataError::UnsupportedSchema
                ))
            ));
            assert!(matches!(
                writable,
                WritableResumeError::Resume(trogonai_harness_session::writable::SessionResumeError::Conversation(
                    trogonai_harness_session::ConversationStorageError::Metadata(
                        SessionMetadataError::UnsupportedSchema
                    )
                ))
            ));
        } else {
            assert_eq!(decode_session_metadata(&text), Err(SessionMetadataError::Invalid));
            assert!(matches!(
                writable,
                WritableResumeError::Resume(trogonai_harness_session::writable::SessionResumeError::Conversation(
                    trogonai_harness_session::ConversationStorageError::Metadata(SessionMetadataError::Invalid)
                ))
            ));
        }
        assert_installed_files83(&dir, &sessions, &before, &root_names);
    }
}

#[test]
fn interrupted_import_refuses_future_metadata_before_repair_or_cleanup83() {
    for current_events in [false, true] {
        let (home, sessions, dir) = mixed_reader_fixture83(CONVERSATION_V4_UNSUPPORTED_SCHEMA);
        dir.put_file(
            "events.v3.backup",
            EVENT_LOG_V3_EVENTS.as_bytes().to_vec(),
            Mode::PRIVATE_FILE,
        );
        dir.put_file(
            "session.v3.backup",
            EVENT_LOG_V3_MANIFEST.as_bytes().to_vec(),
            Mode::PRIVATE_FILE,
        );
        dir.put_file("events.v4.tmp", b"unpublished archive".to_vec(), Mode::PRIVATE_FILE);
        if !current_events {
            block_on(trogonai_harness_host::PrivateDirHandle::remove_child(
                dir.as_ref(),
                &trogonai_harness_host::private_state::LeafName::new(EVENTS_FILE).expect("the event leaf"),
            ))
            .expect("the pre-publication state has no current events");
        }
        let before = installed_files83(&dir);
        let root_names = sessions.names();
        let error = resume_result(&home, &Harness::new()).expect_err("no unknown-version recovery");
        eprintln!("INTERRUPTED_READER83 current_events={current_events} error={error:?}");
        assert!(matches!(
            error,
            WritableResumeError::Conversation(trogonai_harness_session::ConversationStorageError::Metadata(
                SessionMetadataError::UnsupportedSchema
            ))
        ));
        assert_installed_files83(&dir, &sessions, &before, &root_names);
    }
}

#[test]
fn direct_v3_import_refuses_future_metadata_before_ancillary_writes83() {
    let (home, sessions, dir) = mixed_reader_fixture83(CONVERSATION_V4_UNSUPPORTED_SCHEMA);
    let id = SessionId::new(SESSION).expect("the fixture id");
    let import = block_on(load_schema_v3_read_only(dir.as_ref(), &id))
        .expect("the older committed watermark is independently readable");
    let harness = Harness::new();
    let store = store_in(&home);
    let writable = block_on(
        store
            .root()
            .open_writable_session_dir(&id, Duration::from_millis(2000), &harness.host()),
    )
    .expect("the preinstalled writer lock");
    let before = installed_files83(&dir);
    let root_names = sessions.names();
    let result = block_on(trogonai_harness_session::migrate_schema_v3_locked(
        import,
        writable,
        store.root().display_root(),
        &harness.entropy,
        &harness.tracer,
    ));
    let error = result.expect_err("the current reader requirement fences direct import");
    eprintln!("DIRECT_V3_READER83 {error:?}");
    assert_eq!(
        error,
        trogonai_harness_session::ConversationStorageError::Metadata(SessionMetadataError::UnsupportedSchema)
    );
    assert_installed_files83(&dir, &sessions, &before, &root_names);
}

#[test]
fn supported_malformed_metadata_and_unrepresentable_legacy_versions_stay_invalid83() {
    for version in [4_u64, 5, 6, 7, u64::MAX] {
        let mut value: serde_json::Value =
            serde_json::from_str(LEGACY_SNAPSHOT_UNSUPPORTED_SCHEMA).expect("the original fixture");
        value["schema_version"] = version.into();
        let text = serde_json::to_string(&value).expect("only the version changed");
        let (home, sessions, dir) = mixed_reader_fixture83(&text);
        let before = installed_files83(&dir);
        let root_names = sessions.names();
        let error = resume_result(&home, &Harness::new()).expect_err("the shape is not supported");
        eprintln!("INVALID_READER83 version={version} error={error:?}");
        assert!(matches!(
            error,
            WritableResumeError::Resume(trogonai_harness_session::writable::SessionResumeError::Conversation(
                trogonai_harness_session::ConversationStorageError::Metadata(SessionMetadataError::Invalid)
            ))
        ));
        assert_installed_files83(&dir, &sessions, &before, &root_names);
    }
}

#[test]
fn future_metadata_cannot_resume_through_surviving_v3_authority79() {
    let (home, sessions) = home();
    session_dir_with(
        &sessions,
        &[
            (MANIFEST_FILE, CONVERSATION_V4_UNSUPPORTED_SCHEMA),
            (AUTHORITY_FILE, EVENT_LOG_V3_AUTHORITY),
            (CHECKPOINT_FILE, EVENT_LOG_V3_CHECKPOINT),
            (WATERMARK_NAME, EVENT_LOG_V3_WATERMARK),
            (EVENTS_FILE, EVENT_LOG_V3_EVENTS),
        ],
    );
    let dir = sessions.dir(SESSION).expect("the mixed-version fixture directory");
    for name in [
        trogonai_harness_session::log_markers::SESSION_LOCK_FILE,
        trogonai_harness_session::log_markers::COMMIT_LOCK_FILE,
    ] {
        dir.put_file(name, Vec::new(), Mode::PRIVATE_FILE);
    }
    let names = dir.names();
    let before = names
        .iter()
        .map(|name| (name.clone(), dir.read(name), dir.mode_of(name)))
        .collect::<Vec<_>>();
    let root_names = sessions.names();
    let harness = Harness::new();
    let result = resume_result(&home, &harness);
    let changed = before
        .iter()
        .filter(|(name, bytes, mode)| dir.read(name).as_ref() != bytes.as_ref() || dir.mode_of(name) != *mode)
        .map(|(name, _, _)| name.as_str())
        .collect::<Vec<_>>();
    eprintln!(
        "FUTURE_V3_REFUSAL79 refused={} names_changed={} root_names_changed={} changed={changed:?}",
        result.is_err(),
        dir.names() != names,
        sessions.names() != root_names
    );
    let error = result.expect_err("an unsupported reader requirement prevents older import");
    eprintln!("FUTURE_V3_TYPED_ERROR79 {error:?}");
    assert!(
        matches!(
            error,
            WritableResumeError::Resume(trogonai_harness_session::writable::SessionResumeError::Conversation(
                trogonai_harness_session::conversation_storage::ConversationStorageError::Metadata(
                    SessionMetadataError::UnsupportedSchema
                )
            ))
        ),
        "future conversation metadata retains its typed refusal: {error:?}"
    );
    assert_eq!(dir.names(), names);
    assert_eq!(sessions.names(), root_names);
    for (name, bytes, mode) in before {
        assert_eq!(dir.read(&name), bytes, "changed bytes of {name}");
        assert_eq!(dir.mode_of(&name), mode, "changed mode of {name}");
    }
}

/// `is_conversation_metadata` gates on `schema_version == 4` exactly, so a
/// conversation-shaped record claiming a newer schema is never classified as
/// conversation metadata during an ordinary resume: it falls through to the
/// legacy path and is refused there as a legacy record with an unsupported
/// schema, not as conversation metadata with one. The production entry point
/// that actually reaches `SessionMetadataError::UnsupportedSchema` is
/// `decode_session_metadata` called directly, which is what session listing
/// and subagent bootstrap do (`discovery.rs`, `store.rs`,
/// `subagent_control.rs`), so this test exercises that entry point rather
/// than the full resume path, which this fixture cannot reach the
/// conversation-metadata error through.
#[test]
fn conversation_metadata_written_under_a_newer_schema_is_refused() {
    let error = decode_session_metadata(CONVERSATION_V4_UNSUPPORTED_SCHEMA).expect_err("a newer schema is refused");

    assert_eq!(error, SessionMetadataError::UnsupportedSchema);
}

#[test]
fn a_legacy_background_command_turn_reads_back_as_its_historical_record_text() {
    let (home, sessions) = home();
    session_dir_with(&sessions, &[(MANIFEST_FILE, LEGACY_SNAPSHOT_BACKGROUND_COMMAND)]);
    let harness = Harness::new();

    let session = resumed(&home, &harness);

    let turns = session.state().history.turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(
        turns[0].user().expect("a user turn").text,
        "run the deploy script in the background"
    );
    assert_eq!(
        turns[0].assistant_text(),
        Some(
            "started it, watch the log\n[Historical command record: trogonai no longer owns or controls this process; former log=/work/repo/.trogonai/logs/deploy.log]"
        )
    );
}

#[derive(Clone, Copy, Debug)]
enum ManifestFailure93 {
    Unreadable,
    Oversized,
    InvalidUtf8,
    InvalidJson,
    MissingSchema,
    DuplicateSchema,
    DuplicateSchemaReversed,
    DuplicateNestedField,
}

impl ManifestFailure93 {
    fn all() -> [Self; 8] {
        [
            Self::Unreadable,
            Self::Oversized,
            Self::InvalidUtf8,
            Self::InvalidJson,
            Self::MissingSchema,
            Self::DuplicateSchema,
            Self::DuplicateSchemaReversed,
            Self::DuplicateNestedField,
        ]
    }

    fn install(self, dir: &MemoryPrivateDir) {
        let bytes = match self {
            Self::Unreadable => {
                dir.faults().fail_reads();
                return;
            }
            Self::Oversized => {
                let mut text = CONVERSATION_V4_UNSUPPORTED_SCHEMA.to_owned();
                text.push_str(&" ".repeat(trogonai_harness_session::session_metadata::MAX_SESSION_METADATA_BYTES));
                text.into_bytes()
            }
            Self::InvalidUtf8 => vec![0xff, 0xfe],
            Self::InvalidJson => b"{\"schema_version\":99,".to_vec(),
            Self::MissingSchema => b"{\"history\":[],\"history_len\":0}".to_vec(),
            Self::DuplicateSchema => b"{\"schema_version\":99,\"schema_version\":3}".to_vec(),
            Self::DuplicateSchemaReversed => b"{\"schema_version\":3,\"schema_version\":99}".to_vec(),
            Self::DuplicateNestedField => b"{\"schema_version\":3,\"extra\":{\"x\":1,\"x\":2}}".to_vec(),
        };
        dir.put_file(MANIFEST_FILE, bytes, Mode::PRIVATE_FILE);
    }

    fn check(self, error: &trogonai_harness_session::ConversationStorageError) {
        match self {
            Self::Unreadable => assert!(
                std::error::Error::source(error)
                    .and_then(|source| source.downcast_ref::<trogonai_harness_host::HostFailureError>())
                    .is_some(),
                "the typed host read failure must survive: {error:?}"
            ),
            Self::Oversized => assert_eq!(*error, Error::Metadata(SessionMetadataError::TooLarge)),
            Self::InvalidUtf8 => assert_eq!(*error, Error::InvalidMetadata),
            _ => assert_eq!(*error, Error::Metadata(SessionMetadataError::Invalid)),
        }
    }
}

fn assert_manifest_refusal93(failure: ManifestFailure93) {
    let (home, sessions, dir) = mixed_reader_fixture83(EVENT_LOG_V3_MANIFEST);
    let harness = Harness::new();
    let store = store_in(&home);
    let id = SessionId::new(SESSION).expect("the fixture id");
    failure.install(&dir);
    let before = installed_files83(&dir);
    let root_names = sessions.names();
    let private = PrivateStore::new(dir.clone());
    let probe = block_on(trogonai_harness_session::has_conversation_metadata(&private));
    let metadata = block_on(trogonai_harness_session::read_conversation_metadata(&private));
    let state = block_on(trogonai_harness_session::load_conversation_state_if_present(
        &private, &id,
    ));
    let read = block_on(store.load_read_only_detail(&id, &ResumeOptions::default(), &harness.host()));
    let admission = block_on(store.load_read_only_admission_detail(&id, &ResumeOptions::default(), &harness.host()));
    let storage = block_on(store.migrate_legacy_storage_only(
        &id,
        &trogonai_harness_session::store_types::MigrationOptions::default(),
        &harness.wait(),
        &harness.host(),
    ));
    let write = resume_result(&home, &harness);
    dir.faults().heal();
    eprintln!(
        "MANIFEST_BOUNDARY93 {failure:?} probe={probe:?} metadata={metadata:?} state_refused={} read_refused={} admission_refused={} storage_refused={} write_refused={}",
        state.is_err(),
        read.is_err(),
        admission.is_err(),
        storage.is_err(),
        write.is_err()
    );
    assert_installed_files83(&dir, &sessions, &before, &root_names);
    failure.check(&probe.expect_err("uncertainty cannot become false"));
    failure.check(&metadata.expect_err("uncertainty cannot become None"));
    failure.check(&state.expect_err("uncertainty cannot become absent state"));
    assert!(read.is_err());
    assert!(admission.is_err());
    if matches!(failure, ManifestFailure93::Unreadable) {
        for error in [
            read.as_ref().expect_err("read refused"),
            admission.as_ref().expect_err("admission refused"),
        ] {
            assert!(
                std::error::Error::source(error)
                    .and_then(|source| source.downcast_ref::<trogonai_harness_host::HostFailureError>())
                    .is_some(),
                "the read-only error retains the typed host failure: {error:?}"
            );
        }
    }
    for error in [
        storage.expect_err("no already-current success"),
        write.expect_err("no v3 fallback"),
    ] {
        let WritableResumeError::Conversation(error) = error else {
            panic!("unexpected boundary: {error:?}")
        };
        failure.check(&error);
    }
}

#[test]
fn unreadable_manifest_refuses_all_shared_public_admission_paths93() {
    assert_manifest_refusal93(ManifestFailure93::Unreadable);
}

#[test]
fn oversized_manifest_refuses_all_shared_public_admission_paths93() {
    assert_manifest_refusal93(ManifestFailure93::Oversized);
}

#[test]
fn invalid_utf8_manifest_refuses_all_shared_public_admission_paths93() {
    assert_manifest_refusal93(ManifestFailure93::InvalidUtf8);
}

#[test]
fn invalid_json_manifest_refuses_all_shared_public_admission_paths93() {
    assert_manifest_refusal93(ManifestFailure93::InvalidJson);
}

#[test]
fn missing_schema_manifest_refuses_all_shared_public_admission_paths93() {
    assert_manifest_refusal93(ManifestFailure93::MissingSchema);
}

#[test]
fn duplicate_schema_manifest_refuses_all_shared_public_admission_paths93() {
    assert_manifest_refusal93(ManifestFailure93::DuplicateSchema);
}

#[test]
fn reversed_duplicate_schema_manifest_refuses_all_shared_public_admission_paths93() {
    assert_manifest_refusal93(ManifestFailure93::DuplicateSchemaReversed);
}

#[test]
fn nested_duplicate_field_manifest_refuses_all_shared_public_admission_paths93() {
    assert_manifest_refusal93(ManifestFailure93::DuplicateNestedField);
}

#[test]
fn uncertain_manifests_refuse_held_admission_and_direct_import_without_effects93() {
    for failure in ManifestFailure93::all() {
        for direct_import in [false, true] {
            let (home, sessions, dir) = mixed_reader_fixture83(EVENT_LOG_V3_MANIFEST);
            let harness = Harness::new();
            let store = store_in(&home);
            let id = SessionId::new(SESSION).expect("the fixture id");
            let import = block_on(load_schema_v3_read_only(dir.as_ref(), &id)).expect("independently valid v3");
            if direct_import {
                let writable = block_on(store.root().open_writable_session_dir(
                    &id,
                    Duration::from_millis(2000),
                    &harness.host(),
                ))
                .expect("writer ownership");
                failure.install(&dir);
                let before = installed_files83(&dir);
                let names = sessions.names();
                let result = block_on(trogonai_harness_session::migrate_schema_v3_locked(
                    import,
                    writable,
                    store.root().display_root(),
                    &harness.entropy,
                    &harness.tracer,
                ));
                dir.faults().heal();
                eprintln!("DIRECT_BOUNDARY93 {failure:?} refused={}", result.is_err());
                assert_installed_files83(&dir, &sessions, &before, &names);
                failure.check(&result.expect_err("no import staging before a readable current requirement"));
            } else {
                let admission = block_on(store.root().admit_resume_view(&id, &harness.host()))
                    .expect("admitted while the original v3 was readable");
                failure.install(&dir);
                let before = installed_files83(&dir);
                let names = sessions.names();
                let result = block_on(store.resume_admitted_for_write(
                    admission,
                    &id,
                    &ResumeOptions::default(),
                    &NoImageRepair,
                    &harness.wait(),
                    &harness.host(),
                ));
                dir.faults().heal();
                eprintln!("HELD_BOUNDARY93 {failure:?} refused={}", result.is_err());
                assert_installed_files83(&dir, &sessions, &before, &names);
                let WritableResumeError::Conversation(error) =
                    result.expect_err("held ownership does not grant reader support")
                else {
                    panic!("unexpected held boundary")
                };
                failure.check(&error);
            }
        }
    }
}

#[test]
fn uncertain_manifests_refuse_interrupted_import_before_repair_or_cleanup93() {
    for failure in ManifestFailure93::all() {
        for current_events in [false, true] {
            let (home, sessions, dir) = mixed_reader_fixture83(EVENT_LOG_V3_MANIFEST);
            dir.put_file(
                "events.v3.backup",
                EVENT_LOG_V3_EVENTS.as_bytes().to_vec(),
                Mode::PRIVATE_FILE,
            );
            dir.put_file(
                "session.v3.backup",
                EVENT_LOG_V3_MANIFEST.as_bytes().to_vec(),
                Mode::PRIVATE_FILE,
            );
            dir.put_file("events.v4.tmp", b"unpublished archive".to_vec(), Mode::PRIVATE_FILE);
            if !current_events {
                remove_manifest_or_events93(&dir, EVENTS_FILE);
            }
            failure.install(&dir);
            let before = installed_files83(&dir);
            let names = sessions.names();
            let result = resume_result(&home, &Harness::new());
            dir.faults().heal();
            eprintln!(
                "RECOVERY_BOUNDARY93 {failure:?} current_events={current_events} refused={}",
                result.is_err()
            );
            assert_installed_files83(&dir, &sessions, &before, &names);
            let WritableResumeError::Conversation(error) = result.expect_err("no uncertain recovery") else {
                panic!("unexpected recovery boundary")
            };
            failure.check(&error);
        }
    }
}

fn remove_manifest_or_events93(dir: &MemoryPrivateDir, name: &str) {
    block_on(trogonai_harness_host::PrivateDirHandle::remove_child(
        dir,
        &trogonai_harness_host::private_state::LeafName::new(name).expect("a fixture leaf"),
    ))
    .expect("remove only the named fixture leaf");
}

#[test]
fn absent_and_stale_supported_v3_projections_still_recover_publicly93() {
    for absent in [true, false] {
        let mut stale: serde_json::Value = serde_json::from_str(EVENT_LOG_V3_MANIFEST).expect("the v3 projection");
        stale["history_len"] = 0.into();
        stale["event_log_bytes"] = 1.into();
        let text = serde_json::to_string(&stale).expect("a readable stale projection");
        let (home, sessions, dir) = mixed_reader_fixture83(&text);
        if absent {
            remove_manifest_or_events93(&dir, MANIFEST_FILE);
        }
        let before = installed_files83(&dir);
        let names = sessions.names();
        let harness = Harness::new();
        let id = SessionId::new(SESSION).expect("the fixture id");
        let private = PrivateStore::new(dir.clone());
        assert!(
            !block_on(trogonai_harness_session::has_conversation_metadata(&private))
                .expect("absence or supported older schema")
        );
        assert!(
            block_on(trogonai_harness_session::read_conversation_metadata(&private))
                .expect("not a conversation manifest")
                .is_none()
        );
        assert!(
            block_on(trogonai_harness_session::load_conversation_state_if_present(
                &private, &id
            ))
            .expect("not a conversation state")
            .is_none()
        );
        let store = store_in(&home);
        let read = block_on(store.load_read_only_detail(&id, &ResumeOptions::default(), &harness.host()))
            .expect("watermark owns read-only recovery");
        assert_eq!(
            assistant_texts(read.state.history.turns()),
            vec![Some("it says the session resumed"), Some("the second turn is here too")]
        );
        block_on(store.migrate_legacy_storage_only(
            &id,
            &trogonai_harness_session::store_types::MigrationOptions::default(),
            &harness.wait(),
            &harness.host(),
        ))
        .expect("supported v3 remains current for storage-only admission");
        assert_installed_files83(&dir, &sessions, &before, &names);
        let session = resumed(&home, &harness);
        assert_eq!(
            assistant_texts(session.state().history.turns()),
            vec![Some("it says the session resumed"), Some("the second turn is here too")]
        );
    }
}

#[test]
fn supported_legacy_snapshots_keep_their_own_read_size_contract93() {
    for fixture in [LEGACY_SNAPSHOT_V1, LEGACY_SNAPSHOT_V2] {
        let mut text = fixture.to_owned();
        text.push_str(&" ".repeat(trogonai_harness_session::session_metadata::MAX_SESSION_METADATA_BYTES));
        let (home, sessions) = home();
        session_dir_with(&sessions, &[(MANIFEST_FILE, &text)]);
        let dir = sessions.dir(SESSION).expect("the legacy directory");
        let private = PrivateStore::new(dir.clone());
        assert!(
            !block_on(trogonai_harness_session::has_conversation_metadata(&private))
                .expect("a valid large legacy snapshot is classified")
        );
        assert!(
            block_on(trogonai_harness_session::read_conversation_metadata(&private))
                .expect("legacy is readable but not conversation metadata")
                .is_none()
        );
        let harness = Harness::new();
        let store = store_in(&home);
        let id = SessionId::new(SESSION).expect("the fixture id");
        for allow_large_legacy in [false, true] {
            let options = ResumeOptions {
                allow_large_legacy,
                ..ResumeOptions::default()
            };
            let detail = block_on(store.load_read_only_detail(&id, &options, &harness.host()))
                .expect("metadata's cap does not become the snapshot cap");
            assert_eq!(detail.state.history.turns().len(), 2);
        }
        assert_eq!(dir.read(MANIFEST_FILE).as_deref(), Some(text.as_bytes()));
        let session = resumed(&home, &harness);
        assert_eq!(session.state().history.turns().len(), 2);
    }
}

#[test]
fn current_seven_admission_remains_readable_and_storage_only_is_inert93() {
    let (home, sessions, _dir) = mixed_reader_fixture83(EVENT_LOG_V3_MANIFEST);
    let harness = Harness::new();
    let session = resumed(&home, &harness);
    drop(session);
    let dir = sessions.dir(SESSION).expect("the current directory");
    let private = PrivateStore::new(dir.clone());
    assert_eq!(
        block_on(trogonai_harness_session::read_conversation_metadata(&private))
            .expect("current metadata")
            .expect("present metadata")
            .schema_version,
        7
    );
    let before = installed_files83(&dir);
    let names = sessions.names();
    let store = store_in(&home);
    let id = SessionId::new(SESSION).expect("the fixture id");
    let read = block_on(store.load_read_only_detail(&id, &ResumeOptions::default(), &harness.host()))
        .expect("current read-only load");
    assert_eq!(read.state.history.turns().len(), 2);
    block_on(store.migrate_legacy_storage_only(
        &id,
        &trogonai_harness_session::store_types::MigrationOptions::default(),
        &harness.wait(),
        &harness.host(),
    ))
    .expect("current storage-only admission");
    assert_installed_files83(&dir, &sessions, &before, &names);
    assert_eq!(resumed(&home, &harness).state().history.turns().len(), 2);
}

fn expected_old_import_state133(model: &str) -> trogonai_harness_session::durable_state::DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new(SESSION).expect("fixture identity"),
        WorkspaceRoot::new(ROOT).expect("fixture workspace"),
        UnixMillis::new(1_700_000_000_000),
        DurableSessionPreferences {
            provider: None,
            model: ModelId::new(model).expect("fixture model"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
            service_tier: ServiceTierPreference::Off,
        },
    );
    state.updated_at = UnixMillis::new(1_700_000_060_000);
    state.conversation_language = ConversationLanguage::new("en").expect("fixture language");
    state.history = DurableHistory::new(
        [
            ("what does the log say", "it says the session resumed"),
            ("and the second turn", "the second turn is here too"),
        ]
        .into_iter()
        .map(|(user, assistant)| {
            HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(user), assistant)))
        })
        .collect(),
    );
    state.total_input_tokens = 120;
    state.total_output_tokens = 45;
    state
}

#[test]
fn older_supported_reader_metadata_recovers_known_legacy_import_artifacts133() {
    for version in [4, 5, 6] {
        for current_events in [false, true] {
            let (home, sessions, dir) = mixed_reader_fixture83(EVENT_LOG_V3_MANIFEST);
            let harness = Harness::new();
            assert_eq!(CONVERSATION_V4_MANIFEST.matches("\"schema_version\":4").count(), 1);
            // Higher supported reader requirements must retain the old recovery path for this unchanged v4 payload.
            let metadata =
                CONVERSATION_V4_MANIFEST.replacen("\"schema_version\":4", &format!("\"schema_version\":{version}"), 1);
            dir.put_file(MANIFEST_FILE, metadata.into_bytes(), Mode::PRIVATE_FILE);
            dir.put_file(
                EVENTS_FILE,
                CONVERSATION_V4_EVENTS.as_bytes().to_vec(),
                Mode::PRIVATE_FILE,
            );
            // This spent allocation is a permitted legacy counter gap, not new publication authority.
            dir.put_file("component-publication-instance.json", b"1".to_vec(), Mode::PRIVATE_FILE);
            assert!(dir.read("recovery.json").is_none());
            for (name, bytes) in [
                ("events.v3.backup", EVENT_LOG_V3_EVENTS.as_bytes()),
                ("session.v3.backup", EVENT_LOG_V3_MANIFEST.as_bytes()),
                ("events.v4.tmp", b"unpublished archive".as_slice()),
            ] {
                dir.put_file(name, bytes.to_vec(), Mode::PRIVATE_FILE);
            }
            if !current_events {
                remove_manifest_or_events93(&dir, EVENTS_FILE);
            }
            let mut expected = expected_old_import_state133("gpt-5");
            if current_events {
                expected.total_input_tokens = 0;
                expected.total_output_tokens = 0;
            }
            for _ in 0..2 {
                let session = resumed(&home, &harness);
                assert_eq!(
                    session.state(),
                    &expected,
                    "all state survives supported old-reader recovery"
                );
                drop(session);
                assert_eq!(
                    dir.read("component-publication-instance.json").as_deref(),
                    Some(if current_events {
                        b"1".as_slice()
                    } else {
                        b"2".as_slice()
                    }),
                    "old recovery preserves a spent allocation and never reuses its generation",
                );
                let metadata = block_on(trogonai_harness_session::read_conversation_metadata(
                    &PrivateStore::new(dir.clone()),
                ))
                .expect("supported metadata")
                .expect("present metadata");
                if current_events {
                    assert!(metadata.schema_version >= version && metadata.schema_version <= 7);
                    assert_eq!(
                        dir.read(EVENTS_FILE).as_deref(),
                        Some(CONVERSATION_V4_EVENTS.as_bytes())
                    );
                } else {
                    assert_eq!(metadata.schema_version, 7);
                }
                for name in [
                    "events.v3.backup",
                    "session.v3.backup",
                    "events.v4.tmp",
                    "conversation-import.v7.json",
                    "metadata.import-v7.preimage",
                    "permissions.import-v7.preimage",
                    "recovery.import-v7.preimage",
                    "control.import-v7.write",
                ] {
                    assert!(
                        !dir.names().iter().any(|entry| entry == name),
                        "finished recovery removes {name}"
                    );
                }
            }
            let reopened = block_on(store_in(&home).load_read_only(
                &SessionId::new(SESSION).unwrap(),
                &ResumeOptions::default(),
                &harness.host(),
            ))
            .expect("cold public read");
            assert_eq!(reopened, expected);
            assert!(sessions.dir(SESSION).is_some());
        }
    }
}

#[test]
fn current_seven_metadata_refuses_unwitnessed_old_import_artifacts133() {
    for current_events in [false, true] {
        let (home, sessions, dir) = mixed_reader_fixture83(EVENT_LOG_V3_MANIFEST);
        let harness = Harness::new();
        drop(resumed(&home, &harness));
        let live_events = dir.read(EVENTS_FILE).expect("published archive");
        assert_eq!(
            decode_session_metadata(&String::from_utf8(dir.read(MANIFEST_FILE).unwrap()).unwrap())
                .unwrap()
                .schema_version,
            7
        );
        for (name, text) in [
            (AUTHORITY_FILE, EVENT_LOG_V3_AUTHORITY),
            (CHECKPOINT_FILE, EVENT_LOG_V3_CHECKPOINT),
            (WATERMARK_NAME, EVENT_LOG_V3_WATERMARK),
            ("events.v3.backup", EVENT_LOG_V3_EVENTS),
            ("session.v3.backup", EVENT_LOG_V3_MANIFEST),
            ("events.v4.tmp", "unpublished archive"),
        ] {
            dir.put_file(name, text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
        }
        if !current_events {
            remove_manifest_or_events93(&dir, EVENTS_FILE);
            let committed_recovery: serde_json::Value =
                serde_json::from_slice(&dir.read("recovery.json").expect("committed recovery")).unwrap();
            assert_eq!(committed_recovery["component_generation"], "instance-1");
            remove_manifest_or_events93(&dir, "recovery.json");
        }
        assert_eq!(
            dir.read("component-publication-instance.json").as_deref(),
            Some(b"1".as_slice())
        );
        let before = installed_files83(&dir);
        let roots = sessions.names();
        let error = resume_result(&home, &harness).expect_err("current7 cannot adopt unwitnessed old recovery");
        assert!(
            matches!(
                error,
                WritableResumeError::Conversation(
                    trogonai_harness_session::conversation_storage::ConversationStorageError::MigrationIncomplete
                )
            ),
            "actual error: {error:?}"
        );
        assert_installed_files83(&dir, &sessions, &before, &roots);
        if current_events {
            assert_eq!(dir.read(EVENTS_FILE), Some(live_events));
        }
        for name in ["events.v3.backup", "session.v3.backup", "events.v4.tmp"] {
            assert!(dir.names().iter().any(|entry| entry == name), "refusal retains {name}");
        }
    }
}
#[test]
fn malformed_schema_boundaries_cannot_select_older_authority93() {
    for raw in [
        "0",
        "-9223372036854775808",
        "{}",
        "\"\"",
        "1e100",
        "18446744073709551616",
    ] {
        let text = CONVERSATION_V4_UNSUPPORTED_SCHEMA.replacen(
            "\"schema_version\":99",
            &format!("\"schema_version\":{raw}"),
            1,
        );
        assert_ne!(text, CONVERSATION_V4_UNSUPPORTED_SCHEMA);
        let expected = if raw == "0" {
            assert_eq!(
                decode_session_metadata(&text),
                Err(SessionMetadataError::UnsupportedSchema)
            );
            SessionMetadataError::UnsupportedSchema
        } else {
            SessionMetadataError::Invalid
        };
        let (home, sessions, dir) = mixed_reader_fixture83(&text);
        let before = installed_files83(&dir);
        let names = sessions.names();
        let result = resume_result(&home, &Harness::new());
        assert_installed_files83(&dir, &sessions, &before, &names);
        assert!(
            matches!(
                result,
                Err(WritableResumeError::Resume(
                    trogonai_harness_session::writable::SessionResumeError::Conversation(
                        trogonai_harness_session::ConversationStorageError::Metadata(
                            actual
                        )
                    )
                )) if actual == expected
            ),
            "no fabricated schema support for {raw}: {result:?}"
        );
    }
}

#[test]
fn supported_current_metadata_cannot_restore_an_unknown_or_uncertain_backup93() {
    let mut oversized = CONVERSATION_V4_UNSUPPORTED_SCHEMA.as_bytes().to_vec();
    oversized.extend(std::iter::repeat_n(
        b' ',
        trogonai_harness_session::session_metadata::MAX_SESSION_METADATA_BYTES,
    ));
    for backup in [
        CONVERSATION_V4_UNSUPPORTED_SCHEMA.as_bytes().to_vec(),
        LEGACY_SNAPSHOT_UNSUPPORTED_SCHEMA.as_bytes().to_vec(),
        vec![0xff],
        b"{\"schema_version\":99,".to_vec(),
        b"{\"schema_version\":99,\"schema_version\":3}".to_vec(),
        oversized,
    ] {
        let (home, sessions, dir) = mixed_reader_fixture83(EVENT_LOG_V3_MANIFEST);
        let harness = Harness::new();
        drop(resumed(&home, &harness));
        dir.put_file(
            "events.v3.backup",
            EVENT_LOG_V3_EVENTS.as_bytes().to_vec(),
            Mode::PRIVATE_FILE,
        );
        dir.put_file("session.v3.backup", backup, Mode::PRIVATE_FILE);
        dir.put_file("events.v4.tmp", b"unpublished archive".to_vec(), Mode::PRIVATE_FILE);
        remove_manifest_or_events93(&dir, EVENTS_FILE);
        for name in [
            trogonai_harness_session::log_markers::SESSION_LOCK_FILE,
            trogonai_harness_session::log_markers::COMMIT_LOCK_FILE,
        ] {
            dir.put_file(name, Vec::new(), Mode::PRIVATE_FILE);
        }
        let before = installed_files83(&dir);
        let names = sessions.names();
        let result = resume_result(&home, &harness);
        eprintln!("BACKUP_ADMISSION93 refused={}", result.is_err());
        assert_installed_files83(&dir, &sessions, &before, &names);
        assert!(
            result.is_err(),
            "current7 does not authorize restoring unknown backup bytes"
        );
    }
}

#[path = "format_compatibility/legacy_capacity119_tests.rs"]
mod legacy_capacity119_tests;

#[path = "format_compatibility/source_continuity130_tests.rs"]
mod source_continuity130_tests;

#[path = "format_compatibility/external_original130_tests.rs"]
mod external_original130_tests;

#[test]
fn raw_commit_recovers_the_supported_old_import_before_current_state_admission() {
    fn interrupted() -> (Arc<MemoryPrivateDir>, Arc<MemoryPrivateDir>) {
        let (home, _sessions, dir) = mixed_reader_fixture83(EVENT_LOG_V3_MANIFEST);
        dir.put_file(
            MANIFEST_FILE,
            CONVERSATION_V4_MANIFEST.as_bytes().to_vec(),
            Mode::PRIVATE_FILE,
        );
        dir.put_file("component-publication-instance.json", b"1".to_vec(), Mode::PRIVATE_FILE);
        for (name, bytes) in [
            ("events.v3.backup", EVENT_LOG_V3_EVENTS.as_bytes()),
            ("session.v3.backup", EVENT_LOG_V3_MANIFEST.as_bytes()),
            ("events.v4.tmp", b"unpublished archive".as_slice()),
        ] {
            dir.put_file(name, bytes.to_vec(), Mode::PRIVATE_FILE);
        }
        remove_manifest_or_events93(&dir, EVENTS_FILE);
        assert!(dir.read(EVENTS_FILE).is_none());
        assert_eq!(
            dir.read("events.v3.backup").as_deref(),
            Some(EVENT_LOG_V3_EVENTS.as_bytes())
        );
        (home, dir)
    }

    fn raw(home: &Arc<MemoryPrivateDir>, harness: &Harness) -> NativeEmbedSessionStore {
        NativeEmbedSessionStore::new(
            store_in(home),
            harness.clock.clone(),
            harness.timer.clone(),
            harness.cancel.clone(),
            harness.tracer.clone(),
        )
    }

    let harness = Harness::new();
    let id = SessionId::new(SESSION).unwrap();
    let (control_home, _) = interrupted();
    let control = resumed(&control_home, &harness);
    assert_eq!(control.state(), &expected_old_import_state133("gpt-5"));
    drop(control);
    let expected = block_on(raw(&control_home, &harness).load_encoded(&id))
        .expect("the supported wider recovery produced readable raw state")
        .expect("the fixture session exists");
    assert!(expected.value.len() < trogonai_harness_session::store_types::MAX_SESSION_BYTES);

    let (home, dir) = interrupted();
    let adapter = raw(&home, &harness);
    let actual = block_on(adapter.commit_encoded(&expected.value, Some(&expected.revision)));
    assert!(
        actual.is_ok(),
        "raw update must retain supported old-import recovery: {actual:?}"
    );
    let reopened = block_on(raw(&home, &harness).load_encoded(&id))
        .expect("fresh raw reopen after recovery and replacement")
        .expect("the session remains present");
    assert_eq!(reopened.value, expected.value);
    assert_eq!(reopened.revision, actual.unwrap());
    assert!(dir.read(EVENTS_FILE).is_some());
    for name in ["events.v3.backup", "session.v3.backup", "events.v4.tmp"] {
        assert!(dir.read(name).is_none(), "successful recovery cleans {name}");
    }
}
