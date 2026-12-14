use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use trogonai_harness_host::private_state::counting::CountingPrivateDir;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode};
use trogonai_harness_types::recovery::{ModelRecoveryAction, ModelRecoveryCause};
use trogonai_harness_types::{ExecutionMemory, ModelId, Profile, ProviderId, UnixMillis, UserTurn};

use crate::durable::DurableBytes;
use crate::durable_state::{
    DurableSessionPreferences, DurableSessionState, ProviderAttempts, RecoveryCheckpoint, RecoveryToolState,
};
use crate::latest_publish::HeldCommitWait;
use crate::layout::WorkspaceRoot;
use crate::log_markers::OpenMode;
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;
use crate::start::start_writable_session_observing_latest;
use crate::turn_authority::TurnAuthority;

use super::*;

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(ModelId::new("model").unwrap())
    }
}

struct NoEntropy;
impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(9);
    }
}

struct Harness {
    home: Arc<MemoryPrivateDir>,
    store: SessionStore,
    clock: Arc<dyn Clock>,
    timer: FixedTimer,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
        let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/test", OpenMode::Writable)).unwrap();
        let clock = FixedClock::new();
        Self {
            home,
            store: SessionStore::new(root, WorkspaceRoot::new("/project").unwrap(), Arc::new(Settings)),
            clock: Arc::new(clock.clone()),
            timer: FixedTimer::on(clock),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: &self.timer,
            entropy: &NoEntropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    fn wait(&self) -> HeldCommitWait {
        HeldCommitWait {
            within: Duration::ZERO,
            clock: self.clock.clone(),
            timer: Arc::new(self.timer.clone()),
            cancel: self.cancel.clone(),
        }
    }

    fn start(&self, mut state: DurableSessionState) -> crate::start::StartedSession {
        let checkpoint = state.recovery_checkpoint.take();
        let mut started = block_on(start_writable_session_observing_latest(
            &self.store,
            state,
            &Options::default(),
            self.wait(),
            &self.host(),
        ))
        .unwrap();
        if let Some(checkpoint) = checkpoint {
            block_on(started.session.append_event(
                crate::loaded_writable::SessionUpdate::RecoveryCheckpointSet(crate::event_log::RecoveryCheckpointSet {
                    checkpoint,
                }),
                100,
                &self.tracer,
            ))
            .unwrap();
        }
        started
    }

    /// An event-log session, the format only an older runtime still leaves.
    fn start_event_log(&self, mut state: DurableSessionState) -> SessionId {
        let checkpoint = state.recovery_checkpoint.take();
        let mut session = block_on(crate::start::start_event_log_session(
            &self.store,
            state,
            &Options::default(),
            self.wait(),
            &self.host(),
        ))
        .unwrap();
        if let Some(checkpoint) = checkpoint {
            block_on(session.append_event(
                crate::event_log::Event::RecoveryCheckpointSet(Box::new(crate::event_log::RecoveryCheckpointSet {
                    checkpoint,
                })),
                UnixMillis::new(100),
                crate::log::FailedTailDisposition::RollbackBeforeAdapterContinue,
                &Options::default(),
                &self.host(),
            ))
            .unwrap();
        }
        session.active_id().clone()
    }

    fn state(&self, checkpoint: bool) -> DurableSessionState {
        let mut state = DurableSessionState::new(
            SessionId::new("prior").unwrap(),
            self.store.workspace_root().clone(),
            UnixMillis::new(100),
            DurableSessionPreferences::new(ModelId::new("model").unwrap()),
        );
        if checkpoint {
            state.recovery_checkpoint = Some(RecoveryCheckpoint {
                disposition: RecoveryCheckpointDisposition::Continuable,
                turn_id: NonZeroU64::new(1).unwrap(),
                user: UserTurn::new("unfinished"),
                assistant_source: DurableBytes::new("partial"),
                execution: ExecutionMemory::default(),
                cause: ModelRecoveryCause::NetworkInterrupted,
                action: ModelRecoveryAction::ContinuingResponse,
                tool_state: RecoveryToolState::Uncertain,
                authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("model").unwrap()),
                requested_fast_mode: false,
                fast_mode: false,
                attempts: ProviderAttempts::new(NonZeroUsize::new(3).unwrap()),
            });
        }
        state
    }
}

#[test]
fn an_idle_checkpoint_is_observed_without_changing_its_journal_or_ownership() {
    let h = Harness::new();
    let started = h.start(h.state(true));
    let id = started.session.active_id().clone();
    assert_eq!(
        block_on(h.store.observe_interrupted_session(&id, &h.host())),
        InterruptedObservation::Busy
    );
    drop(started);
    let session_dir = h
        .home
        .dir(Profile::DIR_NAME)
        .unwrap()
        .dir(Profile::SESSIONS_DIR)
        .unwrap()
        .dir(id.as_str())
        .unwrap();
    let before = session_dir.read("events.jsonl").unwrap();
    assert_eq!(
        block_on(h.store.observe_interrupted_session(&id, &h.host())),
        InterruptedObservation::Interrupted
    );
    assert_eq!(session_dir.read("events.jsonl").unwrap(), before);
    let writer = block_on(h.store.root().open_writable_session_dir(&id, Duration::ZERO, &h.host()))
        .expect("the observer released ownership");
    drop(writer);
}

#[test]
fn a_held_commit_boundary_or_cancelled_observer_is_unavailable() {
    let h = Harness::new();
    let id = h.start_event_log(h.state(true));
    let dir = h
        .home
        .dir(Profile::DIR_NAME)
        .unwrap()
        .dir(Profile::SESSIONS_DIR)
        .unwrap()
        .dir(id.as_str())
        .unwrap();
    let lock = crate::log::commit_lock_name();
    dir.hold_lock(lock.as_str());
    assert_eq!(
        block_on(h.store.observe_interrupted_session(&id, &h.host())),
        InterruptedObservation::Unavailable
    );
    dir.release_lock(lock.as_str());
    h.cancel.cancel();
    assert_eq!(
        block_on(h.store.observe_interrupted_session(&id, &h.host())),
        InterruptedObservation::Unavailable
    );
}

#[test]
fn closed_history_only_wrong_workspace_and_oversized_sessions_do_not_hint() {
    for case in 0..4 {
        let h = Harness::new();
        let mut state = h.state(case != 0);
        match case {
            1 => state.recovery_checkpoint.as_mut().unwrap().disposition = RecoveryCheckpointDisposition::HistoryOnly,
            2 => state.workspace_root = WorkspaceRoot::new("/elsewhere").unwrap(),
            3 => {
                state.recovery_checkpoint.as_mut().unwrap().assistant_source =
                    DurableBytes::new("x".repeat(MAX_OBSERVATION_BYTES))
            }
            _ => {}
        }
        let id = if case == 3 {
            h.start_event_log(state)
        } else {
            let started = h.start(state);
            started.session.active_id().clone()
        };
        let observed = block_on(h.store.observe_interrupted_session(&id, &h.host()));
        assert_eq!(
            observed,
            if case == 3 {
                InterruptedObservation::Unavailable
            } else {
                InterruptedObservation::Ineligible
            }
        );
    }
}

#[test]
fn oversized_observation_does_not_read_the_complete_log_before_refusing() {
    let h = Harness::new();
    let mut state = h.state(true);
    state.recovery_checkpoint.as_mut().unwrap().assistant_source =
        DurableBytes::new("x".repeat(MAX_OBSERVATION_BYTES * 2));
    let id = h.start_event_log(state);
    let counting = CountingPrivateDir::wrap(h.home.clone());
    let root = block_on(SessionsRoot::from_home(
        counting.as_ref(),
        "/home/test",
        OpenMode::ReadOnly,
    ))
    .unwrap();
    let store = SessionStore::new(root, h.store.workspace_root().clone(), Arc::new(Settings));
    counting.reset();
    assert_eq!(
        block_on(store.observe_interrupted_session(&id, &h.host())),
        InterruptedObservation::Unavailable
    );
    assert!(
        counting.tally().read.0 <= (MAX_OBSERVATION_BYTES + 64 * 1024) as u64,
        "oversized observation read {} bytes",
        counting.tally().read.0
    );
}

#[test]
fn a_conversation_log_over_the_bound_is_refused_before_it_is_read() {
    let h = Harness::new();
    let started = h.start(h.state(true));
    let id = started.session.active_id().clone();
    drop(started);
    let session_dir = h
        .home
        .dir(Profile::DIR_NAME)
        .unwrap()
        .dir(Profile::SESSIONS_DIR)
        .unwrap()
        .dir(id.as_str())
        .unwrap();
    let mut log = session_dir.read("events.jsonl").unwrap();
    log.resize(MAX_OBSERVATION_BYTES * 2, b'\n');
    session_dir.put_file("events.jsonl", log, Mode::PRIVATE_FILE);
    let counting = CountingPrivateDir::wrap(h.home.clone());
    let root = block_on(SessionsRoot::from_home(
        counting.as_ref(),
        "/home/test",
        OpenMode::ReadOnly,
    ))
    .unwrap();
    let store = SessionStore::new(root, h.store.workspace_root().clone(), Arc::new(Settings));
    counting.reset();

    assert_eq!(
        block_on(store.observe_interrupted_session(&id, &h.host())),
        InterruptedObservation::Unavailable
    );
    assert!(
        counting.tally().read.0 <= 64 * 1024,
        "an oversized conversation log was read: {} bytes",
        counting.tally().read.0
    );
}

#[test]
fn startup_capture_retains_the_prior_identity_after_fresh_publication() {
    let h = Harness::new();
    let prior = h.start(h.state(true));
    assert!(prior.prior_latest.is_none());
    drop(prior);
    let mut fresh = h.state(false);
    fresh.id = SessionId::new("fresh").unwrap();
    fresh.updated_at = UnixMillis::new(200);
    let started = h.start(fresh);
    assert_eq!(started.prior_latest.unwrap().session_id.as_str(), "prior");
    assert_eq!(
        block_on(h.store.latest_pointer(h.store.workspace_root()))
            .unwrap()
            .unwrap()
            .session_id
            .as_str(),
        "fresh"
    );
}
