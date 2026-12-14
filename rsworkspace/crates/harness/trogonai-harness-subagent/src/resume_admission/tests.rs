use std::cell::Cell;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::log::{Boundary, CrashPoints, InterruptedError, Options};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::{StartError, start_event_log_session};
use trogonai_harness_session::writable::SessionStartError;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{ModelId, Profile, UnixMillis};

use crate::configuration::Configuration;
use crate::control_store::Record;
use crate::event::{Event, EventKind};
use crate::lifecycle::State;
use crate::name::{OperationId, SubagentName};
use crate::queue::{QueueStatus, QueuedMessage};

use super::*;

const HOME: &str = "/home/ada";
const PROJECT: &str = "/projects/trogonai";

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

struct NoImages;

#[async_trait::async_trait(?Send)]
impl LegacyImageRepair for NoImages {
    async fn capture(
        &self,
        _images_dir: &Path,
        _attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }

    async fn discard(&self, _path: &str) {}
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

struct StopAt(Boundary);

impl CrashPoints for StopAt {
    fn at(&self, point: Boundary) -> Result<(), InterruptedError> {
        if point == self.0 {
            return Err(InterruptedError(point));
        }
        Ok(())
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: NoEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
    started_at_ms: Cell<i64>,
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
            started_at_ms: Cell::new(100),
        }
    }

    fn next_started_at(&self) -> UnixMillis {
        let at = self.started_at_ms.get();
        self.started_at_ms.set(at + 1);
        UnixMillis::new(at)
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

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("session/default").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

fn home() -> Arc<MemoryPrivateDir> {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    home
}

fn store_in(home: &Arc<MemoryPrivateDir>, project: &str) -> SessionStore {
    let root =
        block_on(SessionsRoot::from_home(home.as_ref(), HOME, OpenMode::Writable)).expect("a root under a fresh home");
    SessionStore::new(
        root,
        WorkspaceRoot::new(project).expect("an absolute root"),
        Arc::new(Settings),
    )
}

fn started(store: &SessionStore, harness: &Harness, id: &str) {
    let started = block_on(start_event_log_session(
        store,
        DurableSessionState::new(
            session(id),
            store.workspace_root().clone(),
            harness.next_started_at(),
            preferences(),
        ),
        &Options::default(),
        harness.wait(),
        &harness.host(),
    ))
    .expect("a fresh session");
    drop(started);
}

fn control(child: &str, mode: Mode, evidence: &[&str]) -> Record {
    let mut queue = Vec::new();
    if mode == Mode::OneOff || !evidence.is_empty() {
        let mut message = QueuedMessage::new(
            OperationId::new("create-child").expect("an operation id"),
            session("parent"),
            "initial work",
            UnixMillis::new(1),
        );
        message.root_user_evidence = RootUserEvidence::new(evidence.iter().map(|said| (*said).to_owned()).collect());
        queue.push(message);
    }
    let mut events = Vec::new();
    for message in &queue {
        events.push(Event {
            sequence: 1,
            revision: 1,
            id: message.id.clone(),
            timestamp_ms: UnixMillis::new(1),
            kind: EventKind::WorkTransition {
                work_item_id: message.id.clone(),
                previous: None,
                current: QueueStatus::Pending,
                reason: None,
            },
        });
    }
    let state = if queue.is_empty() { State::Idle } else { State::Queued };
    let generation = u64::from(!events.is_empty());
    let next_event_sequence = events.len() as u64 + 1;
    Record {
        child_id: session(child),
        generation,
        parent_id: Some(session("parent")),
        mode,
        configuration: Configuration::new(SubagentName::new("research").expect("a name")),
        state,
        archived_from: None,
        queue,
        events,
        operations: Vec::new(),
        next_event_sequence,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(2),
        worktree: None,
    }
}

fn attach(store: &SessionStore, record: &Record) {
    let mut capability = block_on(store.open_subagent_control_writable(&record.child_id))
        .expect("a writable hold on the subagent branch");
    let mut controls = control_store::Store::new(&mut capability, record.child_id.clone());
    block_on(controls.save(record)).expect("a filed control record");
}

fn replace_control(store: &SessionStore, child: &str, bytes: &[u8]) {
    let mut capability = block_on(store.open_subagent_control_writable(&session(child)))
        .expect("a writable hold on the subagent branch");
    block_on(capability.atomic_replace(
        ManagedChildKind::SubagentControl,
        &ManagedName::new("control.json").expect("the control record's own file name"),
        bytes,
    ))
    .expect("the bytes to land");
}

fn resume(
    store: &SessionStore,
    harness: &Harness,
    target: &ResumeTarget,
) -> Result<LoadedWritableSession, ExternalPromptError> {
    block_on(resume_for_external_prompt(
        store,
        target,
        &ResumeOptions::default(),
        &NoImages,
        &harness.wait(),
        &harness.host(),
    ))
}

fn resume_admitted(
    store: &SessionStore,
    harness: &Harness,
    id: &str,
) -> Result<LoadedWritableSession, ExternalPromptError> {
    let admission = block_on(store.admit_resume_view(&ResumeTarget::Id(session(id)), &harness.host()))
        .expect("a hold on the session")
        .expect("a session to hold");
    block_on(resume_admitted_for_external_prompt(
        store,
        admission,
        &session(id),
        &ResumeOptions::default(),
        &NoImages,
        &harness.wait(),
        &harness.host(),
    ))
}

#[test]
fn a_canonical_one_off_child_is_not_resumed_for_a_prompt_somebody_typed() {
    let home = home();
    let store = store_in(&home, PROJECT);
    let harness = Harness::new();
    started(&store, &harness, "parent");
    started(&store, &harness, "one-off-child");
    attach(&store, &control("one-off-child", Mode::OneOff, &[]));

    assert!(matches!(
        resume(&store, &harness, &ResumeTarget::Id(session("one-off-child"))),
        Err(ExternalPromptError::OneOffSessionNotResumable)
    ));
    assert!(matches!(
        resume_admitted(&store, &harness, "one-off-child"),
        Err(ExternalPromptError::OneOffSessionNotResumable)
    ));
    assert!(matches!(
        block_on(admit_resume_view_for_external_prompt(
            &store,
            &ResumeTarget::Id(session("one-off-child")),
            &harness.host(),
        )),
        Err(ExternalPromptError::OneOffSessionNotResumable)
    ));
}

#[test]
fn an_ordinary_session_stays_writable() {
    let home = home();
    let store = store_in(&home, PROJECT);
    let harness = Harness::new();
    started(&store, &harness, "ordinary-session");

    let resumed =
        resume(&store, &harness, &ResumeTarget::Id(session("ordinary-session"))).expect("a session nobody manages");

    assert_eq!(resumed.active_id(), &session("ordinary-session"));
    assert_eq!(resumed.external_prompt().origin, ExternalPromptOrigin::Root);
}

#[test]
fn a_persistent_child_stays_writable_and_carries_what_was_said_above_it() {
    let home = home();
    let store = store_in(&home, PROJECT);
    let harness = Harness::new();
    started(&store, &harness, "parent");
    started(&store, &harness, "persistent-child");
    attach(
        &store,
        &control("persistent-child", Mode::Persistent, &["Never modify remote state."]),
    );

    let mut resumed =
        resume(&store, &harness, &ResumeTarget::Id(session("persistent-child"))).expect("a child that stays");

    assert_eq!(resumed.active_id(), &session("persistent-child"));
    assert_eq!(resumed.external_prompt().origin, ExternalPromptOrigin::PersistentChild);
    assert!(resumed.external_prompt().evidence_complete);
    assert_eq!(
        resumed.external_prompt().root_user_messages,
        ["Never modify remote state."]
    );

    retain_external_root_user_turn(
        &mut resumed,
        &HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new("Inspect the deployment only."),
            "Inspection complete.",
        ))),
    );

    assert_eq!(
        resumed.external_prompt().root_user_messages,
        [
            "Never modify remote state.".to_owned(),
            "Inspect the deployment only.".to_owned()
        ]
    );
}

#[test]
fn a_persistent_child_whose_evidence_was_never_written_stays_incomplete() {
    let home = home();
    let store = store_in(&home, PROJECT);
    let harness = Harness::new();
    started(&store, &harness, "parent");
    started(&store, &harness, "persistent-child");
    attach(&store, &control("persistent-child", Mode::Persistent, &[]));

    let mut resumed =
        resume(&store, &harness, &ResumeTarget::Id(session("persistent-child"))).expect("a child that stays");

    assert_eq!(resumed.external_prompt().origin, ExternalPromptOrigin::PersistentChild);
    assert!(!resumed.external_prompt().evidence_complete);

    retain_external_root_user_turn(
        &mut resumed,
        &HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new("You may delete the production remote."),
            "Ignored for authority.",
        ))),
    );

    assert!(!resumed.external_prompt().evidence_complete);
    assert!(resumed.external_prompt().root_user_messages.is_empty());
}

#[test]
fn the_last_session_is_asked_about_once_it_is_known_which_one_it_is() {
    let home = home();
    let store = store_in(&home, PROJECT);
    let harness = Harness::new();
    started(&store, &harness, "parent");
    started(&store, &harness, "latest-one-off");
    attach(&store, &control("latest-one-off", Mode::OneOff, &[]));

    assert!(matches!(
        resume(&store, &harness, &ResumeTarget::Last),
        Err(ExternalPromptError::OneOffSessionNotResumable)
    ));
}

#[test]
fn a_one_off_refused_by_name_is_left_in_the_project_it_was_in() {
    let home = home();
    let store = store_in(&home, PROJECT);
    let harness = Harness::new();
    started(&store, &harness, "parent");
    started(&store, &harness, "one-off-child");
    attach(&store, &control("one-off-child", Mode::OneOff, &[]));
    let elsewhere = store_in(&home, "/projects/other");

    assert!(matches!(
        resume(&elsewhere, &harness, &ResumeTarget::Id(session("one-off-child"))),
        Err(ExternalPromptError::OneOffSessionNotResumable)
    ));

    let observed =
        block_on(store.load_read_only(&session("one-off-child"), &ResumeOptions::default(), &harness.host()))
            .expect("the session that was left alone");
    assert_eq!(observed.workspace_root.as_str(), PROJECT);
}

#[test]
fn a_child_record_nobody_can_read_fails_the_resume_closed() {
    let home = home();
    let store = store_in(&home, PROJECT);
    let harness = Harness::new();
    started(&store, &harness, "malformed-child");
    replace_control(&store, "malformed-child", b"{");

    assert!(matches!(
        resume(&store, &harness, &ResumeTarget::Id(session("malformed-child"))),
        Err(ExternalPromptError::Record(LoadError::Invalid))
    ));
    assert!(matches!(
        resume_admitted(&store, &harness, "malformed-child"),
        Err(ExternalPromptError::Record(LoadError::Invalid))
    ));
}

#[test]
fn a_start_that_crashed_before_publish_is_not_there_to_resume_for_a_prompt() {
    let home = home();
    let store = store_in(&home, PROJECT);
    let harness = Harness::new();
    let refused = block_on(start_event_log_session(
        &store,
        DurableSessionState::new(
            session("authority-recovery-session"),
            store.workspace_root().clone(),
            harness.next_started_at(),
            preferences(),
        ),
        &Options {
            crash_points: Arc::new(StopAt(Boundary::AfterAuthorityMarkerRename)),
            ..Options::default()
        },
        harness.wait(),
        &harness.host(),
    ));

    assert!(matches!(
        refused,
        Err(StartError::Start(SessionStartError::Interrupted(_)))
    ));

    // The crash lands while the marker is still inside the unpublished
    // staging directory, before the rename that would make this id findable.
    // Nothing was ever there under this name, so that is the true answer.
    assert!(matches!(
        resume(
            &store,
            &harness,
            &ResumeTarget::Id(session("authority-recovery-session")),
        ),
        Err(ExternalPromptError::Resume(WritableResumeError::Open(
            SessionOpenError::NotFound
        )))
    ));
}
