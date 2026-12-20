use crate::durable_state::DurableSessionState;
use std::cell::RefCell;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;
use trogonai_harness_types::service_tier::{ServiceTierPreference, ServiceTierSelection};

use futures_executor::block_on;
use trogonai_harness_host::PrivateDirHandle;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, Timer};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use crate::event_log::EventIdentifier;
use crate::log::{Boundary, CrashPoints, InterruptedError, Options};
use crate::log_markers::{AUTHORITY_INTENT_FILE, AuthorityIntent, AuthorityKind, MANIFEST_FILE, OpenMode};
use crate::replay::CommitPosition;
use crate::root::SessionsRoot;
use crate::start::{start_legacy_event_log_session, start_writable_session};

use super::*;

const SNAPSHOT: &str = r#"{"schema_version":2,"id":"s2","workspace_root":"/kept","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":7,"total_output_tokens":3}"#;

struct StopAt(Boundary);

impl CrashPoints for StopAt {
    fn at(&self, point: Boundary) -> Result<(), InterruptedError> {
        if point == self.0 {
            return Err(InterruptedError(point));
        }
        Ok(())
    }
}

fn stopping_at(point: Boundary) -> ResumeOptions {
    ResumeOptions {
        log: Options {
            crash_points: Arc::new(StopAt(point)),
            ..Options::default()
        },
        ..ResumeOptions::default()
    }
}

fn legacy(sessions: &Arc<MemoryPrivateDir>) -> Arc<MemoryPrivateDir> {
    let dir = sessions.put_dir("s2", Mode::PRIVATE_DIR);
    dir.put_file(MANIFEST_FILE, SNAPSHOT.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    dir
}

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

#[derive(Default)]
struct Recorder {
    captured: RefCell<Vec<String>>,
    discarded: RefCell<Vec<String>>,
}

#[async_trait(?Send)]
impl LegacyImageRepair for Recorder {
    async fn capture(
        &self,
        images_dir: &Path,
        _attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        self.captured
            .borrow_mut()
            .push(images_dir.to_string_lossy().into_owned());
        Err(SnapshotUnavailableError)
    }

    async fn discard(&self, path: &str) {
        self.discarded.borrow_mut().push(path.to_owned());
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    ticks: FixedClock,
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
            clock: Arc::new(clock.clone()),
            ticks: clock,
            timer: Arc::new(timer),
            entropy: NoEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn advance(&self, by: Duration) {
        self.ticks.advance(by);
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

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("r-model").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn state(id: &str) -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new(id).expect("a session id"),
        workspace(),
        UnixMillis::new(100),
        preferences(),
    )
}

fn home() -> (Arc<MemoryPrivateDir>, Arc<MemoryPrivateDir>) {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    (home, sessions)
}

fn store_in(home: &Arc<MemoryPrivateDir>, root: &str) -> SessionStore {
    let sessions = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable))
        .expect("a root under a fresh home");
    SessionStore::new(
        sessions,
        WorkspaceRoot::new(root).expect("an absolute root"),
        Arc::new(Settings),
    )
}

fn started(store: &SessionStore, harness: &Harness, id: &str) {
    let session = block_on(start_writable_session(
        store,
        state(id),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a fresh session");
    drop(session);
}

/// An event-log session, which only sessions an older runtime wrote still use.
///
/// That runtime also named it as its project's latest, so the fixture does too.
fn started_event_log(store: &SessionStore, harness: &Harness, id: &str) {
    let session = block_on(start_legacy_event_log_session(
        store,
        state(id),
        &Options::default(),
        &harness.host(),
    ))
    .expect("a fresh session");
    block_on(crate::latest_publish::publish_latest_pointer(
        store,
        session.state(),
        crate::summary_scan::initial_index_effect(session.state()),
        &harness.wait(),
    ))
    .expect("the pointer the older runtime left");
    drop(session);
}

#[test]
fn a_session_started_here_is_the_one_a_resume_by_name_opens() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started(&store, &harness, "s1");
    let repair = Recorder::default();

    let session = block_on(store.resume_for_write(
        &SessionId::new("s1").expect("a session id"),
        &ResumeOptions::default(),
        &repair,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("the session that was started");

    assert_eq!(session.state().id.as_str(), "s1");
    assert_eq!(session.state().workspace_root.as_str(), "/projects/trogonai");
    assert!(
        repair.captured.borrow().is_empty(),
        "a session with no images has nothing to put anywhere"
    );
}

#[test]
fn a_session_found_in_another_project_is_moved_into_this_one() {
    let (home, _sessions) = home();
    let harness = Harness::new();
    started(&store_in(&home, "/projects/trogonai"), &harness, "s1");
    let elsewhere = store_in(&home, "/projects/other");
    let repair = Recorder::default();

    let session = block_on(elsewhere.resume_for_write(
        &SessionId::new("s1").expect("a session id"),
        &ResumeOptions::default(),
        &repair,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("a session that moved");

    assert_eq!(session.state().workspace_root.as_str(), "/projects/other");
}

#[test]
fn a_resume_that_will_not_move_a_session_refuses_one_from_elsewhere() {
    let (home, _sessions) = home();
    let harness = Harness::new();
    started(&store_in(&home, "/projects/trogonai"), &harness, "s1");
    let elsewhere = store_in(&home, "/projects/other");

    let refused = block_on(elsewhere.resume_exact_for_write(
        &SessionId::new("s1").expect("a session id"),
        Rebind::Refused,
        &ResumeOptions::default(),
        &harness.wait(),
        &Recorder::default(),
        &harness.host(),
    ));

    assert!(matches!(refused, Err(WritableResumeError::TargetChanged)));
}

#[test]
fn a_snapshot_written_by_an_older_trogonai_is_carried_over_on_the_way_in() {
    let (home, sessions) = home();
    legacy(&sessions);
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    let repair = Recorder::default();

    let session = block_on(store.resume_for_write(
        &SessionId::new("s2").expect("a session id"),
        &ResumeOptions::default(),
        &repair,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("a carried-over session");

    assert_eq!(session.state().total_input_tokens, 7);
    assert!(
        session.migration_source().is_some(),
        "a session that was carried over says where it came from"
    );
    assert_eq!(
        session.state().workspace_root.as_str(),
        "/projects/trogonai",
        "the project it was carried over into is the one it was asked for in"
    );
}

#[test]
fn a_name_no_session_answers_to_is_refused() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    let repair = Recorder::default();

    let refused = block_on(store.resume_for_write(
        &SessionId::new("nobody").expect("a session id"),
        &ResumeOptions::default(),
        &repair,
        &harness.wait(),
        &harness.host(),
    ));

    assert!(matches!(refused, Err(WritableResumeError::Open(_))));
}

#[test]
fn a_carry_over_stopped_before_it_landed_is_done_again_on_the_way_in() {
    let (home, sessions) = home();
    legacy(&sessions);
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    let repair = Recorder::default();
    let id = SessionId::new("s2").expect("a session id");

    let carried = block_on(store.resume_for_write(
        &id,
        &ResumeOptions::default(),
        &repair,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("the session carried over");

    assert_eq!(carried.state().total_input_tokens, 7);
    assert!(
        carried.migration_source().is_some(),
        "the carry-over says where it came from"
    );
    drop(carried);

    let again = block_on(store.resume_for_write(
        &id,
        &ResumeOptions::default(),
        &repair,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("the session that was already carried over");

    assert_eq!(again.state().id, id);
}

#[test]
fn a_carry_over_that_landed_before_it_was_written_down_is_taken_up_as_it_is() {
    let (home, sessions) = home();
    let dir = legacy(&sessions);
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    let repair = Recorder::default();
    let id = SessionId::new("s2").expect("a session id");

    let carried = block_on(store.resume_for_write(
        &id,
        &ResumeOptions::default(),
        &repair,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("the session that had already been carried over");

    assert_eq!(carried.state().total_input_tokens, 7);
    assert_eq!(carried.state().workspace_root.as_str(), "/projects/trogonai");
    assert!(
        dir.read(AUTHORITY_INTENT_FILE).is_none(),
        "a carry-over through the conversation shape leaves no authority fence"
    );
}

#[test]
fn a_session_create_fence_an_older_trogonai_left_standing_is_recognized_and_refused() {
    let (home, sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started_event_log(&store, &harness, "s1");

    // An older runtime fenced native creation the same way it fenced a
    // migration: this intent, seen once before with a legacy prior, is
    // what a crash between writing it and sweeping it up would leave
    // standing beside an otherwise complete directory. Nothing here
    // creates that state anymore, but a directory an older runtime already
    // left this way still has to be read.
    let dir = sessions.dir("s1").expect("the session directory just made");
    let stray = AuthorityIntent {
        session_id: SessionId::new("s1").expect("a session id"),
        operation_id: EventIdentifier::generate(&NoEntropy),
        kind: AuthorityKind::SessionCreate,
        authority_id: EventIdentifier::generate(&NoEntropy),
        prior: None,
        proposed: CommitPosition {
            log_generation: EventIdentifier::generate(&NoEntropy),
            through_seq: NonZeroU64::MIN,
            through_event_id: EventIdentifier::generate(&NoEntropy),
            through_event_log_bytes: NonZeroU64::MIN,
        },
    };
    dir.put_file(
        AUTHORITY_INTENT_FILE,
        stray.encode().expect("a fence within the size limit"),
        Mode::PRIVATE_FILE,
    );

    let refused = block_on(store.resume_for_write(
        &SessionId::new("s1").expect("a session id"),
        &ResumeOptions::default(),
        &Recorder::default(),
        &harness.wait(),
        &harness.host(),
    ));

    assert!(matches!(
        refused,
        Err(WritableResumeError::AuthorityBoundaryUnavailable)
    ));
}

fn latest(store: &SessionStore, harness: &Harness) -> Result<LoadedWritableSession, WritableResumeError> {
    block_on(store.resume_target_for_write(
        &ResumeTarget::Last,
        &ResumeOptions::default(),
        &Recorder::default(),
        &harness.wait(),
        &harness.host(),
    ))
}

#[test]
fn the_session_this_project_was_last_in_is_the_one_a_latest_resume_opens() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started(&store, &harness, "s1");
    harness.advance(Duration::from_millis(50));
    started(&store, &harness, "s2");

    let session = latest(&store, &harness).expect("the session this project was last in");

    assert_eq!(session.state().id.as_str(), "s2");
}

#[test]
fn a_session_copied_back_into_place_is_still_the_one_a_latest_resume_opens() {
    let (home, sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started(&store, &harness, "s1");
    harness.advance(Duration::from_millis(50));
    started(&store, &harness, "s2");
    drop(latest(&store, &harness).expect("the session this project was last in"));

    let source = sessions.dir("s2").expect("the session");
    let copied: Vec<_> = source
        .names()
        .into_iter()
        .filter_map(|name| source.read(&name).map(|bytes| (name, bytes)))
        .collect();
    block_on(sessions.remove_child_tree(&LeafName::new("s2").expect("a name"))).expect("removed");
    let restored = sessions.put_dir("s2", Mode::PRIVATE_DIR);
    for (name, bytes) in copied {
        restored.put_file(&name, bytes, Mode::PRIVATE_FILE);
    }

    let session = latest(&store, &harness).expect("the restored session");

    assert_eq!(session.state().id.as_str(), "s2");
}

#[test]
fn a_project_that_has_never_had_a_session_has_none_to_go_back_to() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();

    let refused = latest(&store, &harness).expect_err("there is nothing to go back to");

    assert!(matches!(refused, WritableResumeError::NoSavedSessions));
    assert_eq!(refused.name(), "NoSavedSessions");
}

#[test]
fn a_pointer_naming_a_session_that_is_gone_sends_the_resume_looking() {
    let (home, sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started(&store, &harness, "s1");
    harness.advance(Duration::from_millis(50));
    started(&store, &harness, "s2");
    block_on(sessions.remove_child_tree(&leaf("s2"))).expect("the session that was there");

    let session = latest(&store, &harness).expect("the session that is still there");

    assert_eq!(
        session.state().id.as_str(),
        "s1",
        "a pointer naming nothing is answered by walking the directories"
    );
}

#[test]
fn a_session_written_in_another_project_is_not_this_one_to_go_back_to() {
    let (home, sessions) = home();
    legacy(&sessions);
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();

    let refused = latest(&store, &harness).expect_err("that session belongs somewhere else");

    assert!(matches!(refused, WritableResumeError::NoSavedSessions));
}

#[test]
fn a_run_that_cannot_get_past_the_barrier_is_told_so() {
    let (home, sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    sessions.put_file(LATEST_SESSIONS_LOCK_FILE, Vec::new(), Mode::PRIVATE_FILE);
    sessions.hold_lock(LATEST_SESSIONS_LOCK_FILE);

    let refused = latest(&store, &harness).expect_err("somebody else is at the barrier");

    assert!(matches!(refused, WritableResumeError::Barrier(SessionLockError::Busy)));
}

#[test]
fn finding_the_barrier_held_is_a_moment_a_run_can_be_stopped_at() {
    let (home, sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    sessions.put_file(LATEST_SESSIONS_LOCK_FILE, Vec::new(), Mode::PRIVATE_FILE);
    sessions.hold_lock(LATEST_SESSIONS_LOCK_FILE);

    let stopped = block_on(store.resume_target_for_write(
        &ResumeTarget::Last,
        &stopping_at(Boundary::LatestBarrierContended),
        &Recorder::default(),
        &harness.wait(),
        &harness.host(),
    ))
    .expect_err("the run was stopped where the barrier was found held");

    assert!(matches!(
        stopped,
        WritableResumeError::Resume(SessionResumeError::Interrupted(InterruptedError(
            Boundary::LatestBarrierContended
        )))
    ));
}

#[test]
fn an_admission_for_another_session_is_not_taken_up_as_the_one_asked_for() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started_event_log(&store, &harness, "s1");

    let admission = block_on(store.admit_resume_view(&ResumeTarget::Last, &harness.host()))
        .expect("the session this project was last in")
        .expect("there is a session to admit");
    assert_eq!(admission.session_id().as_str(), "s1");

    let refused = block_on(store.resume_admitted_for_write(
        admission,
        &SessionId::new("s2").expect("a session id"),
        &ResumeOptions::default(),
        &Recorder::default(),
        &harness.wait(),
        &harness.host(),
    ))
    .expect_err("that is not the session the caller painted");

    assert!(matches!(refused, WritableResumeError::TargetChanged));
}

#[test]
fn a_project_with_no_pointer_has_no_admission_for_its_last_session() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();

    let admitted = block_on(store.admit_resume_view(&ResumeTarget::Last, &harness.host()))
        .expect("nothing to go back to is not a failure");

    assert!(admitted.is_none());
}

#[test]
fn an_admitted_session_is_taken_up_where_it_was_left() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started_event_log(&store, &harness, "s1");
    let id = SessionId::new("s1").expect("a session id");

    let admission = block_on(store.admit_resume_view(&ResumeTarget::Id(id.clone()), &harness.host()))
        .expect("the session that is there")
        .expect("a session that is there is admitted");

    let session = block_on(store.resume_admitted_for_write(
        admission,
        &id,
        &ResumeOptions::default(),
        &Recorder::default(),
        &harness.wait(),
        &harness.host(),
    ))
    .expect("the session that was admitted");

    assert_eq!(session.state().id, id);
}

#[test]
fn an_event_log_session_an_older_runtime_left_is_resumed_with_its_history() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    let mut session = block_on(start_legacy_event_log_session(
        &store,
        state("s1"),
        &Options::default(),
        &harness.host(),
    ))
    .expect("a session in the event-log format");
    block_on(session.append_event(
        crate::event_log::Event::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
            conversation_language: session.state().conversation_language.clone(),
            total_input_tokens: 2,
            total_output_tokens: 3,
            work_id: None,
            turn: trogonai_harness_types::HistoryTurn::Assistant(Box::new(
                trogonai_harness_types::history::AssistantHistoryTurn::new(
                    trogonai_harness_types::execution::UserTurn::new("what was said"),
                    "what came back",
                ),
            )),
        }),
        UnixMillis::new(200),
        crate::log::FailedTailDisposition::RetryExpectedTail,
        &Options::default(),
        &harness.host(),
    ))
    .expect("a turn the older runtime committed");
    block_on(crate::latest_publish::publish_latest_pointer(
        &store,
        session.state(),
        crate::summary_scan::initial_index_effect(session.state()),
        &harness.wait(),
    ))
    .expect("the pointer the older runtime left");
    drop(session);

    let resumed = latest(&store, &harness).expect("the session this project was last in");

    assert_eq!(resumed.state().id.as_str(), "s1");
    assert_eq!(resumed.state().history.len(), 1);
    assert_eq!(resumed.state().total_input_tokens, 2);
    assert_eq!(resumed.state().total_output_tokens, 3);
    drop(resumed);
    let again = latest(&store, &harness).expect("the session, now in the conversation format");
    assert_eq!(again.state().history.len(), 1);
}

#[test]
fn a_session_in_the_conversation_format_is_admitted_with_no_screen_and_taken_up() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started(&store, &harness, "s1");
    let id = SessionId::new("s1").expect("a session id");

    let admission = block_on(store.admit_resume_view(&ResumeTarget::Last, &harness.host()))
        .expect("the session this project was last in")
        .expect("there is a session to admit");
    assert_eq!(admission.session_id(), &id);
    assert!(matches!(admission.view(), crate::resume_view::LoadOutcome::Missing));

    let session = block_on(store.resume_admitted_for_write(
        admission,
        &id,
        &ResumeOptions::default(),
        &Recorder::default(),
        &harness.wait(),
        &harness.host(),
    ))
    .expect("the session that was admitted");

    assert_eq!(session.state().id, id);
}

fn painted() -> crate::resume_view::Capture {
    crate::resume_view::Capture {
        terminal_rows: std::num::NonZeroU16::new(24).expect("a terminal has rows"),
        terminal_cols: std::num::NonZeroU16::new(80).expect("a terminal has columns"),
        complete: true,
    }
}

#[test]
fn a_conversation_session_is_admitted_with_the_screen_it_cached() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    let session = block_on(start_writable_session(
        &store,
        state("s1"),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a fresh session");
    let native = crate::NativeWritableSession::from_conversation(session);
    block_on(native.write_resume_view(painted(), "hello".to_owned())).expect("the screen is cached");
    drop(native);

    let admission = block_on(store.admit_resume_view(&ResumeTarget::Last, &harness.host()))
        .expect("the session this project was last in")
        .expect("there is a session to admit");

    assert!(matches!(
        admission.view(),
        crate::resume_view::LoadOutcome::Exact(view) if view.text == "hello" && view.capture == painted()
    ));
}

#[test]
fn a_conversation_log_written_again_refuses_the_screen_cached_before() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    let mut session = block_on(start_writable_session(
        &store,
        state("s1"),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a fresh session");
    block_on(session.write_resume_view(painted(), "hello".to_owned())).expect("the screen is cached");
    let rewritten = session.state().clone();
    block_on(session.commit_durable_state_replacement(rewritten, 2_000)).expect("the log is written again");
    assert!(session.resume_view_stale());
    drop(session);

    let admission = block_on(store.admit_resume_view(&ResumeTarget::Last, &harness.host()))
        .expect("the session this project was last in")
        .expect("there is a session to admit");

    assert!(matches!(admission.view(), crate::resume_view::LoadOutcome::Stale));
}

#[test]
fn a_session_written_by_an_older_trogonai_is_carried_over_without_being_handed_back() {
    let (home, sessions) = home();
    legacy(&sessions);
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();

    let carried = block_on(store.migrate_legacy_storage_only(
        &SessionId::new("s2").expect("a session id"),
        &MigrationOptions::default(),
        &harness.wait(),
        &harness.host(),
    ))
    .expect("a carried-over session");

    assert_eq!(carried.status, SessionMigrationStatus::Migrated);
    assert_eq!(carried.source_schema_version, 2);
    assert_eq!(carried.source_bytes, SNAPSHOT.len() as u64);
}

#[test]
fn a_session_this_trogonai_already_writes_is_left_where_it_is() {
    let (home, _sessions) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started(&store, &harness, "s1");

    let looked_at = block_on(store.migrate_legacy_storage_only(
        &SessionId::new("s1").expect("a session id"),
        &MigrationOptions::default(),
        &harness.wait(),
        &harness.host(),
    ))
    .expect("a session that needed nothing");

    assert_eq!(looked_at.status, SessionMigrationStatus::AlreadyCurrent);
    assert_eq!(looked_at.source_schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(looked_at.source_bytes, 0);
}

#[test]
fn a_carry_over_stopped_partway_is_finished_by_a_storage_only_migration() {
    let (home, sessions) = home();
    let dir = legacy(&sessions);
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    let id = SessionId::new("s2").expect("a session id");

    block_on(store.resume_for_write(
        &id,
        &ResumeOptions::default(),
        &Recorder::default(),
        &harness.wait(),
        &harness.host(),
    ))
    .expect("the carry-over finished");
    assert!(
        dir.read(AUTHORITY_INTENT_FILE).is_none(),
        "the conversation import leaves no authority fence behind"
    );

    let finished = block_on(store.migrate_legacy_storage_only(
        &id,
        &MigrationOptions::default(),
        &harness.wait(),
        &harness.host(),
    ))
    .expect("a session that needed nothing");

    assert_eq!(finished.status, SessionMigrationStatus::AlreadyCurrent);
    assert_eq!(finished.source_schema_version, CURRENT_SCHEMA_VERSION);
}

fn leaf(name: &str) -> trogonai_harness_host::private_state::LeafName {
    LeafName::new(name).expect("a name the test chose itself")
}
#[test]
fn ultrafast_resume_uses_process_overrides_without_persisting_them() {
    for baseline in [ServiceTierPreference::Off, ServiceTierPreference::Ultrafast] {
        let (home, _) = home();
        let store = store_in(&home, "/projects/trogonai");
        let harness = Harness::new();
        let mut durable = state("premium-resume");
        durable.preferences.service_tier = baseline;
        drop(
            block_on(start_writable_session(
                &store,
                durable,
                &Options::default(),
                harness.wait(),
                &harness.host(),
            ))
            .unwrap(),
        );
        let mut options = ResumeOptions::default();
        let mut seed = preferences();
        seed.service_tier = ServiceTierPreference::Ultrafast;
        options.seed_preferences = Some(seed);
        for temporary in [Some(ServiceTierPreference::from_enabled(!baseline.enabled())), None] {
            let session = block_on(store.resume_for_write(
                &SessionId::new("premium-resume").unwrap(),
                &options,
                &Recorder::default(),
                &harness.wait(),
                &harness.host(),
            ))
            .unwrap();
            let selection = ServiceTierSelection {
                persisted: session.state().preferences.service_tier,
                process_override: temporary,
            };
            assert_eq!(selection.effective(), temporary.unwrap_or(baseline));
            assert_eq!(session.state().preferences.service_tier, baseline);
            let mut encoded = String::new();
            crate::durable_state_codec::encode_state(&mut encoded, session.state()).unwrap();
            assert_eq!(
                crate::durable_state_codec::decode_state(&encoded, crate::DecodeLimits::default())
                    .unwrap()
                    .preferences
                    .service_tier,
                baseline
            );
        }
    }
}
#[test]
fn conversation_preference_updates_preserve_premium_on_and_explicit_off_on_resume() {
    let (home, _) = home();
    let store = store_in(&home, "/projects/trogonai");
    let harness = Harness::new();
    started(&store, &harness, "premium-update");
    let id = SessionId::new("premium-update").unwrap();
    for preference in [ServiceTierPreference::Ultrafast, ServiceTierPreference::Off] {
        let mut session = block_on(store.resume_for_write(
            &id,
            &ResumeOptions::default(),
            &Recorder::default(),
            &harness.wait(),
            &harness.host(),
        ))
        .unwrap();
        block_on(session.append_event(
            crate::loaded_writable::SessionUpdate::PreferencesChanged(crate::event_log::PreferencesChanged {
                service_tier: Some(preference),
                ..crate::event_log::PreferencesChanged::default()
            }),
            101,
            &Tracer::disabled(),
        ))
        .unwrap();
        assert_eq!(session.state().preferences.service_tier, preference);
        drop(session);
        let resumed = block_on(store.resume_for_write(
            &id,
            &ResumeOptions::default(),
            &Recorder::default(),
            &harness.wait(),
            &harness.host(),
        ))
        .unwrap();
        assert_eq!(resumed.state().preferences.service_tier, preference);
    }
}
