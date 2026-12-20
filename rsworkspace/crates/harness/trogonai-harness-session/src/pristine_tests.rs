use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, Timer};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use crate::durable_state::{DurableSessionPreferences, DurableSessionState};
use crate::latest_publish::HeldCommitWait;
use crate::layout::WorkspaceRoot;
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;
use crate::start::start_writable_session;
use crate::writable::SessionHost;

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

fn elsewhere() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/other").expect("an absolute root")
}

fn state(root: WorkspaceRoot) -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new("s1").expect("a session id"),
        root,
        UnixMillis::new(100),
        preferences(),
    )
}

fn home() -> Arc<MemoryPrivateDir> {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    home
}

fn store_over(home: &Arc<MemoryPrivateDir>, root: WorkspaceRoot, mode: OpenMode) -> SessionStore {
    let sessions =
        block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", mode)).expect("a root under a fresh home");
    SessionStore::new(sessions, root, Arc::new(Settings))
}

fn started(store: &SessionStore, harness: &Harness, state: DurableSessionState) -> NativeWritableSession {
    NativeWritableSession::from_conversation(
        block_on(start_writable_session(
            store,
            state,
            &crate::log::Options::default(),
            harness.wait(),
            &harness.host(),
        ))
        .expect("a fresh session"),
    )
}

fn stored_names(store: &SessionStore) -> Vec<String> {
    let sessions = store.root().sessions().expect("an open sessions directory");
    let mut names: Vec<String> = block_on(sessions.handle().children())
        .expect("a directory that lists")
        .into_iter()
        .map(|name| name.as_str().to_owned())
        .collect();
    names.sort();
    names
}

fn leaf(name: &str) -> LeafName {
    LeafName::new(name).expect("a name of its own")
}

#[test]
fn a_session_nothing_happened_in_is_taken_off_the_disk() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let session = started(&store, &harness, state(workspace()));

    let disposition = block_on(store.discard_pristine_native_session(session, &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Discarded);
    assert!(
        !stored_names(&store).contains(&"s1".to_owned()),
        "the directory is gone: {:?}",
        stored_names(&store)
    );
}

#[test]
fn everything_written_beside_the_log_goes_with_the_session() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let session = started(&store, &harness, state(workspace()));

    let dir = Arc::clone(session.store().handle());
    let nested = block_on(dir.open_or_create_child_dir(&leaf("results"), Mode::PRIVATE_DIR))
        .expect("a branch beside the log")
        .into_handle();
    let deeper = block_on(nested.open_or_create_child_dir(&leaf("run-1"), Mode::PRIVATE_DIR))
        .expect("a branch under that one")
        .into_handle();
    block_on(deeper.open_or_create_child_file(&leaf("out.txt"), Mode::PRIVATE_FILE)).expect("a file under both");

    let disposition = block_on(store.discard_pristine_native_session(session, &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Discarded);
    assert!(
        !stored_names(&store).contains(&"s1".to_owned()),
        "a session with children under it goes too: {:?}",
        stored_names(&store)
    );
}

#[test]
fn a_session_that_has_already_spent_something_is_left_where_it_is() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let mut state = state(workspace());
    state.total_input_tokens = 1;
    let session = started(&store, &harness, state);

    let disposition = block_on(store.discard_pristine_native_session(session, &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Retained);
    assert!(stored_names(&store).contains(&"s1".to_owned()));
}

#[test]
fn a_store_standing_in_another_project_discards_nothing() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let session = started(&store, &harness, state(workspace()));

    let other = store_over(&home, elsewhere(), OpenMode::Writable);
    let disposition = block_on(other.discard_pristine_native_session(session, &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Retained);
    assert!(stored_names(&store).contains(&"s1".to_owned()));
}

#[test]
fn a_store_that_may_not_write_keeps_what_it_is_handed() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let session = started(&store, &harness, state(workspace()));

    let reader = store_over(&home, workspace(), OpenMode::ReadOnly);
    let disposition = block_on(reader.discard_pristine_native_session(session, &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Retained);
    assert!(stored_names(&store).contains(&"s1".to_owned()));
}

#[test]
fn a_session_started_without_a_hold_on_its_files_is_kept() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let session = NativeWritableSession::from_conversation(
        block_on(store.root().start_conversation_session(
            state(workspace()),
            &crate::log::Options::default(),
            &harness.host(),
        ))
        .expect("a fresh session"),
    );

    let disposition = block_on(store.discard_pristine_native_session(session, &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Retained);
    assert!(stored_names(&store).contains(&"s1".to_owned()));
}

#[test]
fn an_event_log_session_nothing_happened_in_is_left_where_it_is() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let mut session = block_on(store.root().start_writable_session(
        state(workspace()),
        &crate::log::Options::default(),
        &harness.host(),
    ))
    .expect("a fresh event-log session");
    block_on(crate::start::attach_writable_child_capability(
        store.root().display_root(),
        &mut session,
    ))
    .expect("a hold on its files");
    assert!(session.is_pristine_started());

    let disposition = block_on(
        store.discard_pristine_native_session(NativeWritableSession::from_event_log(session), &harness.tracer),
    );

    assert_eq!(disposition, PristineDiscardDisposition::Retained);
    assert!(stored_names(&store).contains(&"s1".to_owned()));
}
