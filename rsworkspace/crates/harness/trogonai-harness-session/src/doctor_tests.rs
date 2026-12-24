use std::num::NonZeroU64;
use std::num::NonZeroUsize;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::LeafName;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::counting::CountingPrivateDir;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::execution::{ExecutionMemory, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{
    ContentHash, ImageAttachment, ModelId, ModelRecoveryAction, ModelRecoveryCause, Profile, ProviderId, UnixMillis,
};

use crate::conversation_event::{ConversationCheckpoint, ConversationEvent, ConversationUser};
use crate::conversation_storage::write_conversation_recovery_state;
use crate::durable::DurableBytes;
use crate::turn_authority::TurnAuthority;

use crate::durable_state::{
    DurableHistory, DurableSessionPreferences, DurableSessionState, ProviderAttempts, RecoveryCheckpoint,
    RecoveryCheckpointDisposition, RecoveryToolState,
};
use crate::event_log_session::write_event_log_session;
use crate::latest_publish::HeldCommitWait;
use crate::layout::WorkspaceRoot;
use crate::log::{AuthorityResolutionError, Boundary, CrashPoints, InterruptedError, Options};
use crate::log_markers::AUTHORITY_INTENT_FILE;
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;
use crate::store::SnapshotLeaf;

use super::*;

const ONE: &str = "0123456789abcdef0123456789abcdef";
const TWO: &str = "fedcba9876543210fedcba9876543210";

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

fn session_id(id: &str) -> SessionId {
    SessionId::new(id).expect("a session id")
}

fn state(id: &str) -> DurableSessionState {
    DurableSessionState::new(session_id(id), workspace(), UnixMillis::new(100), preferences())
}

fn home() -> (Arc<MemoryPrivateDir>, Arc<MemoryPrivateDir>) {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    (home, sessions)
}

fn store_over(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable))
        .expect("a root under a fresh home");
    SessionStore::new(root, workspace(), Arc::new(Settings))
}

fn findings(store: &SessionStore, harness: &Harness) -> Vec<DoctorIssueKind> {
    report_of(store, harness, None)
        .diagnostics
        .into_iter()
        .map(|diagnostic| diagnostic.kind)
        .collect()
}

fn report_of(store: &SessionStore, harness: &Harness, limit: Option<usize>) -> DoctorInspectionResult {
    let host = harness.host();
    let inspection = Inspection {
        options: DoctorInspectionOptions::default(),
        host: &host,
    };
    block_on(inspect(store, &inspection, limit))
}

/// A session an older runtime stored as an event log.
fn started(store: &SessionStore, harness: &Harness, id: &str) {
    let directory = block_on(
        store
            .root()
            .require_writable()
            .expect("a writable root")
            .child(&LeafName::new(id).expect("a directory name")),
    )
    .expect("a session directory");
    block_on(write_event_log_session(&directory, &state(id), harness.host().entropy));
}

#[test]
fn a_store_with_nowhere_to_keep_sessions_has_nothing_to_report() {
    let store = SessionStore::new(SessionsRoot::absent("/home/ada"), workspace(), Arc::new(Settings));
    let harness = Harness::new();

    let report = report_of(&store, &harness, None);

    assert_eq!(report, DoctorInspectionResult::default());
}

#[test]
fn a_session_nobody_has_touched_since_it_was_started_is_sound() {
    let (home, _sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");

    let report = report_of(&store, &harness, None);

    assert_eq!(report.diagnostics, Vec::new());
    assert_eq!(report.inspected_count, 1);
    assert!(!report.truncated);
}

#[test]
fn a_directory_that_says_nothing_at_all_names_no_owner() {
    let (home, sessions) = home();
    sessions.put_dir("s1", FileMode::PRIVATE_DIR);
    let store = store_over(&home);
    let harness = Harness::new();

    assert_eq!(findings(&store, &harness), vec![DoctorIssueKind::MissingAuthority]);
}

#[test]
fn a_log_prepared_before_an_owner_was_written_is_a_creation_that_stopped() {
    let (home, sessions) = home();
    sessions
        .put_dir("s1", FileMode::PRIVATE_DIR)
        .put_file(EVENTS_FILE, "", FileMode::PRIVATE_FILE);
    let store = store_over(&home);
    let harness = Harness::new();

    assert_eq!(
        findings(&store, &harness),
        vec![DoctorIssueKind::AuthorityLessCreationOrphan]
    );
}

#[test]
fn a_fence_still_standing_is_a_handover_that_did_not_finish() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    let session_dir = block_on(store.open_session_dir(&session_id("s1"))).expect("the session that was just started");
    drop(session_dir);
    sessions.put_dir("s1", FileMode::PRIVATE_DIR).put_file(
        AUTHORITY_INTENT_FILE,
        r#"{"schema_version":1}"#,
        FileMode::PRIVATE_FILE,
    );

    assert_eq!(
        findings(&store, &harness),
        vec![DoctorIssueKind::InvalidAuthorityTransition]
    );
}

#[test]
fn a_handover_written_down_and_not_finished_is_still_in_flight() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    sessions.put_dir("s1", FileMode::PRIVATE_DIR).put_file(
            AUTHORITY_INTENT_FILE,
            format!(
                r#"{{"schema_version":1,"session_id":"s1","operation_id":"{TWO}","kind":"session_create","authority_id":"{ONE}","prior":null,"proposed":{{"storage_format":"event_log_v1","log_generation":"{ONE}","through_seq":3,"through_event_id":"{TWO}","through_event_log_bytes":512}}}}"#
            ),
            FileMode::PRIVATE_FILE,
        );

    assert_eq!(
        findings(&store, &harness),
        vec![DoctorIssueKind::AuthorityTransitionPending]
    );
}

#[test]
fn an_owner_that_names_another_session_owns_nothing_here() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    started(&store, &harness, "s2");
    let stolen = block_on(async {
        let dir = store
            .open_session_dir(&session_id("s2"))
            .await
            .expect("the second session");
        read_optional_session_file(dir.as_ref(), "authority.json", 16 * 1024)
            .await
            .expect("a marker that reads")
            .expect("a marker")
    });
    sessions
        .put_dir("s1", FileMode::PRIVATE_DIR)
        .put_file("authority.json", stolen, FileMode::PRIVATE_FILE);

    let kinds = findings(&store, &harness);

    assert!(kinds.contains(&DoctorIssueKind::InvalidAuthority));
}

#[test]
fn a_walk_that_stops_early_says_that_it_stopped() {
    let (home, sessions) = home();
    sessions.put_dir("s1", FileMode::PRIVATE_DIR);
    sessions.put_dir("s2", FileMode::PRIVATE_DIR);
    let store = store_over(&home);
    let harness = Harness::new();

    let report = report_of(&store, &harness, Some(1));

    assert_eq!(report.inspected_count, 1);
    assert!(report.truncated);
    assert_eq!(report.diagnostics.len(), 1);
}

#[test]
fn what_a_project_points_at_is_not_itself_a_session() {
    let (home, sessions) = home();
    sessions.put_dir(LATEST_SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let store = store_over(&home);
    let harness = Harness::new();

    let report = report_of(&store, &harness, None);

    assert_eq!(report.inspected_count, 0);
    assert_eq!(report.diagnostics, Vec::new());
}

#[test]
fn a_session_the_report_named_is_swept_when_it_is_asked_to_be() {
    let (home, _sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");

    let swept =
        block_on(cleanup_for_doctor(store.root(), &session_id("s1"), &harness.host())).expect("the session swept");

    assert_eq!(swept.removed, 0);
    assert_eq!(swept.report_only, 0);
}

#[test]
fn a_session_whose_handover_is_still_in_flight_is_left_for_whoever_asked_for_it() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    sessions.put_dir("s1", FileMode::PRIVATE_DIR).put_file(
            AUTHORITY_INTENT_FILE,
            format!(
                r#"{{"schema_version":1,"session_id":"s1","operation_id":"{TWO}","kind":"session_create","authority_id":"{ONE}","prior":null,"proposed":{{"storage_format":"event_log_v1","log_generation":"{ONE}","through_seq":3,"through_event_id":"{TWO}","through_event_log_bytes":512}}}}"#
            ),
            FileMode::PRIVATE_FILE,
        );

    let refused = block_on(cleanup_for_doctor(store.root(), &session_id("s1"), &harness.host()));

    assert!(matches!(
        refused,
        Err(SessionResumeError::Authority(
            AuthorityResolutionError::BoundaryUnavailable
        ))
    ));
}

#[test]
fn a_name_no_session_answers_to_has_nothing_to_sweep() {
    let (home, _sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();

    let refused = block_on(cleanup_for_doctor(store.root(), &session_id("nobody"), &harness.host()));

    assert!(matches!(
        refused,
        Err(SessionResumeError::Open(SessionOpenError::NotFound))
    ));
}

/// A session in the conversation format, the one every new session is written in.
fn started_conversation(store: &SessionStore, harness: &Harness, id: &str) {
    drop(
        block_on(crate::start::start_writable_session(
            store,
            state(id),
            &Options::default(),
            harness.wait(),
            &harness.host(),
        ))
        .expect("a fresh session"),
    );
}

#[test]
fn a_conversation_session_left_as_written_has_nothing_wrong_with_it() {
    let (home, _sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");

    assert!(findings(&store, &harness).is_empty());
}

#[test]
fn a_conversation_log_cut_off_mid_frame_is_found_and_swept_back_to_its_last_whole_frame() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    let dir = sessions.dir("c1").expect("the session directory");
    let mut torn = dir.read(EVENTS_FILE).expect("the log");
    torn.extend_from_slice(b"{\"torn");
    dir.put_file(EVENTS_FILE, torn, FileMode::PRIVATE_FILE);

    assert_eq!(findings(&store, &harness), [DoctorIssueKind::CleanupCandidate]);

    let swept = block_on(cleanup_for_doctor(store.root(), &session_id("c1"), &harness.host()))
        .expect("the sweep the finding asks for");

    assert_eq!(swept.removed, 1);
    assert!(findings(&store, &harness).is_empty());
}

/// A conversation session whose last turn was cut off: the log ends after the
/// user's message, and a recovery checkpoint of the given cause stands for it.
fn started_with_open_turn(
    store: &SessionStore,
    sessions: &MemoryPrivateDir,
    harness: &Harness,
    cause: ModelRecoveryCause,
) -> u64 {
    started_conversation(store, harness, "c1");
    let dir = sessions.dir("c1").expect("the session directory");
    let private = PrivateStore::new(dir);
    let seq = block_on(async {
        let file = crate::log::open_managed_file(private.handle().as_ref(), EVENTS_FILE, OpenMode::Writable)
            .await
            .expect("the log opens for writing");
        let mut writer = crate::conversation_writer::ConversationWriter::open_with_replay_scan(file, None, &private)
            .await
            .expect("the log is a whole one");
        let user = writer
            .append(
                1,
                ConversationEvent::User(ConversationUser {
                    text: "keep going".to_owned(),
                    images: Vec::new(),
                    work_id: None,
                    message_id: None,
                    operations: Vec::new(),
                }),
            )
            .await
            .expect("the user's message is written");
        // The writer keeps an open turn only back to its last context checkpoint.
        writer
            .append(
                2,
                ConversationEvent::ContextCheckpoint(ConversationCheckpoint {
                    covers_through_seq: user,
                    summary: "so far".to_owned(),
                }),
            )
            .await
            .expect("the checkpoint is written")
    });
    let checkpoint = RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(1).expect("a turn id"),
        user: UserTurn::new("keep going"),
        assistant_source: DurableBytes::new("partial"),
        execution: ExecutionMemory::default(),
        cause,
        action: ModelRecoveryAction::RetryingRequest,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, preferences().model),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).expect("three attempts")),
    };
    block_on(write_conversation_recovery_state(&private, Some(&checkpoint), seq))
        .expect("the checkpoint is bound to the open turn");
    seq
}

#[test]
fn an_open_turn_a_recovery_checkpoint_stands_for_is_not_reported_because_a_sweep_leaves_it() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_with_open_turn(&store, &sessions, &harness, ModelRecoveryCause::NetworkInterrupted);

    let swept = block_on(cleanup_for_doctor(store.root(), &session_id("c1"), &harness.host()))
        .expect("the sweep settles nothing of it");

    assert_eq!(swept.removed, 0);
    assert!(
        findings(&store, &harness).is_empty(),
        "a finding the sweep cannot clear would be reported on every run"
    );
}

#[test]
fn an_open_turn_nothing_stands_for_is_reported_and_the_sweep_closes_it() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    let seq = started_with_open_turn(&store, &sessions, &harness, ModelRecoveryCause::NetworkInterrupted);
    block_on(write_conversation_recovery_state(
        &PrivateStore::new(sessions.dir("c1").expect("the session directory")),
        None,
        seq,
    ))
    .expect("the checkpoint is cleared");

    assert_eq!(findings(&store, &harness), [DoctorIssueKind::CleanupCandidate]);

    let swept = block_on(cleanup_for_doctor(store.root(), &session_id("c1"), &harness.host()))
        .expect("the sweep the finding asks for");

    assert_eq!(swept.removed, 1);
    assert!(findings(&store, &harness).is_empty());
}

#[test]
fn an_open_turn_that_is_a_prepared_compaction_is_reported_and_the_sweep_restores_it() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_with_open_turn(&store, &sessions, &harness, ModelRecoveryCause::CompactionPrepared);

    assert_eq!(findings(&store, &harness), [DoctorIssueKind::CleanupCandidate]);

    let swept = block_on(cleanup_for_doctor(store.root(), &session_id("c1"), &harness.host()))
        .expect("the sweep the finding asks for");

    assert_eq!(swept.removed, 1);
    assert!(findings(&store, &harness).is_empty());
}

#[test]
fn sweeping_a_conversation_session_with_nothing_to_settle_removes_nothing() {
    let (home, _sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");

    let swept = block_on(cleanup_for_doctor(store.root(), &session_id("c1"), &harness.host()))
        .expect("a sound session is swept");

    assert_eq!(swept.removed, 0);
    assert!(findings(&store, &harness).is_empty());
}

#[test]
fn a_conversation_log_that_does_not_read_back_is_reported() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    let dir = sessions.dir("c1").expect("the session directory");
    dir.put_file(EVENTS_FILE, b"garbage\n".to_vec(), FileMode::PRIVATE_FILE);

    assert_eq!(findings(&store, &harness), [DoctorIssueKind::CanonicalStateInvalid]);
}

#[test]
fn session_metadata_that_reads_as_no_format_is_reported_as_unreadable_not_as_ownerless() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    let dir = sessions.dir("c1").expect("the session directory");
    dir.put_file(MANIFEST_FILE, b"not json".to_vec(), FileMode::PRIVATE_FILE);

    assert!(
        block_on(store.load_read_only(&session_id("c1"), &ResumeOptions::default(), &harness.host())).is_err(),
        "reading the session refuses it"
    );
    assert_eq!(findings(&store, &harness), [DoctorIssueKind::CanonicalStateInvalid]);
}

/// Something watching that stops a run at one named point.
struct StopsAt(Boundary);

impl CrashPoints for StopsAt {
    fn at(&self, point: Boundary) -> Result<(), InterruptedError> {
        if point == self.0 {
            return Err(InterruptedError(point));
        }
        Ok(())
    }
}

/// Starts a session and stops it at `point`, which is what a run that died there leaves behind.
fn start_that_dies_at(store: &SessionStore, harness: &Harness, point: Boundary) {
    let options = Options {
        crash_points: Arc::new(StopsAt(point)),
        ..Options::default()
    };
    let started = block_on(
        store
            .root()
            .start_conversation_session(state("s1"), &options, &harness.host()),
    );
    assert!(
        matches!(
            started,
            Err(crate::writable::SessionStartError::Interrupted(InterruptedError(stopped))) if stopped == point
        ),
        "setup: the start stopped at {point}"
    );
}

/// Takes the lock a start holds while it makes its staging directory, as `doctor` and a live start do.
fn holding_staging_starts(sessions: &Arc<MemoryPrivateDir>, host: &SessionHost<'_>) -> PrivateFileLock {
    block_on(PrivateStore::new(sessions.clone()).lock(
        &LeafName::new(STAGED_SESSION_LOCK).expect("the staging lock's name"),
        Duration::ZERO,
        host.clock.as_ref(),
        host.timer,
        host.cancel,
    ))
    .expect("nobody else holds it")
}

fn staging_names(sessions: &Arc<MemoryPrivateDir>) -> Vec<String> {
    block_on(sessions.children())
        .expect("the sessions directory lists")
        .into_iter()
        .map(|name| name.as_str().to_owned())
        .filter(|name| name.starts_with(STAGED_SESSION_PREFIX))
        .collect()
}

#[test]
fn a_start_that_died_before_publishing_is_found_and_removed() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    start_that_dies_at(&store, &harness, Boundary::BeforeStagedSessionPublish);
    assert_eq!(
        staging_names(&sessions).len(),
        1,
        "setup: the dead start left its staging directory"
    );

    let report = report_of(&store, &harness, None);
    assert_eq!(report.staged_leftovers.len(), 1);
    assert!(report.diagnostics.is_empty(), "a staging directory is not a session");

    let removed = block_on(remove_staged_leftover(
        store.root(),
        &report.staged_leftovers[0],
        &harness.host(),
    ))
    .expect("the leftover is removed");

    assert!(removed);
    assert!(staging_names(&sessions).is_empty());
    assert!(report_of(&store, &harness, None).staged_leftovers.is_empty());
}

#[test]
fn a_staging_directory_a_live_start_holds_is_left_alone() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    start_that_dies_at(&store, &harness, Boundary::BeforeStagedSessionPublish);
    let leaf = block_on(sessions.children())
        .expect("the sessions directory lists")
        .into_iter()
        .find(|name| name.as_str().starts_with(STAGED_SESSION_PREFIX))
        .expect("the staging directory");
    let host = harness.host();
    let held = {
        let dir = block_on(sessions.open_child_dir(&leaf))
            .expect("the directory answers")
            .expect("the staging directory is there");
        block_on(PrivateStore::new(dir).lock(
            &session_lock_name(),
            Duration::ZERO,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        ))
        .expect("the dead start's lock is free to take, as a live one's would not be")
    };

    assert!(
        report_of(&store, &harness, None).staged_leftovers.is_empty(),
        "a directory a live run holds is not a leftover"
    );
    assert!(!block_on(remove_staged_leftover(store.root(), &leaf, &host)).expect("the attempt answers"));
    assert_eq!(
        staging_names(&sessions).len(),
        1,
        "a held staging directory is not removed"
    );

    drop(held);
    assert_eq!(
        report_of(&store, &harness, None).staged_leftovers,
        vec![leaf.clone()],
        "once the holder is gone the directory is a leftover"
    );
    assert!(block_on(remove_staged_leftover(store.root(), &leaf, &host)).expect("the leftover is removed"));
}

/// The one staging directory a dead start left, and whether it holds a lock file.
fn lone_staging(sessions: &Arc<MemoryPrivateDir>) -> (LeafName, bool) {
    let leaf = block_on(sessions.children())
        .expect("the sessions directory lists")
        .into_iter()
        .find(|name| name.as_str().starts_with(STAGED_SESSION_PREFIX))
        .expect("the staging directory");
    let dir = block_on(sessions.open_child_dir(&leaf))
        .expect("the directory answers")
        .expect("the staging directory is there");
    let locked = block_on(dir.stat_child(&session_lock_name()))
        .expect("the lock name answers")
        .is_some();
    (leaf, locked)
}

#[test]
fn a_start_that_died_before_locking_its_staging_directory_is_found_and_removed() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    start_that_dies_at(&store, &harness, Boundary::BeforeStagedSessionLock);
    let (leaf, locked) = lone_staging(&sessions);
    assert!(!locked, "setup: the dead start never made its staging directory's lock");

    assert_eq!(report_of(&store, &harness, None).staged_leftovers, vec![leaf.clone()]);
    assert!(block_on(remove_staged_leftover(store.root(), &leaf, &harness.host())).expect("the leftover is removed"));
    assert!(staging_names(&sessions).is_empty());
}

#[test]
fn a_staging_directory_a_start_has_not_locked_yet_is_left_alone() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    start_that_dies_at(&store, &harness, Boundary::BeforeStagedSessionLock);
    let (leaf, _) = lone_staging(&sessions);
    let host = harness.host();
    // What a live start between making its staging directory and locking it holds.
    let making = holding_staging_starts(&sessions, &host);

    assert!(
        report_of(&store, &harness, None).staged_leftovers.is_empty(),
        "a directory a start may still lock is not a leftover"
    );
    assert!(!block_on(remove_staged_leftover(store.root(), &leaf, &host)).expect("the attempt answers"));
    assert_eq!(staging_names(&sessions).len(), 1, "it is not removed");

    drop(making);
    assert_eq!(report_of(&store, &harness, None).staged_leftovers, vec![leaf]);
}

#[test]
fn a_start_makes_no_staging_directory_while_doctor_judges_them() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    let host = harness.host();
    // What `doctor` holds while it decides whether a staging directory is a leftover.
    let judging = holding_staging_starts(&sessions, &host);
    let options = Options {
        session_lock_deadline: Duration::ZERO,
        ..Options::default()
    };

    let started = block_on(store.root().start_conversation_session(state("s1"), &options, &host));

    assert!(
        matches!(
            started,
            Err(crate::writable::SessionStartError::Lock(SessionLockError::Busy))
        ),
        "a start waits for doctor rather than making a directory it is judging"
    );
    assert_eq!(staging_names(&sessions), Vec::<String>::new());
    drop(judging);
}

#[test]
fn only_a_staging_name_is_swept_as_a_leftover() {
    let (home, _sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    let leaf = LeafName::new("s1").expect("a plain name");

    let removed = block_on(remove_staged_leftover(store.root(), &leaf, &harness.host())).expect("the attempt answers");

    assert!(!removed, "a published session is never a staging leftover");
    assert_eq!(findings(&store, &harness), Vec::new());
}

/// What the doctor pass over one conversation session looked at.
///
/// These are counts of what was asked of the directory and of the log's text,
/// not timings, so they say the same thing on any machine.
#[derive(Debug, PartialEq, Eq)]
struct Looks {
    /// Times `session.json` was opened.
    manifest_reads: usize,
    /// Times the interrupted-import evidence was looked for.
    import_checks: usize,
    /// Times `events.jsonl` was described by name.
    log_stats: usize,
    /// Times the log was opened.
    log_opens: usize,
    /// Times a line of the log was parsed, divided by the lines in it: how many
    /// passes over the log's text there were.
    log_passes: u64,
}

/// Runs `doctor` over `home` through a counting directory and says what it looked at.
fn looks_while_inspecting(
    home: &Arc<MemoryPrivateDir>,
    sessions: &MemoryPrivateDir,
    harness: &Harness,
    id: &str,
) -> (Vec<DoctorIssueKind>, Looks) {
    let counting = CountingPrivateDir::wrap(home.clone());
    let opened = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&opened);
    counting.on_open(move |path| sink.lock().expect("a lock").push(path.as_str().to_owned()));
    let root = block_on(SessionsRoot::from_home(
        counting.as_ref(),
        "/home/ada",
        OpenMode::Writable,
    ))
    .expect("a root under a fresh home");
    let store = SessionStore::new(root, workspace(), Arc::new(Settings));
    let lines = sessions
        .dir(id)
        .and_then(|dir| dir.read(EVENTS_FILE))
        .map_or(0, |log| log.iter().filter(|byte| **byte == b'\n').count()) as u64;

    let parsed_before = crate::canonical_checkpoint::frame_parses();
    let kinds = findings(&store, harness);
    let parsed = crate::canonical_checkpoint::frame_parses() - parsed_before;

    let in_session = |path: &str, name: &str| path.ends_with(&format!("/{id}/{name}"));
    let opened = opened.lock().expect("a lock");
    let named = counting.named_stats();
    let looks = Looks {
        manifest_reads: opened.iter().filter(|path| in_session(path, MANIFEST_FILE)).count(),
        import_checks: named
            .iter()
            .filter(|path| in_session(path.as_str(), crate::constants::INTENT))
            .count(),
        log_stats: named
            .iter()
            .filter(|path| in_session(path.as_str(), EVENTS_FILE))
            .count(),
        log_opens: opened.iter().filter(|path| in_session(path, EVENTS_FILE)).count(),
        log_passes: if lines == 0 { 0 } else { parsed.div_ceil(lines) },
    };
    (kinds, looks)
}

#[test]
fn doctor_asks_the_directory_no_question_of_a_conversation_session_twice_that_one_answer_serves() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_with_open_turn(&store, &sessions, &harness, ModelRecoveryCause::NetworkInterrupted);

    let (kinds, looks) = looks_while_inspecting(&home, &sessions, &harness, "c1");

    assert_eq!(kinds, Vec::new(), "the session is sound");
    assert_eq!(
        looks,
        Looks {
            // The format check's read, whose text the conversation read and its
            // instance and generation checks then use.
            manifest_reads: 1,
            import_checks: 1,
            // The stat the size limit and the read both use, and the one after
            // the read that proves the name still means the file that was read.
            log_stats: 2,
            log_opens: 1,
            // One decode of each frame, which the recovery scan, the replay, the
            // archive and the usage totals all look up.
            log_passes: 1,
        }
    );
}

#[test]
fn an_import_that_stopped_part_way_is_reported_as_something_to_sweep() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    let dir = sessions.dir("c1").expect("the session directory");
    dir.put_file(crate::constants::INTENT, b"{}".to_vec(), FileMode::PRIVATE_FILE);

    assert_eq!(findings(&store, &harness), [DoctorIssueKind::CleanupCandidate]);
}

#[test]
fn a_leftover_import_backup_is_reported_as_something_to_sweep() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    let dir = sessions.dir("c1").expect("the session directory");
    dir.put_file(
        crate::constants::CONVERSATION_MIGRATION_BACKUP_FILE,
        Vec::new(),
        FileMode::PRIVATE_FILE,
    );

    assert_eq!(findings(&store, &harness), [DoctorIssueKind::CleanupCandidate]);
}

#[test]
fn a_conversation_session_with_no_log_is_reported_as_unreadable() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    block_on(
        sessions
            .dir("c1")
            .expect("the session directory")
            .remove_child(&LeafName::new(EVENTS_FILE).expect("the log's name")),
    )
    .expect("the log is removed");

    assert_eq!(findings(&store, &harness), [DoctorIssueKind::CanonicalStateInvalid]);
}

#[test]
fn metadata_that_names_another_session_is_reported_and_masks_a_torn_log() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    started_conversation(&store, &harness, "c2");
    let other = sessions
        .dir("c2")
        .and_then(|dir| dir.read(MANIFEST_FILE))
        .expect("another session's metadata");
    let dir = sessions.dir("c1").expect("the session directory");
    dir.put_file(MANIFEST_FILE, other, FileMode::PRIVATE_FILE);
    let mut torn = dir.read(EVENTS_FILE).expect("the log");
    torn.extend_from_slice(b"{\"torn");
    dir.put_file(EVENTS_FILE, torn, FileMode::PRIVATE_FILE);

    assert_eq!(
        report_of(&store, &harness, None)
            .diagnostics
            .into_iter()
            .filter(|diagnostic| diagnostic.session_id == session_id("c1"))
            .map(|diagnostic| diagnostic.kind)
            .collect::<Vec<_>>(),
        [DoctorIssueKind::CanonicalStateInvalid],
        "the metadata is refused before the log is asked about"
    );
}

#[test]
fn metadata_of_a_schema_nobody_reads_is_reported_as_unreadable() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    sessions.dir("c1").expect("the session directory").put_file(
        MANIFEST_FILE,
        br#"{"schema_version":999}"#.to_vec(),
        FileMode::PRIVATE_FILE,
    );

    assert_eq!(findings(&store, &harness), [DoctorIssueKind::CanonicalStateInvalid]);
}

/// What a recovery needs from outside the crate, for sessions that carry no images or replays.
struct NoSnapshots;

impl crate::recover_copy::RecoveredSnapshots for NoSnapshots {
    fn copy(
        &self,
        _: &std::path::Path,
        image: &trogonai_harness_types::ImageAttachment,
    ) -> Result<trogonai_harness_types::ImageAttachment, trogonai_harness_images::SnapshotUnavailableError> {
        Ok(image.clone())
    }
}

struct NoReplay;

#[async_trait::async_trait]
impl crate::recover_copy::RecoveredReplay for NoReplay {
    async fn reads_through(
        &self,
        _: &mut crate::child_store::SessionChildCapability,
        _: &trogonai_harness_types::CommandOutputReplayDescriptor,
    ) -> bool {
        false
    }
}

/// A conversation session whose log was cut off mid-frame, so a recovery has something to copy.
fn torn_conversation(store: &SessionStore, sessions: &MemoryPrivateDir, harness: &Harness, id: &str) {
    started_conversation(store, harness, id);
    tear_log(&sessions.dir(id).expect("the session directory"));
}

/// Cuts the log off mid-frame.
fn tear_log(session: &MemoryPrivateDir) {
    let mut torn = session.read(EVENTS_FILE).expect("the log");
    torn.extend_from_slice(b"{\"torn");
    session.put_file(EVENTS_FILE, torn, FileMode::PRIVATE_FILE);
}

/// Recovers `id`, stopping before the latest pointer is written when `stop_before_pointer`.
fn recover(store: &SessionStore, harness: &Harness, id: &str, stop_before_pointer: bool) {
    recover_with(store, harness, id, stop_before_pointer, &NoSnapshots);
}

fn recover_with(
    store: &SessionStore,
    harness: &Harness,
    id: &str,
    stop_before_pointer: bool,
    snapshots: &dyn crate::recover_copy::RecoveredSnapshots,
) {
    let options = if stop_before_pointer {
        Options {
            crash_points: Arc::new(StopsAt(Boundary::BeforeRecoveryLatestPublication)),
            ..Options::default()
        }
    } else {
        Options::default()
    };
    let support = crate::recover_copy::RecoverySupport {
        snapshots,
        replay: &NoReplay,
    };
    let result =
        block_on(store.recover_session_copy(&session_id(id), &options, &support, &harness.wait(), &harness.host()));
    assert_eq!(result.is_err(), stop_before_pointer, "{result:?}");
}

fn names_of(sessions: &MemoryPrivateDir) -> Vec<String> {
    let mut names = sessions.names();
    names.sort();
    names
}

fn unreferenced(store: &SessionStore, harness: &Harness) -> Vec<SessionId> {
    report_of(store, harness, None)
        .diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.kind == DoctorIssueKind::RecoveredCopyUnreferenced)
        .map(|diagnostic| diagnostic.session_id)
        .collect()
}

#[test]
fn a_recovered_copy_is_staged_in_the_conversation_format_and_opens() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    let source = block_on(store.load_read_only(
        &session_id("c1"),
        &crate::store_types::ResumeOptions::default(),
        &harness.host(),
    ))
    .expect("the source reads before its log is torn");
    tear_log(&sessions.dir("c1").expect("the session directory"));

    // Stopped before anything opens the copy for writing, so nothing has had a
    // chance to convert it: this is the format staging wrote.
    recover(&store, &harness, "c1", true);

    let copy = crate::layout::recovered_session_id(&session_id("c1"), 0);
    let directory = block_on(
        store
            .root()
            .require_writable()
            .expect("a writable root")
            .child(&LeafName::new(copy.as_str()).expect("a directory name")),
    )
    .expect("the copy's directory");
    assert!(
        block_on(crate::conversation_storage::has_conversation_metadata(&directory)).expect("the copy's manifest"),
        "a recovered copy is written in the conversation format"
    );
    let opened = block_on(
        store
            .root()
            .resume_conversation_for_write(&copy, &Options::default(), &harness.host()),
    )
    .expect("the copy opens");
    assert_eq!(opened.state().id, copy);
    assert_eq!(opened.state().history.turns(), source.history.turns());
}

#[test]
fn a_recovered_copy_no_pointer_names_is_reported_and_left_where_it_is() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    torn_conversation(&store, &sessions, &harness, "c1");
    recover(&store, &harness, "c1", true);
    let copy = crate::layout::recovered_session_id(&session_id("c1"), 0);
    let before = names_of(&sessions);
    assert!(
        before.contains(&copy.as_str().to_owned()),
        "the stopped run left its copy: {before:?}"
    );

    let report = report_of(&store, &harness, None);

    assert_eq!(unreferenced(&store, &harness), std::slice::from_ref(&copy));
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.session_id == session_id("c1")
                && diagnostic.kind == DoctorIssueKind::CleanupCandidate),
        "the torn source is still reported as it was: {:?}",
        report.diagnostics
    );
    assert_eq!(names_of(&sessions), before, "a report removes and adds nothing");
}

#[test]
fn a_recovered_copy_the_project_points_at_is_not_reported() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    torn_conversation(&store, &sessions, &harness, "c1");
    recover(&store, &harness, "c1", false);

    assert!(
        names_of(&sessions).contains(
            &crate::layout::recovered_session_id(&session_id("c1"), 0)
                .as_str()
                .to_owned()
        )
    );
    assert_eq!(unreferenced(&store, &harness), Vec::<SessionId>::new());
}

#[test]
fn a_session_under_a_derived_name_that_is_not_the_sources_recovery_is_not_reported() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    torn_conversation(&store, &sessions, &harness, "c1");
    let theirs = crate::layout::recovered_session_id(&session_id("c1"), 0);
    let mut other = DurableSessionState::new(theirs.clone(), workspace(), UnixMillis::new(555), preferences());
    other.updated_at = UnixMillis::new(900);
    drop(
        block_on(crate::start::start_writable_session(
            &store,
            other,
            &Options::default(),
            harness.wait(),
            &harness.host(),
        ))
        .expect("a session somebody started under that name"),
    );

    assert_eq!(unreferenced(&store, &harness), Vec::<SessionId>::new());
}

#[test]
fn a_recovered_copy_a_pointer_names_costs_the_doctor_no_second_read_of_the_sources_log() {
    let harness = Harness::new();
    let passes = |recovered: bool| {
        let (home, sessions) = home();
        let store = store_over(&home);
        torn_conversation(&store, &sessions, &harness, "c1");
        if recovered {
            recover(&store, &harness, "c1", false);
        }
        let (kinds, looks) = looks_while_inspecting(&home, &sessions, &harness, "c1");
        assert!(kinds.contains(&DoctorIssueKind::CleanupCandidate));
        assert!(!kinds.contains(&DoctorIssueKind::RecoveredCopyUnreferenced));
        looks.log_opens
    };

    assert_eq!(passes(true), passes(false));
}

#[test]
fn the_source_of_a_copy_nothing_names_is_read_again_only_as_a_recovery_of_it_reads_it() {
    let harness = Harness::new();
    let passes = |stopped: bool| {
        let (home, sessions) = home();
        let store = store_over(&home);
        torn_conversation(&store, &sessions, &harness, "c1");
        if stopped {
            recover(&store, &harness, "c1", true);
        }
        let (kinds, looks) = looks_while_inspecting(&home, &sessions, &harness, "c1");
        assert_eq!(kinds.contains(&DoctorIssueKind::RecoveredCopyUnreferenced), stopped);
        looks.log_opens
    };

    // The state load a recovery makes: the metadata-and-boundary read, then the log's text once.
    assert_eq!(passes(true), passes(false) + 2);
}

#[test]
fn a_recovered_copy_of_a_schema_v3_session_no_pointer_names_is_reported() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started(&store, &harness, "s1");
    let dir = sessions.dir("s1").expect("the session directory");
    let watermark = dir
        .names()
        .into_iter()
        .find(|name| name.starts_with("commit.") && name.ends_with(".json"))
        .expect("a watermark");
    dir.put_file(&watermark, b"{".to_vec(), FileMode::PRIVATE_FILE);
    recover(&store, &harness, "s1", true);
    let before = names_of(&sessions);

    assert_eq!(
        unreferenced(&store, &harness),
        [crate::layout::recovered_session_id(&session_id("s1"), 0)]
    );
    assert!(findings(&store, &harness).contains(&DoctorIssueKind::CommitWatermarkInvalid));
    assert_eq!(names_of(&sessions), before, "a report removes and adds nothing");
}

const PIXELS: &[u8] = b"\x89PNG\r\n\x1a\nthe pixels";

fn image_of(bytes: &[u8]) -> ImageAttachment {
    let mut image = ImageAttachment {
        id: 1,
        path: "/pictures/moon.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: Some(ContentHash::of(bytes).to_string()),
    };
    let leaf = SnapshotLeaf::of(&image).expect("a name for the image");
    image.snapshot_path = Some(format!("images/{}", leaf.as_str()));
    image
}

fn looked_at(image: ImageAttachment) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("look").with_images(vec![image]),
        "looked",
    )))
}

/// Points an image at the recovered session's directory and leaves filing its bytes to the test.
struct Repointed;

impl crate::recover_copy::RecoveredSnapshots for Repointed {
    fn copy(
        &self,
        images_dir: &std::path::Path,
        image: &ImageAttachment,
    ) -> Result<ImageAttachment, trogonai_harness_images::SnapshotUnavailableError> {
        let leaf = SnapshotLeaf::of(image).expect("a name for the image");
        let mut copied = image.clone();
        copied.snapshot_path = Some(images_dir.join(leaf.as_str()).to_string_lossy().into_owned());
        Ok(copied)
    }
}

#[test]
fn a_recovered_copy_whose_image_bytes_changed_under_the_same_name_is_not_reported() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    started_conversation(&store, &harness, "c1");
    let image = image_of(PIXELS);
    let leaf = SnapshotLeaf::of(&image).expect("a name for the image");
    let dir = sessions.dir("c1").expect("the session directory");
    block_on(async {
        let private = PrivateStore::new(dir.clone());
        let file = crate::log::open_managed_file(private.handle().as_ref(), EVENTS_FILE, OpenMode::Writable)
            .await
            .expect("the log opens for writing");
        crate::conversation_writer::ConversationWriter::open_with_replay_scan(file, None, &private)
            .await
            .expect("the log is a whole one")
            .append_history_turn(1, &looked_at(image))
            .await
            .expect("the turn is written");
    });
    tear_log(&dir);
    recover_with(&store, &harness, "c1", true, &Repointed);
    let copy = crate::layout::recovered_session_id(&session_id("c1"), 0);
    let images = sessions
        .dir(copy.as_str())
        .expect("the copy")
        .put_dir("images", FileMode::PRIVATE_DIR);
    images.put_file(leaf.as_str(), PIXELS.to_vec(), FileMode::PRIVATE_FILE);
    assert_eq!(unreferenced(&store, &harness), std::slice::from_ref(&copy));

    images.put_file(
        leaf.as_str(),
        b"\x89PNG\r\n\x1a\nother pixels".to_vec(),
        FileMode::PRIVATE_FILE,
    );

    assert_eq!(unreferenced(&store, &harness), Vec::<SessionId>::new());
}

#[test]
fn a_copy_that_files_the_same_image_bytes_under_another_name_is_a_recovery() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let name = session_id("copy");
    sessions
        .put_dir(name.as_str(), FileMode::PRIVATE_DIR)
        .put_dir("images", FileMode::PRIVATE_DIR)
        .put_file("another.bin", PIXELS.to_vec(), FileMode::PRIVATE_FILE);
    let sessions_dir = store.root().display_root();
    let with_image_at = |id: &str, path: std::path::PathBuf| {
        let mut image = image_of(PIXELS);
        image.snapshot_path = Some(path.to_string_lossy().into_owned());
        let mut state = state(id);
        state.history = DurableHistory::new(vec![looked_at(image)]);
        state
    };
    let recovered = with_image_at("source", "/elsewhere/images/one.bin".into());
    let copy = with_image_at(
        "copy",
        crate::layout::session_dir(sessions_dir, &name).join("images/another.bin"),
    );

    let is_one = block_on(crate::recover_copy::is_recovery_of(
        &recovered,
        &name,
        &copy,
        store.root().sessions().expect("the sessions directory"),
        sessions_dir,
    ));

    assert!(is_one);
}

/// A stopped recovery's copy of a session that attached an image, its image filed as recorded.
fn stopped_copy_with_an_image(
    store: &SessionStore,
    sessions: &MemoryPrivateDir,
    harness: &Harness,
) -> (Arc<MemoryPrivateDir>, SnapshotLeaf) {
    started_conversation(store, harness, "c1");
    let image = image_of(PIXELS);
    let leaf = SnapshotLeaf::of(&image).expect("a name for the image");
    let dir = sessions.dir("c1").expect("the session directory");
    block_on(async {
        let private = PrivateStore::new(dir.clone());
        let file = crate::log::open_managed_file(private.handle().as_ref(), EVENTS_FILE, OpenMode::Writable)
            .await
            .expect("the log opens for writing");
        crate::conversation_writer::ConversationWriter::open_with_replay_scan(file, None, &private)
            .await
            .expect("the log is a whole one")
            .append_history_turn(1, &looked_at(image))
            .await
            .expect("the turn is written");
    });
    tear_log(&dir);
    recover_with(store, harness, "c1", true, &Repointed);
    let images = sessions
        .dir(crate::layout::recovered_session_id(&session_id("c1"), 0).as_str())
        .expect("the copy")
        .put_dir("images", FileMode::PRIVATE_DIR);
    images.put_file(leaf.as_str(), PIXELS.to_vec(), FileMode::PRIVATE_FILE);
    (images, leaf)
}

/// The name a second, whole recovery of `c1` gives its session.
fn recovered_again(store: &SessionStore, harness: &Harness) -> SessionId {
    let support = crate::recover_copy::RecoverySupport {
        snapshots: &Repointed,
        replay: &NoReplay,
    };
    block_on(store.recover_session_copy(
        &session_id("c1"),
        &Options::default(),
        &support,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("a second recovery")
    .recovered_session_id
}

#[test]
fn a_stopped_recoverys_copy_whose_image_holds_the_recorded_bytes_is_taken_up() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    stopped_copy_with_an_image(&store, &sessions, &harness);

    assert_eq!(
        recovered_again(&store, &harness),
        crate::layout::recovered_session_id(&session_id("c1"), 0)
    );
}

#[test]
fn a_stopped_recoverys_copy_whose_image_bytes_changed_is_not_taken_up() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    let (images, leaf) = stopped_copy_with_an_image(&store, &sessions, &harness);
    let altered = b"\x89PNG\r\n\x1a\nother pixels".to_vec();
    images.put_file(leaf.as_str(), altered.clone(), FileMode::PRIVATE_FILE);

    assert_eq!(
        recovered_again(&store, &harness),
        crate::layout::recovered_session_id(&session_id("c1"), 1)
    );
    assert_eq!(
        images.read(leaf.as_str()),
        Some(altered),
        "the old copy is left as it was"
    );
}

#[test]
fn a_stopped_recoverys_copy_whose_image_was_removed_is_not_taken_up() {
    let (home, sessions) = home();
    let store = store_over(&home);
    let harness = Harness::new();
    stopped_copy_with_an_image(&store, &sessions, &harness);
    sessions
        .dir(crate::layout::recovered_session_id(&session_id("c1"), 0).as_str())
        .expect("the copy")
        .put_dir("images", FileMode::PRIVATE_DIR);

    assert_eq!(
        recovered_again(&store, &harness),
        crate::layout::recovered_session_id(&session_id("c1"), 1)
    );
}
