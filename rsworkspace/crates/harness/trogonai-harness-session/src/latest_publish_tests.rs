use crate::writable::WritableSession;
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Entropy, Mode};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile, UnixMillis, id::SessionId};

use crate::durable_state::DurableSessionPreferences;
use crate::latest_pointer::{read_latest_pointer, read_pending_latest_session_id};
use crate::log_markers::{MANIFEST_FILE, OpenMode};
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;

use super::*;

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
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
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

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn snapshot(id: &str, updated_at_ms: i64) -> String {
    format!(
        r#"{{"schema_version":2,"id":"{id}","workspace_root":"/projects/trogonai","created_at_ms":100,"updated_at_ms":{updated_at_ms},"conversation_language":"en","history_len":0,"history":[],"total_input_tokens":0,"total_output_tokens":0}}"#
    )
}

struct Home {
    home: Arc<MemoryPrivateDir>,
    sessions: Arc<MemoryPrivateDir>,
}

impl Home {
    fn new() -> Self {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let sessions = home
            .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
        Self { home, sessions }
    }

    fn stored(self, name: &str, updated_at_ms: i64) -> Self {
        self.sessions.put_dir(name, Mode::PRIVATE_DIR).put_file(
            MANIFEST_FILE,
            snapshot(name, updated_at_ms).into_bytes(),
            Mode::PRIVATE_FILE,
        );
        self
    }

    fn store(&self) -> SessionStore {
        let root = block_on(SessionsRoot::from_home(
            self.home.as_ref(),
            "/home/ada",
            OpenMode::Writable,
        ))
        .expect("a root under a fresh home");
        SessionStore::new(root, workspace(), Arc::new(Settings))
    }
}

fn state(id: &str, updated_at_ms: i64) -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new(id).expect("a session id"),
        workspace(),
        UnixMillis::new(100),
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        },
    );
    state.updated_at = UnixMillis::new(updated_at_ms);
    state
}

fn pointed_at(store: &SessionStore) -> Option<String> {
    let sessions = store.root().sessions().expect("an open sessions directory");
    block_on(read_latest_pointer(sessions, &workspace()))
        .expect("a pointer that reads")
        .map(|pointer| pointer.session_id.as_str().to_owned())
}

fn start_with_latest(store: &SessionStore, harness: &Harness) -> WritableSession {
    block_on(crate::start::start_event_log_session(
        store,
        state("s1", 100),
        &crate::log::Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a writable session with a ready latest pointer")
}

fn cancelled_turn_event(session: &WritableSession) -> crate::event_log::Event {
    crate::event_log::Event::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
        conversation_language: session.state().conversation_language.clone(),
        total_input_tokens: 0,
        total_output_tokens: 0,
        work_id: None,
        turn: trogonai_harness_types::HistoryTurn::Interrupted(Box::new(
            trogonai_harness_types::InterruptedHistoryTurn::cancelled(trogonai_harness_types::UserTurn::new(
                "interrupted operation",
            )),
        )),
    })
}

fn log_bytes(session: &WritableSession) -> Vec<u8> {
    let leaf = trogonai_harness_host::private_state::LeafName::new(crate::log_markers::EVENTS_FILE)
        .expect("the event log name");
    let file = block_on(session.log().store().handle().open_child_file(&leaf))
        .expect("the log directory reads")
        .expect("a native event log");
    block_on(file.read_all(1024 * 1024)).expect("the small fixture log reads")
}

fn latest_snapshot(store: &SessionStore) -> Option<crate::latest_pointer::LatestPointer> {
    let sessions = store.root().sessions().expect("an open sessions directory");
    block_on(read_latest_pointer(sessions, &workspace())).expect("a readable latest pointer")
}

fn assert_ready_latest_matches(store: &SessionStore, session: &WritableSession) {
    let sessions = store.root().sessions().expect("an open sessions directory");
    let pointer = latest_snapshot(store).expect("a ready latest pointer");
    assert_eq!(&pointer.session_id, session.active_id());
    assert_eq!(pointer.updated_at, session.state().updated_at);
    assert_eq!(
        block_on(read_pending_latest_session_id(sessions, &workspace())).expect("a readable pending pointer"),
        None,
    );
}

#[test]
fn interrupted_settlement_uses_the_operation_cancel_for_append_and_latest() {
    let store = Home::new().store();
    let installed = Harness::new();
    let mut session = start_with_latest(&store, &installed);
    let before = session.position();
    installed.cancel.cancel();
    let settlement = Harness::new();
    let event = cancelled_turn_event(&session);

    block_on(session.append_event(
        event,
        UnixMillis::new(200),
        crate::log::FailedTailDisposition::RetryExpectedTail,
        &crate::log::Options::default(),
        &settlement.host(),
    ))
    .expect("interruption settlement outlives the installed run cancellation");

    assert_ne!(session.position(), before);
    assert_eq!(session.state().history.len(), 1);
    assert!(
        String::from_utf8(log_bytes(&session))
            .expect("a text event log")
            .contains("interrupted operation")
    );
    assert_ready_latest_matches(&store, &session);
}

#[test]
fn interrupted_settlement_uses_the_operation_cancel_for_replacement_and_latest() {
    let store = Home::new().store();
    let installed = Harness::new();
    let mut session = start_with_latest(&store, &installed);
    let before = session.position();
    let mut replacement = session.state().clone();
    let crate::event_log::Event::HistoryTurnCommitted(turn) = cancelled_turn_event(&session) else {
        unreachable!("the fixture builds a history event")
    };
    replacement.history.push(turn.turn);
    replacement.updated_at = UnixMillis::new(200);
    installed.cancel.cancel();
    let settlement = Harness::new();

    block_on(session.commit_state_replacement(
        replacement,
        crate::event_log::ReplacementReason::Recovery,
        crate::log::FailedTailDisposition::RetryExpectedTail,
        &crate::log::Options::default(),
        &settlement.host(),
    ))
    .expect("replacement settlement outlives the installed run cancellation");

    assert_ne!(session.position(), before);
    assert_eq!(session.state().history.len(), 1);
    assert_ready_latest_matches(&store, &session);
}

#[test]
fn an_operation_cancel_still_refuses_before_history_log_or_latest_moves() {
    let store = Home::new().store();
    let installed = Harness::new();
    let mut session = start_with_latest(&store, &installed);
    let before = session.position();
    let before_log = log_bytes(&session);
    let before_latest = latest_snapshot(&store);
    let operation = Harness::new();
    operation.cancel.cancel();
    let event = cancelled_turn_event(&session);

    let error = block_on(session.append_event(
        event,
        UnixMillis::new(200),
        crate::log::FailedTailDisposition::RetryExpectedTail,
        &crate::log::Options::default(),
        &operation.host(),
    ))
    .expect_err("a normal operation still honors its own cancellation");

    assert!(
        matches!(error, crate::writable::commit::CommitError::Lifecycle(ref error)
            if error.name() == "SessionCommitCancelled")
    );
    assert_eq!(session.position(), before);
    assert_eq!(log_bytes(&session), before_log);
    assert!(session.state().history.is_empty());
    assert_eq!(latest_snapshot(&store), before_latest);
    assert_eq!(
        block_on(read_pending_latest_session_id(
            store.root().sessions().expect("sessions"),
            &workspace(),
        ))
        .expect("a readable pending pointer"),
        None,
    );
}

#[test]
fn fresh_settlement_still_obeys_latest_lock_deadline_and_can_retry() {
    let store = Home::new().store();
    let installed = Harness::new();
    let mut session = start_with_latest(&store, &installed);
    let before = session.position();
    let before_log = log_bytes(&session);
    installed.cancel.cancel();
    let settlement = Harness::new();
    let options = crate::log::Options {
        commit_lock_deadline: Duration::from_millis(25),
        ..crate::log::Options::default()
    };
    let lock_name =
        trogonai_harness_host::private_state::LeafName::new(crate::latest_pointer::LATEST_SESSIONS_LOCK_FILE)
            .expect("the latest lock name");
    let held = block_on(store.root().sessions().expect("sessions").lock(
        &lock_name,
        options.commit_lock_deadline,
        settlement.clock.as_ref(),
        settlement.timer.as_ref(),
        &settlement.cancel,
    ))
    .expect("the independent owner holds the latest lock");
    let started = installed.clock.elapsed();
    let event = cancelled_turn_event(&session);
    let error = block_on(session.append_event(
        event.clone(),
        UnixMillis::new(200),
        crate::log::FailedTailDisposition::RetryExpectedTail,
        &options,
        &settlement.host(),
    ))
    .expect_err("fresh settlement cannot bypass a contended latest lock");

    assert!(
        matches!(error, crate::writable::commit::CommitError::Lifecycle(ref error)
            if error.name() == "CommitLockBusy")
    );
    assert!(installed.clock.elapsed() - started >= options.commit_lock_deadline);
    assert!(installed.clock.elapsed() - started < Duration::from_millis(100));
    assert_eq!(session.position(), before);
    assert_eq!(log_bytes(&session), before_log);
    assert!(session.state().history.is_empty());
    drop(held);

    block_on(session.append_event(
        event,
        UnixMillis::new(200),
        crate::log::FailedTailDisposition::RetryExpectedTail,
        &options,
        &settlement.host(),
    ))
    .expect("releasing the fixture lock permits the same settlement to retry");
    assert_eq!(session.state().history.len(), 1);
    assert_ready_latest_matches(&store, &session);
}

#[test]
fn a_session_written_outside_a_commit_still_becomes_what_a_project_resumes_into() {
    let home = Home::new().stored("s1", 100);
    let store = home.store();
    let harness = Harness::new();

    block_on(publish_latest_pointer(
        &store,
        &state("s1", 100),
        InitialIndexEffect::Maintain,
        &harness.wait(),
    ))
    .expect("a pointer that takes the session");

    assert_eq!(pointed_at(&store).as_deref(), Some("s1"));
}

#[test]
fn a_commit_takes_the_pointer_along_with_it() {
    let home = Home::new().stored("s1", 100);
    let store = home.store();
    let harness = Harness::new();
    let mut lifecycle = latest_cache_lifecycle(&store, InitialIndexEffect::Maintain, harness.wait())
        .expect("a lifecycle over an open sessions directory");

    block_on(lifecycle.prepare(&CommitPreparation {
        session_id: SessionId::new("s1").expect("a session id"),
        previous_workspace_root: workspace(),
        next_workspace_root: workspace(),
        commit_lock_deadline: Duration::from_millis(2000),
    }))
    .expect("a commit the pointer is ready for");
    block_on(lifecycle.publish(&state("s1", 100))).expect("a commit the pointer follows");

    assert_eq!(
        pointed_at(&store).as_deref(),
        Some("s1"),
        "the pointer moves with the commit rather than after it"
    );
}

#[test]
fn a_commit_that_does_not_land_leaves_the_pointer_saying_so() {
    let home = Home::new().stored("s1", 100);
    let store = home.store();
    let harness = Harness::new();
    let mut lifecycle = latest_cache_lifecycle(&store, InitialIndexEffect::Maintain, harness.wait())
        .expect("a lifecycle over an open sessions directory");

    block_on(lifecycle.prepare(&CommitPreparation {
        session_id: SessionId::new("s1").expect("a session id"),
        previous_workspace_root: workspace(),
        next_workspace_root: workspace(),
        commit_lock_deadline: Duration::from_millis(2000),
    }))
    .expect("a commit the pointer is ready for");
    lifecycle.abort();

    let sessions = store.root().sessions().expect("an open sessions directory");
    assert_eq!(
        block_on(read_pending_latest_session_id(sessions, &workspace()))
            .expect("a pointer that reads")
            .as_ref()
            .map(SessionId::as_str),
        Some("s1"),
        "a commit that never landed says a commit was in progress, not that it finished"
    );
}

#[test]
fn a_recovered_session_hands_the_project_over_to_the_next_one() {
    let home = Home::new().stored("s1", 100).stored("s2", 900);
    let store = home.store();
    let harness = Harness::new();
    block_on(publish_latest_pointer(
        &store,
        &state("s1", 100),
        InitialIndexEffect::Maintain,
        &harness.wait(),
    ))
    .expect("a pointer that takes the session");

    block_on(publish_recovered_latest_pointer(
        &store,
        &state("s1", 100),
        &SessionId::new("s1").expect("a session id"),
        &harness.wait(),
        &harness.host(),
    ))
    .expect("a pointer that gives the session up");

    assert_eq!(
        pointed_at(&store).as_deref(),
        Some("s2"),
        "the session that was recovered is not the one to go back to, so the next one is"
    );
}

#[test]
fn a_recovery_leaves_a_pointer_alone_when_it_already_names_another_session() {
    let home = Home::new().stored("s1", 100).stored("s2", 900);
    let store = home.store();
    let harness = Harness::new();
    block_on(publish_latest_pointer(
        &store,
        &state("s2", 900),
        InitialIndexEffect::Maintain,
        &harness.wait(),
    ))
    .expect("a pointer that takes the session");

    block_on(publish_recovered_latest_pointer(
        &store,
        &state("s1", 100),
        &SessionId::new("s1").expect("a session id"),
        &harness.wait(),
        &harness.host(),
    ))
    .expect("a pointer nothing had to be done to");

    assert_eq!(
        pointed_at(&store).as_deref(),
        Some("s2"),
        "recovering one session must not take another out of the pointer"
    );
}

fn append(session: &mut WritableSession, harness: &Harness, event: crate::event_log::Event, at_ms: i64) {
    block_on(session.append_event(
        event,
        UnixMillis::new(at_ms),
        crate::log::FailedTailDisposition::RetryExpectedTail,
        &crate::log::Options::default(),
        &harness.host(),
    ))
    .expect("a commit that lands");
}

#[test]
fn a_bookkeeping_commit_leaves_the_pointer_until_the_run_settles() {
    let store = Home::new().store();
    let harness = Harness::new();
    let mut session = start_with_latest(&store, &harness);

    append(
        &mut session,
        &harness,
        crate::event_log::Event::RecoveryCheckpointCleared,
        200,
    );

    assert_eq!(session.state().updated_at, UnixMillis::new(200));
    assert!(
        String::from_utf8(log_bytes(&session))
            .expect("a text event log")
            .contains("recovery_checkpoint_cleared"),
        "the bookkeeping frame is durable in the log"
    );
    let pointer = latest_snapshot(&store).expect("a ready latest pointer");
    assert_eq!(pointer.session_id.as_str(), "s1");
    assert_eq!(
        pointer.updated_at,
        UnixMillis::new(100),
        "the pointer is left where the last listing commit put it"
    );

    block_on(session.publish_listing_if_behind(&crate::log::Options::default(), &harness.host()));
    assert_ready_latest_matches(&store, &session);
}

#[test]
fn a_turn_after_bookkeeping_brings_the_pointer_up_with_it() {
    let store = Home::new().store();
    let harness = Harness::new();
    let mut session = start_with_latest(&store, &harness);

    append(
        &mut session,
        &harness,
        crate::event_log::Event::RecoveryCheckpointCleared,
        200,
    );
    let turn = cancelled_turn_event(&session);
    append(&mut session, &harness, turn, 300);

    assert_ready_latest_matches(&store, &session);
    block_on(session.publish_listing_if_behind(&crate::log::Options::default(), &harness.host()));
    assert_ready_latest_matches(&store, &session);
}

#[test]
fn a_bookkeeping_commit_leaves_another_sessions_pointer_until_the_run_settles() {
    let store = Home::new().stored("s2", 150).store();
    let harness = Harness::new();
    let mut session = start_with_latest(&store, &harness);
    block_on(publish_latest_pointer(
        &store,
        &state("s2", 150),
        InitialIndexEffect::Maintain,
        &harness.wait(),
    ))
    .expect("another run takes the pointer");

    append(
        &mut session,
        &harness,
        crate::event_log::Event::RecoveryCheckpointCleared,
        200,
    );

    assert_eq!(
        pointed_at(&store).as_deref(),
        Some("s2"),
        "a bookkeeping commit does not take the pointer from the session that last changed the listing"
    );
    block_on(session.publish_listing_if_behind(&crate::log::Options::default(), &harness.host()));
    assert_ready_latest_matches(&store, &session);
}

#[test]
fn a_cancelled_run_still_catches_the_pointer_up_as_it_settles() {
    let store = Home::new().store();
    let harness = Harness::new();
    let mut session = start_with_latest(&store, &harness);
    append(
        &mut session,
        &harness,
        crate::event_log::Event::RecoveryCheckpointCleared,
        200,
    );

    harness.cancel.cancel();
    block_on(session.publish_listing_if_behind(&crate::log::Options::default(), &harness.host()));

    assert_ready_latest_matches(&store, &session);
}
