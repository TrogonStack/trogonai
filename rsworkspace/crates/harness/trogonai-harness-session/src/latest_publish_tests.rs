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
use crate::layout::WorkspaceRoot;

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
fn a_start_takes_the_pointer_along_with_it() {
    let home = Home::new().stored("s1", 100);
    let store = home.store();
    let harness = Harness::new();
    let mut pointer = start_latest_pointer(&store, InitialIndexEffect::Maintain, harness.wait())
        .expect("a pointer over an open sessions directory");

    block_on(pointer.prepare(
        &CommitPreparation {
            session_id: SessionId::new("s1").expect("a session id"),
            previous_workspace_root: workspace(),
            next_workspace_root: workspace(),
            commit_lock_deadline: Duration::from_millis(2000),
        },
        &harness.cancel,
    ))
    .expect("a start the pointer is ready for");
    block_on(pointer.publish(&state("s1", 100))).expect("a start the pointer follows");

    assert_eq!(
        pointed_at(&store).as_deref(),
        Some("s1"),
        "the pointer moves with the start rather than after it"
    );
}

#[test]
fn a_start_that_does_not_happen_leaves_the_pointer_saying_so() {
    let home = Home::new().stored("s1", 100);
    let store = home.store();
    let harness = Harness::new();
    let mut pointer = start_latest_pointer(&store, InitialIndexEffect::Maintain, harness.wait())
        .expect("a pointer over an open sessions directory");

    block_on(pointer.prepare(
        &CommitPreparation {
            session_id: SessionId::new("s1").expect("a session id"),
            previous_workspace_root: workspace(),
            next_workspace_root: workspace(),
            commit_lock_deadline: Duration::from_millis(2000),
        },
        &harness.cancel,
    ))
    .expect("a start the pointer is ready for");
    pointer.abort();

    let sessions = store.root().sessions().expect("an open sessions directory");
    assert_eq!(
        block_on(read_pending_latest_session_id(sessions, &workspace()))
            .expect("a pointer that reads")
            .as_ref()
            .map(SessionId::as_str),
        Some("s1"),
        "a start that never happened says a start was in progress, not that it finished"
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
