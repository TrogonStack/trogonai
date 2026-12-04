use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_types::Profile;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, UnixMillis};

use super::*;

const HOME: &str = "/home/ada";
const PROJECT: &str = "/projects/trogonai";

#[derive(Debug)]
struct Settings;

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("session/default").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn store() -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let root = block_on(SessionsRoot::from_home(home.as_ref(), HOME, OpenMode::Writable)).expect("a sessions root");
    SessionStore::new(
        root,
        WorkspaceRoot::new(PROJECT).expect("an absolute root"),
        Arc::new(Settings),
    )
}

fn started(store: &SessionStore, id: &str) {
    let clock = Arc::new(FixedClock::new()) as Arc<dyn Clock>;
    let timer = Arc::new(FixedTimer::on(FixedClock::new())) as Arc<dyn Timer>;
    let host = SessionHost {
        clock: &clock,
        timer: timer.as_ref(),
        entropy: &NoEntropy,
        cancel: &CancelToken::new(),
        tracer: &Arc::new(Tracer::disabled()),
    };
    let started = block_on(start_writable_session(
        store,
        DurableSessionState::new(
            session(id),
            store.workspace_root().clone(),
            UnixMillis::new(1),
            DurableSessionPreferences {
                provider: None,
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: ModelId::new("session/default").expect("a model name"),
                effort: ReasoningEffort::Auto,
                fast_mode: false,
            },
        ),
        &Options::default(),
        trogonai_harness_session::latest_publish::HeldCommitWait {
            within: std::time::Duration::from_millis(2_000),
            clock: Arc::clone(&clock),
            timer: Arc::clone(&timer),
            cancel: CancelToken::new(),
        },
        &host,
    ))
    .expect("a fresh session");
    drop(started);
}

#[test]
fn an_owner_marker_makes_a_session_managed() {
    let store = store();
    started(&store, "child");
    block_on(mark_child_session(&store, &session("parent"), &session("child"))).expect("a marker");
    assert!(block_on(has_managed_child_marker(&store, &session("child"))).expect("a bool"));
}
