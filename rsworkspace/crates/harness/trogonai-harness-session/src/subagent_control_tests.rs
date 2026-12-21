use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use crate::child_store::ManagedChildKind;
use crate::durable_state::DurableSessionState;
use crate::latest_publish::HeldCommitWait;
use crate::layout::WorkspaceRoot;
use crate::log::Options;
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;
use crate::start::start_writable_session;

use super::*;

const SNAPSHOT: &str = r#"{"schema_version":2,"id":"old","workspace_root":"/projects/trogonai","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":0,"total_output_tokens":0}"#;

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
            model: ModelId::new("model-from-settings").expect("a model name"),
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

fn session_id(id: &str) -> SessionId {
    SessionId::new(id).expect("a session id")
}

fn home() -> (Arc<MemoryPrivateDir>, Arc<MemoryPrivateDir>) {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    (home, sessions)
}

fn store_over(home: &Arc<MemoryPrivateDir>, mode: OpenMode) -> SessionStore {
    let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", mode)).expect("a root under a fresh home");
    SessionStore::new(root, workspace(), Arc::new(Settings))
}

fn started(store: &SessionStore, harness: &Harness, id: &str) {
    let session = block_on(start_writable_session(
        store,
        DurableSessionState::new(session_id(id), workspace(), UnixMillis::new(100), preferences()),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a fresh session");
    drop(session);
}

#[test]
fn a_hold_on_what_a_sessions_subagents_are_told_reaches_nothing_else() {
    let (home, _sessions) = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    started(&store, &harness, "s1");

    let capability =
        block_on(store.open_subagent_control_writable(&session_id("s1"))).expect("a hold on the subagent branch");

    assert_eq!(capability.allowed_kind(), Some(ManagedChildKind::SubagentControl));
    assert!(capability.mode().is_writable());
}

#[test]
fn a_store_that_was_not_opened_for_writing_gives_no_writable_hold() {
    let (home, _sessions) = home();
    let writable = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    started(&writable, &harness, "s1");
    let reader = store_over(&home, OpenMode::ReadOnly);

    let refused = block_on(reader.open_subagent_control_writable(&session_id("s1")));

    assert!(matches!(refused, Err(SubagentControlError::StoreUnavailable)));
    assert!(
        block_on(reader.open_subagent_control_read_only(&session_id("s1"))).is_ok(),
        "reading what the subagents are told does not need a writable store"
    );
}

#[test]
fn a_name_no_session_answers_to_is_no_hold_at_all() {
    let (home, _sessions) = home();
    let store = store_over(&home, OpenMode::Writable);

    let refused = block_on(store.open_subagent_control_read_only(&session_id("nobody")));

    assert!(matches!(
        refused,
        Err(SubagentControlError::Open(SessionOpenError::NotFound))
    ));
}

#[test]
fn a_subagent_starts_from_the_sessions_own_name_and_what_its_turns_are_sent_as() {
    let (home, _sessions) = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();
    started(&store, &harness, "s1");

    let bootstrap =
        block_on(store.load_subagent_bootstrap_metadata(&session_id("s1"))).expect("what a subagent starts from");

    assert_eq!(
        bootstrap.name, "s1",
        "a session with no title of its own is called by its name"
    );
    assert_eq!(bootstrap.preferences, preferences());
}

#[test]
fn a_session_written_by_an_older_trogonai_starts_a_subagent_from_the_projects_settings() {
    let (home, sessions) = home();
    sessions.put_dir("old", FileMode::PRIVATE_DIR).put_file(
        MANIFEST_FILE,
        SNAPSHOT.as_bytes().to_vec(),
        FileMode::PRIVATE_FILE,
    );
    let store = store_over(&home, OpenMode::Writable);

    let bootstrap =
        block_on(store.load_subagent_bootstrap_metadata(&session_id("old"))).expect("what a subagent starts from");

    assert_eq!(
        bootstrap.preferences.model.as_str(),
        "model-from-settings",
        "a snapshot says nothing about this, so the project's settings answer"
    );
}

#[test]
fn a_hold_on_a_session_nobody_vouched_for_reads_it_back_first() {
    let (home, _sessions) = home();
    let store = store_over(&home, OpenMode::Writable);
    let harness = Harness::new();

    let refused = block_on(store.open_child_capability_read_only(&session_id("nobody"), &harness.host()));

    assert!(matches!(
        refused,
        Err(OpenChildCapabilityError::Read(ReadError::Open(
            SessionOpenError::NotFound
        )))
    ));
}
