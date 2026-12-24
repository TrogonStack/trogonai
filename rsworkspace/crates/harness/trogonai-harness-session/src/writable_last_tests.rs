use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, PrivateDirHandle, Timer};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use crate::durable_state::{DurableSessionPreferences, DurableSessionState};
use crate::latest_pointer::LATEST_SESSIONS_LOCK_FILE;
use crate::latest_publish::HeldCommitWait;
use crate::layout::WorkspaceRoot;
use crate::log::Options;
use crate::log_markers::{MANIFEST_FILE, OpenMode};
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;
use crate::start::start_writable_session;

use super::*;

const ELSEWHERE: &str = r#"{"schema_version":2,"id":"gone","workspace_root":"/kept","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":7,"total_output_tokens":3}"#;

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

fn home() -> (Arc<MemoryPrivateDir>, Arc<MemoryPrivateDir>) {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    (home, sessions)
}

fn store_in(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable))
        .expect("a root under a fresh home");
    SessionStore::new(
        root,
        WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
        Arc::new(Settings),
    )
}

fn started(store: &SessionStore, harness: &Harness, id: &str) {
    let session = block_on(start_writable_session(
        store,
        DurableSessionState::new(
            SessionId::new(id).expect("a session id"),
            WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
            UnixMillis::new(100),
            preferences(),
        ),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a fresh session");
    drop(session);
}

fn last(store: &SessionStore, harness: &Harness) -> Option<SessionId> {
    block_on(writable_last_id(store, &ResumeOptions::default(), &harness.host()))
        .expect("the directories can be walked")
}

#[test]
fn the_newest_session_of_this_project_is_the_one_offered() {
    let (home, _sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    harness.advance(Duration::from_millis(50));
    started(&store, &harness, "s2");

    assert_eq!(last(&store, &harness).as_ref().map(SessionId::as_str), Some("s2"));
}

#[test]
fn a_session_written_in_another_project_is_passed_over() {
    let (home, sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    harness.advance(Duration::from_millis(50));
    let elsewhere = sessions.put_dir("gone", Mode::PRIVATE_DIR);
    elsewhere.put_file(MANIFEST_FILE, ELSEWHERE.as_bytes().to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(last(&store, &harness).as_ref().map(SessionId::as_str), Some("s1"));
}

#[test]
fn the_files_the_store_keeps_beside_its_sessions_are_not_sessions() {
    let (home, sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    sessions.put_file(LATEST_SESSIONS_LOCK_FILE, Vec::new(), Mode::PRIVATE_FILE);
    sessions.put_dir(LATEST_SESSIONS_DIR, Mode::PRIVATE_DIR);

    assert_eq!(last(&store, &harness), None);
}

fn walk(store: &SessionStore, harness: &Harness) -> Result<Option<SessionId>, WritableCandidateError> {
    block_on(writable_last_id(store, &ResumeOptions::default(), &harness.host()))
}

#[test]
fn a_tie_on_time_goes_to_the_larger_name_whichever_was_written_first() {
    let (home, _sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    started(&store, &harness, "s2");
    started(&store, &harness, "s1");

    assert_eq!(last(&store, &harness).as_ref().map(SessionId::as_str), Some("s2"));
}

#[test]
fn an_unreadable_session_is_passed_over_for_one_that_reads() {
    let (home, sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    sessions
        .put_dir("s9", Mode::PRIVATE_DIR)
        .put_file(MANIFEST_FILE, b"{not json".to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(last(&store, &harness).as_ref().map(SessionId::as_str), Some("s1"));
}

#[test]
fn a_project_whose_only_session_will_not_read_is_told_so() {
    let (home, sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    sessions
        .put_dir("s9", Mode::PRIVATE_DIR)
        .put_file(MANIFEST_FILE, b"{not json".to_vec(), Mode::PRIVATE_FILE);

    assert!(walk(&store, &harness).is_err());
}

#[test]
fn a_session_file_that_is_not_a_regular_file_is_refused() {
    let (home, sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    sessions
        .put_dir("s9", Mode::PRIVATE_DIR)
        .put_socket(MANIFEST_FILE, Mode::PRIVATE_FILE);

    assert!(walk(&store, &harness).is_err());
}

#[test]
fn a_cancelled_walk_answers_nothing() {
    let (home, _sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    harness.cancel.cancel();

    assert!(matches!(walk(&store, &harness), Err(WritableCandidateError::Cancelled)));
}

#[test]
fn a_walk_leaves_every_session_file_as_it_found_it() {
    let (home, sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    started(&store, &harness, "s2");
    let before: Vec<_> = ["s1", "s2"]
        .into_iter()
        .map(|id| session_bytes(&sessions, id))
        .collect();

    last(&store, &harness);

    let after: Vec<_> = ["s1", "s2"]
        .into_iter()
        .map(|id| session_bytes(&sessions, id))
        .collect();
    assert_eq!(before, after);
}

#[test]
fn a_session_copied_back_into_place_is_still_the_one_offered() {
    let (home, sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    started(&store, &harness, "s2");
    assert_eq!(last(&store, &harness).as_ref().map(SessionId::as_str), Some("s2"));

    let copied = session_bytes(&sessions, "s2");
    block_on(sessions.remove_child_tree(&trogonai_harness_host::LeafName::new("s2").expect("a name")))
        .expect("removed");
    let restored = sessions.put_dir("s2", Mode::PRIVATE_DIR);
    for (name, bytes) in copied {
        if let Some(bytes) = bytes {
            restored.put_file(&name, bytes, Mode::PRIVATE_FILE);
        }
    }

    assert_eq!(last(&store, &harness).as_ref().map(SessionId::as_str), Some("s2"));
}

fn session_bytes(sessions: &MemoryPrivateDir, id: &str) -> Vec<(String, Option<Vec<u8>>)> {
    let dir = sessions.dir(id).expect("a session directory");
    dir.names()
        .into_iter()
        .map(|name| {
            let bytes = dir.read(&name);
            (name, bytes)
        })
        .collect()
}

#[test]
fn a_project_with_nothing_saved_offers_nothing() {
    let (home, _sessions) = home();
    let store = store_in(&home);
    let harness = Harness::new();

    assert_eq!(last(&store, &harness), None);
}
