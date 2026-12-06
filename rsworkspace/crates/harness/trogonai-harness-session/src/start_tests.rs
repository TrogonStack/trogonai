use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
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
