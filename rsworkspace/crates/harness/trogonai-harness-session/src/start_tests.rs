use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::counting::CountingPrivateDir;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Timer};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use crate::child_store::{ManagedChildKind, ManagedName};
use crate::durable_state::{DurableSessionPreferences, DurableSessionState};
use crate::latest_pointer::read_latest_pointer;
use crate::layout::WorkspaceRoot;
use crate::log_markers::OpenMode;
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;

use super::*;

/// A source that hands out a different identifier every time it is asked, as
/// a real one does: a start retried after a crash must not reuse the staging
/// name the crashed one left behind.
struct Counting(AtomicU8);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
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

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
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
            timer: Arc::new(timer),
            entropy: Counting(AtomicU8::new(1)),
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

fn home() -> Arc<MemoryPrivateDir> {
    let home = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, trogonai_harness_host::Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, trogonai_harness_host::Mode::PRIVATE_DIR);
    home
}

fn store_over(home: &Arc<MemoryPrivateDir>, mode: OpenMode) -> SessionStore {
    let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", mode)).expect("a root under a fresh home");
    SessionStore::new(root, workspace(), Arc::new(Settings))
}

fn pointed_at(store: &SessionStore) -> Option<String> {
    let sessions = store.root().sessions().expect("an open sessions directory");
    block_on(read_latest_pointer(sessions, &workspace()))
        .expect("a pointer that reads")
        .map(|pointer| pointer.session_id.as_str().to_owned())
}

#[test]
fn a_session_started_in_a_store_is_the_one_its_project_goes_back_to() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();

    let session = block_on(start_writable_session(
        &store,
        state("s1"),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a fresh session");

    assert_eq!(session.state().id.as_str(), "s1");
    assert_eq!(pointed_at(&store).as_deref(), Some("s1"));
}

#[test]
fn a_session_started_in_a_store_can_write_what_sits_beside_its_log() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();

    let mut session = block_on(start_writable_session(
        &store,
        state("s1"),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a fresh session");

    let capability = session.child_capability().expect("a writable hold");
    let name = ManagedName::new("handle-1").expect("a managed child name");
    let entry = block_on(capability.atomic_replace(ManagedChildKind::ToolResults, &name, b"stored"))
        .expect("a managed child that writes");

    let shown = entry.display_path.expect("a path worth showing");
    assert!(
        shown.contains("s1"),
        "the hold is spelled from the store's own sessions directory: {shown}"
    );
}

#[test]
fn a_store_with_nowhere_to_keep_sessions_starts_none() {
    let home = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let store = store_over(&home, OpenMode::ReadOnly);
    let harness = Harness::new();

    let refused = block_on(start_writable_session(
        &store,
        state("s1"),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ));

    assert!(matches!(refused, Err(StartError::Unavailable(_))));
}

fn said(id: &str, updated_at: i64) -> DurableSessionState {
    let mut state = state(id);
    state.updated_at = UnixMillis::new(updated_at);
    state.history = crate::durable_state::DurableHistory::new(vec![trogonai_harness_types::HistoryTurn::from(
        trogonai_harness_types::history::AssistantHistoryTurn::new(
            trogonai_harness_types::UserTurn::new("hello"),
            "hi",
        ),
    )]);
    state
}

fn first_turn(text: &str) -> crate::loaded_writable::SessionUpdate {
    crate::loaded_writable::SessionUpdate::HistoryTurnCommitted(crate::event_log::HistoryTurnCommitted {
        conversation_language: Default::default(),
        total_input_tokens: 0,
        total_output_tokens: 0,
        work_id: None,
        turn: trogonai_harness_types::HistoryTurn::Interrupted(Box::new(
            trogonai_harness_types::InterruptedHistoryTurn::cancelled(trogonai_harness_types::UserTurn::new(text)),
        )),
    })
}

fn started(store: &SessionStore, harness: &Harness, state: DurableSessionState) -> StartedSession {
    block_on(start_writable_session_observing_latest(
        store,
        state,
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a fresh session")
}

fn latest(store: &SessionStore, harness: &Harness) -> LoadedWritableSession {
    block_on(store.resume_target_for_write(
        &crate::store_types::ResumeTarget::Last,
        &crate::store_types::ResumeOptions::default(),
        &crate::resume::NoImageRepair,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("the session this project was last in")
}

#[test]
fn a_new_root_session_reopens_without_a_conversation_import() {
    let counted = CountingPrivateDir::wrap(home());
    let opened = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = opened.clone();
    counted.on_open(move |path| sink.lock().unwrap().push(path.as_str().to_owned()));
    let root = block_on(SessionsRoot::from_home(
        counted.as_ref(),
        "/home/ada",
        OpenMode::Writable,
    ))
    .expect("a root under a fresh home");
    let store = SessionStore::new(root, workspace(), Arc::new(Settings));
    let harness = Harness::new();

    drop(started(&store, &harness, state("root-2702")).session);
    opened.lock().unwrap().clear();
    drop(
        block_on(store.resume_for_write(
            &SessionId::new("root-2702").unwrap(),
            &crate::store_types::ResumeOptions::default(),
            &crate::resume::NoImageRepair,
            &harness.wait(),
            &harness.host(),
        ))
        .expect("the new root opens again"),
    );

    let opened = opened.lock().unwrap();
    let intent_opens = opened
        .iter()
        .filter(|path| path.ends_with(crate::constants::INTENT))
        .count();
    assert!(
        intent_opens <= 1,
        "only the recovery check may look for an import intent, got {intent_opens} opens"
    );
    assert!(
        !opened.iter().any(|path| path.ends_with("events.v4.tmp")),
        "opening a new root staged an imported log"
    );
}

#[test]
fn a_session_that_started_empty_is_the_latest_once_its_first_turn_lands() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    drop(started(&store, &harness, said("s1", 100)).session);

    let fresh = started(&store, &harness, {
        let mut empty = state("s2");
        empty.updated_at = UnixMillis::new(200);
        empty
    });
    assert_eq!(
        fresh
            .prior_latest
            .map(|prior| prior.session_id.as_str().to_owned())
            .as_deref(),
        Some("s1"),
        "the pointer the new session took over is observed"
    );
    assert_eq!(pointed_at(&store).as_deref(), Some("s2"));
    let mut session = fresh.session;
    block_on(session.append_event(first_turn("first"), 300, &harness.tracer)).expect("a first turn");
    drop(session);

    let resumed = latest(&store, &harness);

    assert_eq!(resumed.state().id.as_str(), "s2");
    assert_eq!(
        resumed.state().history.len(),
        1,
        "the first turn is the one that landed"
    );
}

#[test]
fn a_discarded_empty_session_hands_latest_back_to_the_one_before() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    drop(started(&store, &harness, said("s1", 100)).session);
    let mut empty = state("s2");
    empty.updated_at = UnixMillis::new(200);
    let session = started(&store, &harness, empty).session;

    let disposition = block_on(store.discard_pristine_native_session(
        crate::NativeWritableSession::from_conversation(session),
        &harness.tracer,
    ));
    assert_eq!(disposition, crate::pristine::PristineDiscardDisposition::Discarded);

    assert_eq!(latest(&store, &harness).state().id.as_str(), "s1");
}

struct StopAt(crate::log::Boundary);

impl crate::log::CrashPoints for StopAt {
    fn at(&self, point: crate::log::Boundary) -> Result<(), crate::log::InterruptedError> {
        if point == self.0 {
            return Err(crate::log::InterruptedError(point));
        }
        Ok(())
    }
}

/// The first step of a start: the latest pointer for this project is marked
/// pending on the new session. The lifecycle handed back is what a run that
/// dies here drops without publishing.
fn prepared(
    store: &SessionStore,
    harness: &Harness,
    state: &DurableSessionState,
) -> crate::latest_publish::LatestPointerLifecycle {
    let mut lifecycle = latest_cache_lifecycle(store, initial_index_effect(state), harness.wait())
        .expect("a store with somewhere to keep pointers");
    block_on(lifecycle.prepare_with_cancel(
        &CommitPreparation {
            session_id: state.id.clone(),
            previous_workspace_root: state.workspace_root.clone(),
            next_workspace_root: state.workspace_root.clone(),
            commit_lock_deadline: Options::default().commit_lock_deadline,
        },
        &harness.cancel,
    ))
    .expect("the pointer marked pending");
    lifecycle
}

#[test]
fn a_start_killed_once_the_pointer_is_pending_leaves_latest_on_the_session_before() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    drop(started(&store, &harness, said("s1", 100)).session);

    drop(prepared(&store, &harness, &said("s2", 200)));

    assert_eq!(latest(&store, &harness).state().id.as_str(), "s1");
    drop(started(&store, &harness, said("s2", 300)).session);
    assert_eq!(pointed_at(&store).as_deref(), Some("s2"));
    assert_eq!(latest(&store, &harness).state().id.as_str(), "s2");
}

#[test]
fn a_start_killed_before_its_session_is_published_leaves_latest_on_the_session_before() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    drop(started(&store, &harness, said("s1", 100)).session);

    let stopped = block_on(start_writable_session_observing_latest(
        &store,
        said("s2", 200),
        &Options {
            crash_points: Arc::new(StopAt(crate::log::Boundary::BeforeStagedSessionPublish)),
            ..Options::default()
        },
        harness.wait(),
        &harness.host(),
    ));

    assert!(stopped.is_err(), "the start was stopped before its publish");
    assert_eq!(latest(&store, &harness).state().id.as_str(), "s1");
    drop(started(&store, &harness, said("s2", 300)).session);
    assert_eq!(pointed_at(&store).as_deref(), Some("s2"));
    assert_eq!(latest(&store, &harness).state().id.as_str(), "s2");
}

#[test]
fn a_start_killed_after_its_session_landed_but_before_the_pointer_was_ready_is_still_found_as_latest() {
    let home = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    drop(started(&store, &harness, said("s1", 100)).session);

    let pending = prepared(&store, &harness, &said("s2", 200));
    drop(
        block_on(
            store
                .root()
                .start_conversation_session(said("s2", 200), &Options::default(), &harness.host()),
        )
        .expect("the session itself lands"),
    );
    drop(pending);

    let resumed = latest(&store, &harness);
    assert_eq!(resumed.state().id.as_str(), "s2");
    assert_eq!(resumed.state().history.len(), 1, "the session as it was written");
}
