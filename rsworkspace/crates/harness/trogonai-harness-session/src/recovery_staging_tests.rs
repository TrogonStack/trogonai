use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{LeafName, Mode};
use trogonai_harness_host::{CancelToken, Clock, Entropy, Timer};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use crate::durable_state::DurableSessionPreferences;
use crate::latest_publish::HeldCommitWait;
use crate::layout::WorkspaceRoot;
use crate::migration::MigrationSettings;
use crate::start::start_event_log_session;

use super::*;

/// How long a test is willing to wait for anything it holds.
const PATIENCE: Duration = Duration::from_millis(50);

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
            within: PATIENCE,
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
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    home
}

fn store_over(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let sessions = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable))
        .expect("a root under a fresh home");
    SessionStore::new(sessions, workspace(), Arc::new(Settings))
}

fn staging(store: &SessionStore) -> RecoveryStaging {
    block_on(RecoveryStaging::open(store)).expect("a writable sessions directory")
}

/// What is in a sessions root, leaving out the lock its starts take.
fn names(root: &SessionsRoot) -> Vec<String> {
    let sessions = root.sessions().expect("an open directory");
    let mut names: Vec<String> = block_on(sessions.handle().children())
        .expect("a readable directory")
        .into_iter()
        .map(|name| name.as_str().to_owned())
        .filter(|name| name != STAGED_SESSION_LOCK)
        .collect();
    names.sort();
    names
}

fn leaf(name: &str) -> LeafName {
    LeafName::new(name).expect("a static name")
}

#[test]
fn a_recovery_is_assembled_beside_the_sessions_rather_than_among_them() {
    let harness = Harness::new();
    let store = store_over(&home());
    let staging = staging(&store);

    let session = block_on(staging.start_session(state("recovered1"), &Options::default(), &harness.host()))
        .expect("a session in the staging directory");

    assert_eq!(names(store.root()), vec![STAGING_DIR.to_owned()]);
    assert_eq!(names(staging.root()), vec!["recovered1".to_owned()]);
    assert!(session.stands_in(staging.root().display_root()));

    drop(session);
    block_on(staging.close(&harness.tracer));
}

#[test]
fn a_staging_directory_whose_sessions_have_all_moved_on_is_taken_away() {
    let harness = Harness::new();
    let store = store_over(&home());
    let staging = staging(&store);
    let session = block_on(staging.start_session(state("recovered1"), &Options::default(), &harness.host()))
        .expect("a session in the staging directory");
    block_on(staging.promote(&store, session.active_id())).expect("a staged session that is there to move");
    drop(session);

    block_on(staging.close(&harness.tracer));

    assert_eq!(names(store.root()), vec!["recovered1".to_owned()]);
}

#[test]
fn a_staged_session_moved_into_place_joins_the_sessions_it_was_kept_from() {
    let harness = Harness::new();
    let store = store_over(&home());
    let staging = staging(&store);
    let session = block_on(staging.start_session(state("recovered1"), &Options::default(), &harness.host()))
        .expect("a session in the staging directory");

    let promotion =
        block_on(staging.promote(&store, session.active_id())).expect("a staged session that is there to move");

    assert_eq!(promotion, RecoveryPromotionStatus::Promoted);
    assert!(names(staging.root()).is_empty());
    assert_eq!(
        names(store.root()),
        vec!["recovered1".to_owned(), STAGING_DIR.to_owned()]
    );

    drop(session);
    block_on(staging.close(&harness.tracer));
}

#[test]
fn moving_a_session_that_was_never_staged_finds_nothing_to_move() {
    let harness = Harness::new();
    let store = store_over(&home());
    let staging = staging(&store);

    let refused = block_on(staging.promote(&store, &SessionId::new("absent").expect("an id")));

    assert!(refused.is_err());
    assert!(names(store.root()).contains(&STAGING_DIR.to_owned()));

    block_on(staging.close(&harness.tracer));
}

#[test]
fn what_an_earlier_recovery_left_staged_goes_before_the_next_one_starts() {
    let harness = Harness::new();
    let home = home();
    let store = store_over(&home);
    let abandoned = staging(&store);
    let session = block_on(abandoned.start_session(state("halfdone"), &Options::default(), &harness.host()))
        .expect("a session in the staging directory");
    drop(session);
    drop(abandoned);

    let staging = staging(&store);
    assert_eq!(names(staging.root()), vec!["halfdone".to_owned()]);
    block_on(staging.clean_abandoned(&harness.tracer)).expect("a writable staging directory");

    assert!(names(staging.root()).is_empty());
    block_on(staging.close(&harness.tracer));
}

#[test]
fn a_name_no_session_could_have_is_left_for_whoever_put_it_there() {
    let harness = Harness::new();
    let store = store_over(&home());
    let staging = staging(&store);
    let staged = staging.root().sessions().expect("an open directory");
    block_on(staged.child(&leaf("scratch+pad"))).expect("a directory beside the sessions");

    block_on(staging.clean_abandoned(&harness.tracer)).expect("a writable staging directory");

    assert_eq!(names(staging.root()), vec!["scratch+pad".to_owned()]);
}

#[test]
fn a_staged_session_nobody_will_promote_goes_with_everything_under_it() {
    let harness = Harness::new();
    let store = store_over(&home());
    let staging = staging(&store);
    let session = block_on(staging.start_session(state("recovered1"), &Options::default(), &harness.host()))
        .expect("a session in the staging directory");

    let disposition = block_on(staging.discard(session, &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Discarded);
    assert!(names(staging.root()).is_empty());
    block_on(staging.close(&harness.tracer));
}

#[test]
fn a_session_standing_among_the_sessions_is_not_thrown_away_by_the_staging() {
    let harness = Harness::new();
    let store = store_over(&home());
    let staging = staging(&store);
    let session = block_on(start_event_log_session(
        &store,
        state("ordinary1"),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a session in the sessions directory");

    let disposition = block_on(staging.discard(session, &harness.tracer));

    assert_eq!(disposition, PristineDiscardDisposition::Retained);
    assert!(names(store.root()).contains(&"ordinary1".to_owned()));
}

#[test]
fn the_staging_directory_goes_once_nothing_is_left_in_it() {
    let harness = Harness::new();
    let store = store_over(&home());
    let staging = staging(&store);
    assert_eq!(names(store.root()), vec![STAGING_DIR.to_owned()]);

    block_on(staging.close(&harness.tracer));

    assert!(names(store.root()).is_empty());
}

#[test]
fn a_staging_directory_still_holding_something_stays_for_the_next_sweep() {
    let harness = Harness::new();
    let store = store_over(&home());
    let staging = staging(&store);
    let session = block_on(staging.start_session(state("halfdone"), &Options::default(), &harness.host()))
        .expect("a session in the staging directory");
    drop(session);

    block_on(staging.close(&harness.tracer));

    assert_eq!(names(store.root()), vec![STAGING_DIR.to_owned()]);
}

#[test]
fn only_one_recovery_at_a_time_may_stage_into_a_store() {
    let harness = Harness::new();
    let home = home();
    let store = store_over(&home);

    let held =
        block_on(store.acquire_recovery_staging_lock(PATIENCE, &harness.host())).expect("a lock nobody else holds");

    let sessions = store.root().sessions().expect("an open directory");
    let refused = block_on(sessions.lock(
        &leaf(STAGING_LOCK),
        PATIENCE,
        harness.clock.as_ref(),
        harness.timer.as_ref(),
        &harness.cancel,
    ));

    assert!(matches!(refused, Err(trogonai_harness_host::LockError::Busy)));
    drop(held);
}
