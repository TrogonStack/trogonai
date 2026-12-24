use std::num::NonZeroU16;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::config::{EffortName, ReasoningEffort};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ConversationLanguage, ModelId};

use crate::durable_state::DurableSessionPreferences;
use crate::event_log_session::write_event_log_session;
use crate::layout::WorkspaceRoot;
use crate::loaded_writable::SessionUpdate;
use crate::log::{CrashPoints, managed_leaf};
use crate::log_markers::{
    AUTHORITY_INTENT_FILE, AuthorityIntent, AuthorityKind, CleanupReport, DecodedWatermark, EVENTS_FILE, MANIFEST_FILE,
    PUBLICATION_INTENT_FILE, compaction_temp_name, watermark_name,
};
use crate::read_boundary::ReadBoundaryError;
use crate::replay::CommitPosition;
use crate::resume_view::Capture;
use crate::writable::cleanup::sweep_event_log;

use super::*;

/// An identifier made of one repeated byte.
fn named(seed: u8) -> EventIdentifier {
    EventIdentifier::from_bytes([seed; EventIdentifier::BYTES])
}

/// A source that hands out a different identifier every time it is asked.
struct Counting(AtomicU8);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        let next = self.0.fetch_add(1, Ordering::Relaxed);
        bytes.fill(next);
    }
}

/// Something watching that stops the run at one named point.
struct StopsAt(Boundary);

impl CrashPoints for StopsAt {
    fn at(&self, point: Boundary) -> Result<(), InterruptedError> {
        if point == self.0 {
            return Err(InterruptedError(point));
        }
        Ok(())
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: FixedTimer,
    entropy: Counting,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer,
            entropy: Counting(AtomicU8::new(1)),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: &self.timer,
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

fn root(home: &Arc<MemoryPrivateDir>, mode: OpenMode) -> SessionsRoot {
    block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", mode)).expect("a root under a fresh home")
}

fn state() -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new("s1").expect("a static session id"),
        WorkspaceRoot::new("/w").expect("an absolute workspace root"),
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

fn options(crash_points: Arc<dyn CrashPoints>) -> Options {
    Options {
        crash_points,
        ..Options::default()
    }
}

fn start_conversation(
    root: &SessionsRoot,
    harness: &Harness,
    options: &Options,
) -> Result<crate::loaded_writable::LoadedWritableSession, SessionStartError> {
    block_on(root.start_conversation_session(state(), options, &harness.host()))
}

/// A session an older runtime stored as an event log, and where that log ends.
fn event_log(root: &SessionsRoot, harness: &Harness) -> (PrivateStore, CommitPosition) {
    let sessions = root.require_writable().expect("a writable root");
    let store = block_on(sessions.child(&LeafName::from_static("s1"))).expect("a session directory");
    let position = block_on(write_event_log_session(&store, &state(), &harness.entropy));
    (store, position)
}

/// The same session, held for writing.
fn held_event_log(root: &SessionsRoot, harness: &Harness) -> (WritableSessionDir, CommitPosition) {
    let (_, position) = event_log(root, harness);
    let held = block_on(root.open_writable_session_dir(&state().id, Duration::ZERO, &harness.host()))
        .expect("nobody else holds the session");
    (held, position)
}

fn names(dir: &dyn PrivateDirHandle) -> Vec<String> {
    let mut names: Vec<String> = block_on(dir.children())
        .expect("the directory answered")
        .into_iter()
        .map(|name| name.as_str().to_owned())
        .collect();
    names.sort();
    names
}

fn read(dir: &dyn PrivateDirHandle, name: &str) -> Vec<u8> {
    let leaf = LeafName::new(name).expect("a plain name");
    let file = block_on(dir.open_child_file(&leaf))
        .expect("the directory answered")
        .expect("the file is there");
    block_on(file.read_all(usize::MAX)).expect("the file reads")
}

#[test]
fn a_name_that_already_holds_a_session_is_never_written_over() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let first = start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a session");
    let before = read(first.log().store().handle().as_ref(), EVENTS_FILE);

    let again = start_conversation(&root, &harness, &options(Arc::new(NoWatcher)));

    assert_eq!(again.err(), Some(SessionStartError::AlreadyExists));
    assert_eq!(
        read(first.log().store().handle().as_ref(), EVENTS_FILE),
        before,
        "the log that was there is the log that is there"
    );
}

#[test]
fn a_root_opened_to_be_read_may_not_start_a_session() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    root(&home, OpenMode::Writable);
    let reader = root(&home, OpenMode::ReadOnly);
    let harness = Harness::new();

    let started = start_conversation(&reader, &harness, &options(Arc::new(NoWatcher)));

    assert_eq!(started.err(), Some(SessionStartError::StoreUnavailable));
}

#[test]
fn a_conversation_session_stopped_at_the_last_moment_before_publish_is_still_not_there_to_find() {
    // This stops at the latest possible instant before the publish: the
    // session has been built and synced completely under its hidden staging
    // name, and the one thing left to do is the exclusive rename that gives
    // it its real name. The wrong answer this rejects is a published leaf
    // visible with a half-written session behind it. The retry below, over
    // the same name and the same `open_child_dir` call that just answered
    // `None`, proves the check does answer "found" once a publish completes.
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();

    let started = start_conversation(
        &root,
        &harness,
        &options(Arc::new(StopsAt(Boundary::BeforeStagedSessionPublish))),
    );

    assert_eq!(
        started.err(),
        Some(SessionStartError::Interrupted(InterruptedError(
            Boundary::BeforeStagedSessionPublish
        )))
    );
    let sessions = Arc::clone(root.require_writable().expect("a writable root").handle());
    let leaf = LeafName::new("s1").expect("a plain name");
    let found = block_on(sessions.open_child_dir(&leaf)).expect("the directory answered");
    assert!(
        found.is_none(),
        "a fully built, fully synced session is still not there under its real name until \
             the rename that publishes it actually happens"
    );
    let mut staging_names = names(sessions.as_ref())
        .into_iter()
        .filter(|name| name.starts_with("creating+"));
    assert!(
        staging_names.next().is_some(),
        "the build itself did happen, under the hidden staging name, so this is a session \
             that stayed unpublished rather than one that was never built"
    );

    // The positive anchor: retry the same start, uninterrupted, over the
    // same harness and the same leaf that was just confirmed absent.
    let resumed = start_conversation(&root, &harness, &options(Arc::new(NoWatcher)));
    assert!(
        resumed.is_ok(),
        "an uninterrupted retry over the same name publishes cleanly"
    );
    let published = block_on(sessions.open_child_dir(&leaf)).expect("the directory answered");
    assert!(
        published.is_some(),
        "a completed publish is observable under the real name once the rename actually runs"
    );
}

#[derive(Debug)]
struct NeverAskedSettings;

#[async_trait::async_trait]
impl crate::migration::MigrationSettings for NeverAskedSettings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        unreachable!(
            "the only entry on disk is a frozen staging directory, which a lister must \
                 pass over before it ever reads a workspace's migration preferences"
        )
    }
}

#[test]
fn a_lister_scanning_the_sessions_root_while_a_publish_is_frozen_does_not_see_the_staging_name() {
    // Reading the filter in `listing::scan` and `doctor::inspect` shows
    // both reject a `creating+` name because `SessionId::new` refuses any
    // byte outside letters, digits, `.`, `_` and `-`. That is a claim
    // about code that exists. This is the separate claim that the filter
    // runs: a real build is frozen at the last instant before publish, so
    // the staging directory is genuinely, presently on disk, and the real
    // lister is run against the very same root at that instant rather
    // than read by inspection afterward.
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let harness = Harness::new();
    let store = crate::store::SessionStore::new(
        root(&home, OpenMode::Writable),
        WorkspaceRoot::new("/w").expect("an absolute workspace root"),
        Arc::new(NeverAskedSettings),
    );

    let started = block_on(store.root().start_conversation_session(
        state(),
        &options(Arc::new(StopsAt(Boundary::BeforeStagedSessionPublish))),
        &harness.host(),
    ));
    assert_eq!(
        started.err(),
        Some(SessionStartError::Interrupted(InterruptedError(
            Boundary::BeforeStagedSessionPublish
        )))
    );

    let sessions = Arc::clone(store.root().require_writable().expect("a writable root").handle());
    assert!(
        names(sessions.as_ref())
            .iter()
            .any(|name| name.starts_with("creating+")),
        "setup: the frozen build must actually be sitting on disk under its staging name, \
             or this test would prove nothing by the lister's silence about it"
    );

    let scan = block_on(crate::listing::scan(
        &store,
        crate::discovery::DiscoveryMode::ReadOnlyList,
        &harness.host(),
    ));
    assert!(
        scan.summaries.is_empty(),
        "a lister scanning the sessions root at the exact instant a publish is frozen must \
             not report the staging directory as a session: {:?}",
        scan.summaries
    );
    assert_eq!(
        scan.skipped_invalid, 0,
        "the staging name is not a session that failed to read; it is not a session at all, \
             so it must be passed over in silence rather than counted as broken"
    );
}

#[test]
fn a_parent_sync_that_fails_after_publish_is_indeterminate_over_a_session_already_there() {
    let harness = Harness::new();
    let measuring_home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let measuring_root = root(&measuring_home, OpenMode::Writable);
    start_conversation(&measuring_root, &harness, &options(Arc::new(NoWatcher)))
        .expect("a session, to learn how many directory syncs a clean start makes");
    let last_sync = measuring_home.faults().dir_syncs();

    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.faults().fail_dir_sync_at(last_sync);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();

    let started = start_conversation(&root, &harness, &options(Arc::new(NoWatcher)));

    assert_eq!(started.err(), Some(SessionStartError::Indeterminate));
    let sessions = Arc::clone(root.require_writable().expect("a writable root").handle());
    let leaf = LeafName::new("s1").expect("a plain name");
    let dir = block_on(sessions.open_child_dir(&leaf))
        .expect("the directory answered")
        .expect("the session is already published even though its durability could not be confirmed");
    assert!(
        names(dir.as_ref()).contains(&MANIFEST_FILE.to_owned()),
        "what was written before the failed sync is still there to read"
    );
}

#[test]
fn a_session_read_back_is_the_session_that_was_started() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let started = start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a session");
    let position = started.position();
    drop(started);

    let resumed = block_on(root.resume_conversation_for_write(
        &SessionId::new("s1").expect("a static session id"),
        &options(Arc::new(NoWatcher)),
        &harness.host(),
    ))
    .expect("the session is still there and nobody else holds it");

    assert_eq!(
        resumed.position().through_event_log_bytes,
        position.through_event_log_bytes
    );
    assert_eq!(resumed.state().id, state().id);
    assert_eq!(resumed.state().workspace_root, state().workspace_root);
    assert!(!resumed.freshly_started());
}

#[test]
fn a_resumed_conversation_can_name_itself_after_an_unusable_first_prompt() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut session =
        start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a conversation session");
    let id = SessionId::new("s1").expect("a static session id");

    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: ConversationLanguage::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("   \n\t"), "reply"))),
        }),
        101,
        &harness.tracer,
    ))
    .expect("the unusable prompt is committed");
    assert_eq!(block_on(session.conversation_title()).expect("title can be read"), None);
    drop(session);

    let mut resumed = block_on(root.resume_conversation_for_write(&id, &options(Arc::new(NoWatcher)), &harness.host()))
        .expect("the same conversation resumes");
    block_on(resumed.append_event(
        SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: ConversationLanguage::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("Name the session from this useful prompt"),
                "reply",
            ))),
        }),
        102,
        &harness.tracer,
    ))
    .expect("the useful prompt is committed");

    assert_eq!(
        block_on(resumed.conversation_title())
            .expect("title can be read")
            .as_deref(),
        Some("Name the session from this useful prompt")
    );
    let display = block_on(crate::display_metadata::DisplayMetadata::read_sidecar_or_fallback(
        resumed.store(),
    ))
    .expect("the display sidecar can be read");
    assert!(display.has_usable_title());
    assert_eq!(display.title(), "Name the session from this useful prompt");
    block_on(resumed.append_event(
        SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: ConversationLanguage::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("A later prompt must not replace the title"),
                "reply",
            ))),
        }),
        103,
        &harness.tracer,
    ))
    .expect("the later prompt is committed");
    assert_eq!(
        block_on(resumed.conversation_title())
            .expect("title can be read")
            .as_deref(),
        Some("Name the session from this useful prompt")
    );
}

#[test]
fn a_user_authored_conversation_title_survives_later_prompts() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut session =
        start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a conversation session");
    block_on(session.rename_conversation("A title chosen by the user")).expect("the user title is stored");

    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: ConversationLanguage::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("A prompt that would otherwise become the title"),
                "reply",
            ))),
        }),
        101,
        &harness.tracer,
    ))
    .expect("the prompt is committed");

    assert_eq!(
        block_on(session.conversation_title())
            .expect("title can be read")
            .as_deref(),
        Some("A title chosen by the user")
    );
}

#[test]
fn a_user_authored_fallback_title_survives_resume_and_later_prompts() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut session =
        start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a conversation session");
    block_on(session.rename_conversation(crate::store_types::FALLBACK_TITLE))
        .expect("the user-selected fallback title is stored");
    drop(session);

    let mut resumed = block_on(root.resume_conversation_for_write(
        &SessionId::new("s1").expect("a static session id"),
        &options(Arc::new(NoWatcher)),
        &harness.host(),
    ))
    .expect("the same conversation resumes");
    block_on(resumed.append_event(
        SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: ConversationLanguage::new("en").expect("a language tag"),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("A later useful prompt"),
                "reply",
            ))),
        }),
        101,
        &harness.tracer,
    ))
    .expect("the later prompt is committed");

    assert_eq!(
        block_on(resumed.conversation_title())
            .expect("title can be read")
            .as_deref(),
        Some(crate::store_types::FALLBACK_TITLE)
    );
    assert_eq!(
        block_on(resumed.conversation_title_metadata())
            .expect("title origin can be read")
            .1,
        Some(crate::session_metadata::TitleOrigin::User)
    );
}

#[test]
fn an_unknown_legacy_fallback_title_survives_resume_and_later_prompts() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut session =
        start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a conversation session");
    block_on(session.rename_conversation(crate::store_types::FALLBACK_TITLE)).expect("a fallback title is stored");
    let mut legacy_metadata = block_on(crate::conversation_storage::read_conversation_metadata(session.store()))
        .expect("the metadata can be read")
        .expect("metadata exists");
    legacy_metadata.title_origin = None;
    let legacy_bytes = crate::session_metadata::encode_session_metadata(&legacy_metadata)
        .expect("metadata without provenance can be encoded");
    block_on(session.store().replace(
        &crate::log::managed_leaf(crate::log_markers::MANIFEST_FILE).expect("the manifest name is valid"),
        legacy_bytes.as_bytes(),
    ))
    .expect("legacy metadata is installed");
    drop(session);

    let mut resumed = block_on(root.resume_conversation_for_write(
        &SessionId::new("s1").expect("a static session id"),
        &options(Arc::new(NoWatcher)),
        &harness.host(),
    ))
    .expect("the same conversation resumes");
    block_on(resumed.append_event(
        SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: ConversationLanguage::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("A later useful prompt"),
                "reply",
            ))),
        }),
        101,
        &harness.tracer,
    ))
    .expect("the prompt is committed");

    assert_eq!(
        block_on(resumed.conversation_title())
            .expect("title can be read")
            .as_deref(),
        Some(crate::store_types::FALLBACK_TITLE)
    );
    assert_eq!(
        block_on(resumed.conversation_title_metadata())
            .expect("title provenance can be read")
            .1,
        None
    );
}

#[test]
fn a_derived_title_equal_to_the_fallback_is_kept_as_a_real_title() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut session =
        start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a conversation session");
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: ConversationLanguage::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new(crate::store_types::FALLBACK_TITLE),
                "reply",
            ))),
        }),
        101,
        &harness.tracer,
    ))
    .expect("the fallback-text prompt commits");
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: ConversationLanguage::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("A later prompt must not replace a valid derived title"),
                "reply",
            ))),
        }),
        102,
        &harness.tracer,
    ))
    .expect("the later prompt commits");

    assert_eq!(
        block_on(session.conversation_title())
            .expect("title can be read")
            .as_deref(),
        Some(crate::store_types::FALLBACK_TITLE)
    );
    assert_eq!(
        block_on(session.conversation_title_metadata())
            .expect("title origin can be read")
            .1,
        Some(crate::session_metadata::TitleOrigin::Derived)
    );
}

#[test]
fn generated_title_origin_protects_the_title_from_later_prompts() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let mut session =
        start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a conversation session");
    block_on(session.rename_generated_conversation("A generated title")).expect("generated title can be recorded");
    block_on(session.append_event(
        SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: ConversationLanguage::new("en").expect("a language tag"),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn: HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
                UserTurn::new("A later useful prompt"),
                "reply",
            ))),
        }),
        101,
        &harness.tracer,
    ))
    .expect("the later prompt commits");

    assert_eq!(
        block_on(session.conversation_title())
            .expect("title can be read")
            .as_deref(),
        Some("A generated title")
    );
    assert_eq!(
        block_on(session.conversation_title_metadata())
            .expect("title origin can be read")
            .1,
        Some(crate::session_metadata::TitleOrigin::Generated)
    );
}

#[test]
fn a_session_another_run_holds_is_not_handed_over() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let _held = start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a session");

    let second = block_on(root.resume_conversation_for_write(
        &SessionId::new("s1").expect("a static session id"),
        &options(Arc::new(NoWatcher)),
        &harness.host(),
    ));

    assert_eq!(second.err(), Some(SessionResumeError::Lock(SessionLockError::Busy)));
}

#[test]
fn a_name_no_session_was_ever_started_under_cannot_be_taken_up() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();

    let resumed = block_on(root.resume_conversation_for_write(
        &SessionId::new("nobody").expect("a static session id"),
        &options(Arc::new(NoWatcher)),
        &harness.host(),
    ));

    assert_eq!(
        resumed.err(),
        Some(SessionResumeError::Open(SessionOpenError::NotFound))
    );
}

#[test]
fn a_log_shorter_than_its_watermark_is_not_a_session() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let (store, position) = event_log(&root, &harness);
    let dir = Arc::clone(store.handle());
    let leaf = LeafName::new(EVENTS_FILE).expect("a plain name");
    let mut log = block_on(dir.open_existing_child_file(&leaf))
        .expect("the directory answered")
        .expect("the log is there");
    block_on(log.set_length(position.through_event_log_bytes.get() - 1)).expect("the log shortens");

    let resumed = block_on(root.load_read_only(
        &state().id,
        &Options::default(),
        harness.clock.as_ref(),
        &harness.timer,
        &harness.cancel,
    ));

    assert_eq!(
        resumed.err(),
        Some(ReadBoundaryError::Marker(MarkerError::InvalidFormat))
    );
}

#[test]
fn what_a_reader_takes_is_where_the_log_stood() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let writer = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let (_, position) = event_log(&writer, &harness);
    let reader = root(&home, OpenMode::ReadOnly);

    let boundary = block_on(reader.capture_read_boundary(
        &SessionId::new("s1").expect("a static session id"),
        &Options::default(),
        harness.clock.as_ref(),
        &harness.timer,
        &harness.cancel,
    ))
    .expect("a session nobody is committing reads");

    assert_eq!(boundary.position(), position);
    assert_eq!(boundary.log().len() as u64, position.through_event_log_bytes.get());
    assert_eq!(boundary.session_id().as_str(), "s1");
}

#[test]
fn a_reader_gets_the_same_session_a_writer_would() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let writer = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    event_log(&writer, &harness);
    let written = state();
    let reader = root(&home, OpenMode::ReadOnly);

    let read_back = block_on(reader.load_read_only(
        &SessionId::new("s1").expect("a static session id"),
        &Options::default(),
        harness.clock.as_ref(),
        &harness.timer,
        &harness.cancel,
    ))
    .expect("a session reads back");

    assert_eq!(read_back.id, written.id);
    assert_eq!(read_back.workspace_root, written.workspace_root);
    assert_eq!(read_back.preferences, written.preferences);
}

#[test]
fn a_reader_may_not_read_past_a_commit_that_is_being_published() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let writer = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let (store, position) = event_log(&writer, &harness);
    block_on(
        store.replace(
            &managed_leaf(AUTHORITY_INTENT_FILE).expect("a plain name"),
            AuthorityIntent {
                session_id: SessionId::new("s1").expect("a static session id"),
                operation_id: named(0x51),
                kind: AuthorityKind::SessionCreate,
                authority_id: named(0x52),
                prior: None,
                proposed: position,
            }
            .encode()
            .expect("a plain intent encodes")
            .as_bytes(),
        ),
    )
    .expect("the directory takes the intent");
    let reader = root(&home, OpenMode::ReadOnly);

    let boundary = block_on(reader.capture_read_boundary(
        &SessionId::new("s1").expect("a static session id"),
        &Options::default(),
        harness.clock.as_ref(),
        &harness.timer,
        &harness.cancel,
    ));

    assert_eq!(
        boundary.err(),
        Some(ReadBoundaryError::Marker(MarkerError::AuthorityBoundaryUnavailable))
    );
}

#[test]
fn a_session_nobody_has_resumed_yet_has_no_screen_to_paint_first() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let started = start_conversation(&root, &harness, &options(Arc::new(NoWatcher))).expect("a session");
    let position = started.position();
    drop(started);

    let admission =
        block_on(root.admit_resume_view(&SessionId::new("s1").expect("a static session id"), &harness.host()))
            .expect("the session is there and nobody holds it");

    assert_eq!(admission.session_id().as_str(), "s1");
    assert_eq!(admission.view(), &LoadOutcome::Missing);
    let resumed = block_on(crate::loaded_writable::open_conversation_writable_session(
        admission.into_writable(),
        200,
        &harness.entropy,
        &harness.tracer,
    ))
    .expect("an admission opens the session it admitted");
    assert_eq!(
        resumed.position().through_event_log_bytes,
        position.through_event_log_bytes
    );
}

/// Nothing watching, spelled here so a test may name the other one.
#[test]
fn a_cached_screen_is_the_one_the_next_run_is_offered() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let settings = options(Arc::new(NoWatcher));
    let session = start_conversation(&root, &harness, &settings).expect("a session");
    let capture = Capture {
        terminal_rows: NonZeroU16::new(24).expect("a screen has rows"),
        terminal_cols: NonZeroU16::new(80).expect("a screen has columns"),
        complete: true,
    };

    block_on(session.write_resume_view(capture, "hello".to_owned()))
        .expect("a screen trogonai would repaint is cached");
    drop(session);

    let admission =
        block_on(root.admit_resume_view(&SessionId::new("s1").expect("a static session id"), &harness.host()))
            .expect("the session is there and nobody holds it");
    let LoadOutcome::Exact(view) = admission.view() else {
        panic!("the cached screen was taken at the boundary being resumed from");
    };
    assert_eq!(view.text, "hello");
    assert_eq!(view.capture, capture);
}

#[test]
fn a_session_with_no_hold_beside_its_log_says_so_rather_than_guessing() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let settings = options(Arc::new(NoWatcher));
    let mut session = start_conversation(&root, &harness, &settings).expect("a session");

    assert_eq!(
        session.child_capability().expect_err("nothing was installed"),
        ChildCapabilityUnavailableError
    );
}

fn put(session: &WritableSessionDir, name: &str, bytes: &[u8]) {
    let leaf = LeafName::new(name).expect("a plain name");
    block_on(session.store().replace(&leaf, bytes)).expect("the directory took the file");
}

fn other_generation() -> EventIdentifier {
    EventIdentifier::from_bytes([0xab; 16])
}

fn a_watermark_for(session: &WritableSessionDir, position: CommitPosition, generation: EventIdentifier) -> Vec<u8> {
    DecodedWatermark {
        session_id: session.session_id().clone(),
        position: CommitPosition {
            log_generation: generation,
            ..position
        },
    }
    .encode()
    .expect("a watermark encodes")
    .into_bytes()
}

fn sweep(session: &WritableSessionDir, harness: &Harness) -> CleanupReport {
    block_on(sweep_event_log(session, &Options::default(), &harness.host())).expect("the directory was swept")
}

#[test]
fn a_watermark_a_run_that_is_over_left_behind_is_swept_up() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let (session, position) = held_event_log(&root, &harness);

    let stale = watermark_name(other_generation());
    let bytes = a_watermark_for(&session, position, other_generation());
    put(&session, &stale, &bytes);

    let report = sweep(&session, &harness);

    assert_eq!(report.removed, 1);
    let dir = Arc::clone(session.store().handle());
    assert!(!names(dir.as_ref()).contains(&stale));
}

#[test]
fn a_file_from_the_run_the_log_is_on_is_never_swept_up() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let (session, position) = held_event_log(&root, &harness);

    let live = watermark_name(position.log_generation);
    let report = sweep(&session, &harness);

    assert_eq!(report.removed, 0);
    assert_eq!(report.ignored, 1);
    let dir = Arc::clone(session.store().handle());
    assert!(names(dir.as_ref()).contains(&live));
}

#[test]
fn a_leftover_that_does_not_read_back_is_left_where_it_is() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let (session, _) = held_event_log(&root, &harness);

    let stale = watermark_name(other_generation());
    put(&session, &stale, b"not a watermark\n");

    let report = sweep(&session, &harness);

    assert_eq!(report.removed, 0);
    let dir = Arc::clone(session.store().handle());
    assert!(names(dir.as_ref()).contains(&stale));
}

#[test]
fn a_directory_whose_publication_does_not_read_back_is_not_swept() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let (session, position) = held_event_log(&root, &harness);

    let stale = watermark_name(other_generation());
    let bytes = a_watermark_for(&session, position, other_generation());
    put(&session, &stale, &bytes);
    put(&session, PUBLICATION_INTENT_FILE, b"half said");

    let refused = block_on(sweep_event_log(&session, &Options::default(), &harness.host()));

    assert!(
        matches!(refused, Err(SessionResumeError::Publication(_))),
        "{refused:?}"
    );
    let dir = Arc::clone(session.store().handle());
    assert!(names(dir.as_ref()).contains(&stale));
}

#[test]
fn a_compaction_that_wrote_the_whole_log_out_can_still_be_picked_up() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let (session, position) = held_event_log(&root, &harness);
    let dir = Arc::clone(session.store().handle());

    let whole = read(dir.as_ref(), EVENTS_FILE);
    put(&session, &compaction_temp_name(position.log_generation), &whole);

    assert!(
        block_on(crate::writable::cleanup::has_validated_compaction_temp(
            dir.as_ref(),
            session.session_id()
        ))
        .expect("the directory answered")
    );
}

#[test]
fn a_compaction_that_stopped_partway_cannot_be_picked_up() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let (session, position) = held_event_log(&root, &harness);
    let dir = Arc::clone(session.store().handle());

    let mut half = read(dir.as_ref(), EVENTS_FILE);
    half.truncate(half.len() / 2);
    put(&session, &compaction_temp_name(position.log_generation), &half);

    assert!(
        !block_on(crate::writable::cleanup::has_validated_compaction_temp(
            dir.as_ref(),
            session.session_id()
        ))
        .expect("the directory answered")
    );
}

struct NoWatcher;

impl CrashPoints for NoWatcher {}

/// Counts the host's directory syncs as a start passes its staging points.
struct StagingSyncs {
    home: Arc<MemoryPrivateDir>,
    before_lock: Mutex<Option<u32>>,
    before_publish: Mutex<Option<u32>>,
}

impl StagingSyncs {
    fn on(home: &Arc<MemoryPrivateDir>) -> Arc<Self> {
        Arc::new(Self {
            home: Arc::clone(home),
            before_lock: Mutex::new(None),
            before_publish: Mutex::new(None),
        })
    }

    /// Directory syncs made from the staging directory's creation to its publish.
    fn while_staging(&self) -> u32 {
        let lock = self
            .before_lock
            .lock()
            .expect("nothing panics holding this")
            .expect("staged");
        let publish = self
            .before_publish
            .lock()
            .expect("nothing panics holding this")
            .expect("published");
        publish - lock
    }
}

impl CrashPoints for StagingSyncs {
    fn at(&self, point: Boundary) -> Result<(), InterruptedError> {
        let slot = match point {
            Boundary::BeforeStagedSessionLock => &self.before_lock,
            Boundary::BeforeStagedSessionPublish => &self.before_publish,
            _ => return Ok(()),
        };
        *slot.lock().expect("nothing panics holding this") = Some(self.home.faults().dir_syncs());
        Ok(())
    }
}

#[test]
fn a_staged_session_syncs_its_directory_once_before_publishing_it() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let root = root(&home, OpenMode::Writable);
    let harness = Harness::new();
    let syncs = StagingSyncs::on(&home);
    let options = options(Arc::clone(&syncs) as Arc<dyn CrashPoints>);

    start_conversation(&root, &harness, &options).expect("a conversation session");

    assert_eq!(
        syncs.while_staging(),
        1,
        "nothing reads a staging directory before it is published, so the names written into \
             it need one sync just before the rename rather than one each"
    );
}

#[test]
fn a_staged_session_whose_one_sync_fails_is_never_published() {
    let measuring_home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let syncs = StagingSyncs::on(&measuring_home);
    start_conversation(
        &root(&measuring_home, OpenMode::Writable),
        &Harness::new(),
        &options(Arc::clone(&syncs) as Arc<dyn CrashPoints>),
    )
    .expect("a session, to learn which directory sync is the staging one");
    let staging_sync = syncs
        .before_publish
        .lock()
        .expect("nothing panics holding this")
        .expect("published");

    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.faults().fail_dir_sync_at(staging_sync);
    let root = root(&home, OpenMode::Writable);

    let started = start_conversation(&root, &Harness::new(), &options(Arc::new(NoWatcher)));

    assert_eq!(started.err(), Some(SessionStartError::Failed));
    let sessions = Arc::clone(root.require_writable().expect("a writable root").handle());
    assert!(
        !names(sessions.as_ref())
            .iter()
            .any(|name| name == "s1" || name.starts_with("creating+")),
        "a session whose names could not be made durable is neither published nor left staged: {:?}",
        names(sessions.as_ref())
    );
}

/// A home on the real filesystem, taken away again when the test is over.
struct NativeHome(std::path::PathBuf);

impl NativeHome {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("trogonai-session-{name}-{}", std::process::id()));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&path)
            .expect("a writable temporary directory");
        Self(path.canonicalize().expect("the home was just created"))
    }
}

impl Drop for NativeHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_file_beside_a_started_session_s_log_moves_up_into_the_session() {
    let scratch = NativeHome::new("move-into-started");
    let homes: [(&str, Arc<dyn PrivateDirHandle>); 2] = [
        ("memory", MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR)),
        (
            "native",
            trogonai_harness_host_native::open_private_dir(&scratch.0).expect("the home is a plain directory"),
        ),
    ];

    for (host, home) in homes {
        let root = block_on(SessionsRoot::from_home(home.as_ref(), &scratch.0, OpenMode::Writable))
            .expect("a root under a fresh home");
        let session = start_conversation(&root, &Harness::new(), &options(Arc::new(NoWatcher))).expect("a fresh name");
        let leaf = LeafName::from_static("record.json");
        let beside = block_on(session.store().child(&LeafName::from_static("beside"))).expect("a child directory");
        block_on(beside.replace(&leaf, b"{}")).expect("the child is writable");

        let moved = block_on(
            beside
                .handle()
                .rename_child_into(&leaf, session.store().handle().as_ref(), &leaf),
        );

        assert_eq!(moved, Ok(()), "{host}: the session's own directory is this host's");
        assert_eq!(read(session.store().handle().as_ref(), "record.json"), b"{}", "{host}");
    }
}
