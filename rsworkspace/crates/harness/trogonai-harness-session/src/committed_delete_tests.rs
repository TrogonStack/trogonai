use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, Timer};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use std::path::Path;

use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_types::chat::ImageAttachment;

use crate::durable_state::{DurableSessionPreferences, DurableSessionState};
use crate::latest_publish::HeldCommitWait;
use crate::layout::WorkspaceRoot;
use crate::migration::MigrationSettings;
use crate::resume::LegacyImageRepair;
use crate::root::SessionsRoot;
use crate::start::attach_loaded_writable_child_capability;
use crate::writable::SessionHost;
use crate::{log::Options, pristine::PristineDiscardDisposition};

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

#[derive(Default)]
struct Recorder;

#[async_trait::async_trait(?Send)]
impl LegacyImageRepair for Recorder {
    async fn capture(
        &self,
        _images_dir: &Path,
        attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Ok(attachment.clone())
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
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        },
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

fn started(store: &SessionStore, harness: &Harness, state: DurableSessionState) -> LoadedWritableSession {
    let mut session = block_on(
        store
            .root()
            .start_conversation_session(state, &Options::default(), &harness.host()),
    )
    .expect("a fresh session");
    block_on(attach_loaded_writable_child_capability(
        store.root().display_root(),
        &mut session,
    ))
    .expect("a child hold beside the log");
    session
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

#[test]
fn a_session_that_has_already_been_used_is_removed() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let mut session = started(&store, &harness, state(workspace()));
    session.state_mut().total_input_tokens = 1;
    let repair = Recorder;

    let disposition =
        block_on(store.delete_committed_session(session, &repair, &harness.wait(), &harness.host(), &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Discarded);
    assert!(!stored_names(&store).contains(&"s1".to_owned()));
}

#[test]
fn a_store_standing_in_another_project_removes_nothing() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let mut session = started(&store, &harness, state(workspace()));
    session.state_mut().total_input_tokens = 1;
    let repair = Recorder;

    let other = store_over(&home, elsewhere(), OpenMode::Writable);
    let disposition =
        block_on(other.delete_committed_session(session, &repair, &harness.wait(), &harness.host(), &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Retained);
    assert!(stored_names(&store).contains(&"s1".to_owned()));
}

#[test]
fn a_store_that_may_not_write_keeps_what_it_is_handed() {
    let home = home();
    let store = store_over(&home, workspace(), OpenMode::Writable);
    let harness = Harness::new();
    let mut session = started(&store, &harness, state(workspace()));
    session.state_mut().total_input_tokens = 1;
    let repair = Recorder;

    let reader = store_over(&home, workspace(), OpenMode::ReadOnly);
    let disposition =
        block_on(reader.delete_committed_session(session, &repair, &harness.wait(), &harness.host(), &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Retained);
    assert!(stored_names(&store).contains(&"s1".to_owned()));
}
