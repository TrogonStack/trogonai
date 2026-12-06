use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::input_completion_runtime::route_session_picker_move;
use trogonai_harness_config::CommitFailure;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, Timer};
use trogonai_harness_images::snapshot::SnapshotUnavailableError;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{Boundary, CrashPoints, InterruptedError};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_types::history::{AssistantHistoryTurn, InterruptedHistoryTurn, SnapshotFileHold};
use trogonai_harness_types::{
    ConversationLanguage, ImageAttachment, Profile, ToolCall, ToolCallId, ToolName, ToolOutcome, TurnId, UnixMillis,
    UserTurn,
};

#[derive(Default)]
struct MemoryHostSessionStore {
    loaded: RefCell<Option<LoadedHostSession>>,
    committed_revisions: RefCell<Vec<Option<Vec<u8>>>>,
    committed_states: RefCell<Vec<DurableSessionState>>,
    next_revision: RefCell<Vec<u8>>,
    listed: RefCell<Vec<HostSessionMetadata>>,
    fail_commit: bool,
}

struct FixedEntropy;

impl Entropy for FixedEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

struct StopsAt(Boundary);

impl CrashPoints for StopsAt {
    fn at(&self, point: Boundary) -> Result<(), InterruptedError> {
        if point == self.0 {
            return Err(InterruptedError(point));
        }
        Ok(())
    }
}

struct NativeHarness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: FixedEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl NativeHarness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: FixedEntropy,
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
            within: Duration::from_secs(2),
            clock: Arc::clone(&self.clock),
            timer: Arc::clone(&self.timer),
            cancel: self.cancel.clone(),
        }
    }
}

#[derive(Debug)]
struct NativeSettings;

#[async_trait::async_trait]
impl MigrationSettings for NativeSettings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences("model")
    }
}

struct NoImageRepair;

#[async_trait::async_trait(?Send)]
impl LegacyImageRepair for NoImageRepair {
    async fn capture(
        &self,
        _images_dir: &Path,
        _attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }

    async fn discard(&self, _path: &str) {}
}

impl HostSessionStore for MemoryHostSessionStore {
    fn load(&self, _id: &SessionId) -> Result<Option<LoadedHostSession>, HostSessionStoreError> {
        Ok(self.loaded.borrow().clone())
    }

    fn commit(
        &self,
        state: &DurableSessionState,
        expected_revision: Option<&[u8]>,
    ) -> Result<Vec<u8>, HostSessionStoreError> {
        if self.fail_commit {
            return Err(HostSessionStoreError::CommitFailed);
        }
        self.committed_revisions
            .borrow_mut()
            .push(expected_revision.map(<[u8]>::to_vec));
        self.committed_states.borrow_mut().push(state.clone());
        Ok(self.next_revision.borrow().clone())
    }

    fn list(&self) -> Result<Vec<HostSessionMetadata>, HostSessionStoreError> {
        Ok(self.listed.borrow().clone())
    }
}

fn model(raw: &str) -> ModelId {
    ModelId::new(raw).expect("valid test model")
}

fn settings_model(raw: &str) -> SettingsModel {
    SettingsModel::new(raw).expect("valid settings model")
}

fn preferences(raw: &str) -> DurableSessionPreferences {
    DurableSessionPreferences::new(model(raw))
}

fn durable_session(id: &str) -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new(id).expect("valid session id"),
        WorkspaceRoot::new("/workspace").expect("valid workspace root"),
        UnixMillis::new(1),
        preferences("model"),
    )
}

/// Installs a freshly started writable session the way session start
/// did, so the tests below can exercise what happens to one.
fn start_native(persistence: &mut Persistence, state: DurableSessionState, host: &SessionHost<'_>) {
    let preferences = state.preferences.clone();
    let writable = futures_executor::block_on(
        persistence
            .store()
            .expect("a native store")
            .root()
            .start_writable_session(state, &SessionLogOptions::default(), host),
    )
    .expect("native session starts");
    persistence.replace_writable(Some(NativeWritableSession::from_event_log(writable)));
    persistence.session_preferences = Some(preferences);
}

fn native_store() -> SessionStore {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    let root = futures_executor::block_on(SessionsRoot::from_home(home.as_ref(), "/home/test", OpenMode::Writable))
        .expect("writable sessions root");
    SessionStore::new(
        root,
        WorkspaceRoot::new("/workspace").expect("workspace root"),
        Arc::new(NativeSettings),
    )
}

#[derive(Debug, Default)]
struct CountingSnapshotHold {
    transfers: AtomicUsize,
}

impl SnapshotFileHold for CountingSnapshotHold {
    fn transfer(&self) {
        self.transfers.fetch_add(1, Ordering::Relaxed);
    }
}

fn session(id: &str, updated_at: i64) -> SessionSummary {
    SessionSummary::new(
        SessionId::new(id).expect("valid test session id"),
        UnixMillis::new(updated_at),
        UnixMillis::new(updated_at),
        1,
    )
}

fn page(ids: &[&str], has_more: bool) -> ResumableSessionPage {
    ResumableSessionPage {
        summaries: ids
            .iter()
            .enumerate()
            .map(|(index, id)| session(id, 100 - index as i64))
            .collect(),
        has_more,
    }
}

fn loaded_runtime(ids: &[&str], has_more: bool) -> SessionPickerRuntime {
    let mut runtime = SessionPickerRuntime::default();
    runtime.open(SessionPickerScope::CurrentWorkspace, "", None, 17, Duration::ZERO);
    let request = runtime.take_page_request().expect("initial request");
    assert_eq!(
        runtime.complete(request.generation(), &page(ids, has_more), Duration::ZERO, 6,),
        PageCompletion::Applied
    );
    runtime
}

fn image(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/tmp/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn user_with_image(id: usize) -> UserTurn {
    UserTurn::new("image").with_images(vec![image(id)])
}

fn lifecycle_id(turn: u64, call: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(turn), ToolCallId::new(call).expect("valid tool call id"))
}

fn cancelled_terminal(id: ToolLifecycleId) -> FinishedTool {
    FinishedTool {
        id,
        outcome: ToolOutcome::new(ToolOutcomeKind::Cancelled, "Cancelled"),
        result: None,
        result_memory: None,
        command_artifact_handle: Some("command-artifact".to_owned()),
    }
}

fn interrupted_command(id: &ToolLifecycleId, name: &str) -> HistoryTurn {
    let mut interrupted = InterruptedHistoryTurn::cancelled(UserTurn::new("run it"));
    interrupted.tool_call = Some(ToolCall::local(
        id.call.clone(),
        ToolName::new(name).expect("valid tool name"),
        "{}".to_owned(),
    ));
    HistoryTurn::Interrupted(Box::new(interrupted))
}

#[test]
fn resumed_image_ids_follow_the_highest_id_across_history_variants() {
    let history = [
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(user_with_image(9), "done"))),
        HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(user_with_image(4)))),
    ];

    assert_eq!(next_image_id_for_resumed_history(&history), Ok(10));
}

#[test]
fn session_title_validation_uses_the_contract_ascii_trim_set() {
    assert_eq!(validate_session_title(" \t title \r\n"), Ok("title"));
    assert_eq!(
        validate_session_title("\u{a0}"),
        Ok("\u{a0}"),
        "non-ASCII whitespace is title content"
    );
    assert_eq!(
        validate_session_title("bad\u{7f}title"),
        Err(SessionTitleError::Invalid)
    );
    assert_eq!(validate_session_title(" \t\r\n"), Err(SessionTitleError::Empty));
}

#[test]
fn a_cached_session_title_freezes_after_the_first_usable_prompt() {
    let mut persistence = Persistence::default();
    persistence.ensure_cached_session_title(&[HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("first title"),
        "done",
    )))]);
    persistence.ensure_cached_session_title(&[HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("replacement"),
        "done",
    )))]);

    assert_eq!(persistence.cached_session_title(), Some("first title"));
}

#[test]
fn cancelled_command_terminal_enriches_only_the_matching_interrupted_turn() {
    let id = lifecycle_id(7, "call-7");
    let turn = interrupted_command(&id, "run_command");
    let mut runtime = CancelledCommandRuntime::default();

    let enriched = futures_executor::block_on(async {
        runtime
            .record_applied_output(&id, Stream::Stdout, b"partial\n", None)
            .await;
        runtime.record_output_complete(&id).await;
        runtime.record_terminal(&cancelled_terminal(id.clone()), true).await;
        runtime.enrich_interrupted_turn(turn).await
    });

    let HistoryTurn::Interrupted(interrupted) = enriched else {
        panic!("the interrupted turn remains interrupted");
    };
    let presentation = interrupted
        .cancelled_command
        .expect("matching cancelled command presentation");
    assert_eq!(
        presentation.output_replay,
        Some(trogonai_harness_types::CommandOutputReplay::Unavailable),
        "without a spool, retained inline output degrades honestly"
    );
    assert_eq!(
        presentation.command_artifact_handle.as_deref(),
        Some("command-artifact")
    );
}

#[test]
fn ordinary_terminal_discards_the_cancelled_command_candidate() {
    let id = lifecycle_id(7, "call-7");
    let mut runtime = CancelledCommandRuntime::default();
    let mut terminal = cancelled_terminal(id.clone());
    terminal.outcome = ToolOutcome::new(ToolOutcomeKind::Completed, "done");

    let result = futures_executor::block_on(async {
        runtime
            .record_applied_output(&id, Stream::Stdout, b"partial\n", None)
            .await;
        runtime.record_output_complete(&id).await;
        runtime.record_terminal(&terminal, true).await;
        runtime
            .enrich_interrupted_turn(interrupted_command(&id, "run_command"))
            .await
    });

    let HistoryTurn::Interrupted(interrupted) = result else {
        panic!("the interrupted turn remains interrupted");
    };
    assert!(interrupted.cancelled_command.is_none());
}

#[test]
fn a_non_command_interruption_discards_the_replay_candidate() {
    let id = lifecycle_id(7, "call-7");
    let mut runtime = CancelledCommandRuntime::default();

    let result = futures_executor::block_on(async {
        runtime.record_output_complete(&id).await;
        runtime.record_terminal(&cancelled_terminal(id.clone()), true).await;
        runtime
            .enrich_interrupted_turn(interrupted_command(&id, "read_file"))
            .await
    });

    let HistoryTurn::Interrupted(interrupted) = result else {
        panic!("the interrupted turn remains interrupted");
    };
    assert!(interrupted.cancelled_command.is_none());
}

#[test]
fn an_empty_resumed_history_starts_image_ids_at_one() {
    assert_eq!(next_image_id_for_resumed_history(&[]), Ok(1));
}

#[test]
fn resumed_image_id_rebase_rejects_overflow_before_admission() {
    let history = [HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        user_with_image(usize::MAX),
        "done",
    )))];

    assert_eq!(
        next_image_id_for_resumed_history(&history),
        Err(ResumedHistoryImageIdError::Bounds(
            trogonai_harness_images::ImageIdBoundsError::Overflow
        ))
    );
}

#[test]
fn resumed_image_id_rebase_rejects_duplicate_catalog_ids() {
    let history = [
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(user_with_image(7), "first"))),
        HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(user_with_image(7)))),
    ];

    assert_eq!(
        next_image_id_for_resumed_history(&history),
        Err(ResumedHistoryImageIdError::Catalog(
            trogonai_harness_images::ImageCatalogError::DuplicateImageId
        ))
    );
}

#[test]
fn scoped_page_execution_rejects_an_empty_page_limit() {
    let harness = NativeHarness::new();
    let store = native_store();
    let request = SessionPageRequest {
        generation: 1,
        scope: SessionPickerScope::CurrentWorkspace,
        active_id: None,
        continuation: None,
        limit: 0,
        query: String::new(),
    };

    let result = futures_executor::block_on(list_resumable_page_for_scope(&store, &request, &harness.host()));

    assert_eq!(result, Err(InvalidSessionListLimitError));
    assert_eq!(store.resume_page_limit(), DEFAULT_RESUME_PAGE_LIMIT);
}

#[test]
fn no_request_wins_before_the_missing_writable_session_guard() {
    let state = ResumeHandoffState::from_facts(ResumeHandoffIntent::None, None);

    assert_eq!(state, ResumeHandoffState::NotRequested);
    assert!(!should_create_resume_handoff(&state));
}

#[test]
fn a_requested_handoff_without_a_writable_session_is_suppressed() {
    let state = ResumeHandoffState::from_facts(ResumeHandoffIntent::Requested, None);

    assert_eq!(state, ResumeHandoffState::MissingWritableSession);
    assert!(!should_create_resume_handoff(&state));
}

#[test]
fn ordinary_pristine_suppression_wins_before_degraded_tail_suppression() {
    let id = SessionId::new("session").unwrap();
    let state = ResumeHandoffState::from_facts(ResumeHandoffIntent::Requested, Some((&id, true, true)));

    assert_eq!(state, ResumeHandoffState::PristineSession);
}

#[test]
fn upgrade_bypasses_pristine_but_not_the_later_degraded_tail_guard() {
    let id = SessionId::new("session").unwrap();
    let state = ResumeHandoffState::from_facts(ResumeHandoffIntent::UpgradeRequested, Some((&id, true, true)));

    assert_eq!(state, ResumeHandoffState::DegradedSession);
    assert!(!should_create_resume_handoff(&state));
}

#[test]
fn ordinary_handoff_owns_the_exact_non_pristine_session_id() {
    let id = SessionId::new("session").unwrap();
    let state = ResumeHandoffState::from_facts(ResumeHandoffIntent::Requested, Some((&id, false, false)));
    assert!(should_create_resume_handoff(&state));
    let handoff = ResumeHandoff::from_state(state).expect("ready handoff");

    assert_eq!(handoff.session_id().as_str(), id.as_str());
}

#[test]
fn upgrade_handoff_owns_a_validated_pristine_session_id() {
    let id = SessionId::new("session").unwrap();
    let state = ResumeHandoffState::from_facts(ResumeHandoffIntent::UpgradeRequested, Some((&id, true, false)));
    let handoff = ResumeHandoff::from_state(state).expect("ready handoff");

    assert_eq!(handoff.session_id().as_str(), "session");
    drop(id);
    assert_eq!(handoff.session_id().as_str(), "session");
}

#[test]
fn runtime_preferences_change_before_workspace_defaults_are_committed() {
    let mut persistence = Persistence::default();
    persistence.configure_startup_preferences(preferences("initial"), ConfigSource::UserGlobal, model("initial"));
    let patch = SessionPreferencePatch {
        model: Some(settings_model("changed")),
        effort: Some("high".parse().expect("valid effort")),
        fast_mode: Some(true),
    };

    let user_patch = persistence.apply_runtime_preferences(&patch).expect("live preferences");

    assert_eq!(persistence.session_preferences().unwrap().model.as_str(), "changed");
    assert_eq!(persistence.workspace_preferences().unwrap().model.as_str(), "initial");
    assert_eq!(user_patch.model_preference.unwrap().model.as_str(), "changed");
    persistence
        .apply_committed_workspace_preferences(&patch)
        .expect("workspace preferences");
    assert_eq!(persistence.workspace_preferences().unwrap().model.as_str(), "changed");
}

#[test]
fn unavailable_preferences_fail_before_returning_a_settings_patch() {
    let mut persistence = Persistence::default();
    let patch = SessionPreferencePatch {
        model: Some(settings_model("changed")),
        ..SessionPreferencePatch::default()
    };

    assert_eq!(
        persistence.apply_runtime_preferences(&patch),
        Err(PreferencePatchError::SessionPreferencesUnavailable)
    );
    assert!(persistence.session_preferences().is_none());
}

#[test]
fn startup_preferences_keep_only_a_process_model_override() {
    let mut persistence = Persistence::default();
    persistence.configure_startup_preferences(
        preferences("configured"),
        ConfigSource::ProcessOverride,
        model("selected"),
    );
    assert_eq!(persistence.process_model_override().unwrap().as_str(), "selected");

    persistence.configure_startup_preferences(preferences("next"), ConfigSource::Project, model("ignored"));
    assert!(persistence.process_model_override().is_none());
}

#[test]
fn taking_a_handoff_request_clears_it() {
    let mut persistence = Persistence::default();
    persistence.request_upgrade_resume_handoff();

    assert_eq!(
        persistence.take_resume_handoff_intent(),
        ResumeHandoffIntent::UpgradeRequested
    );
    assert_eq!(persistence.take_resume_handoff_intent(), ResumeHandoffIntent::None);
}

#[test]
fn preference_commit_variants_preserve_each_independent_failure() {
    let cleanup = LegacyCleanup {
        fields_removed: 2,
        ..LegacyCleanup::default()
    };
    let result = PreferenceCommitResult::from_parts(
        CommitAttempt::Failed(CommitFailure {
            error: SettingsStoreError::CommitFailed,
            cleanup: cleanup.clone(),
        }),
        Err(PreferenceSessionError::WritableSession),
    );

    assert_eq!(
        result,
        PreferenceCommitResult::BothFailed {
            settings_error: SettingsStoreError::CommitFailed,
            cleanup,
            session_error: PreferenceSessionError::WritableSession,
        }
    );
}

#[test]
fn a_host_commit_uses_the_loaded_revision_and_installs_the_next_one() {
    let first = LoadedHostSession {
        state: durable_session("host-session"),
        revision: b"first".to_vec(),
    };
    let store = Rc::new(MemoryHostSessionStore {
        loaded: RefCell::new(Some(first)),
        next_revision: RefCell::new(b"second".to_vec()),
        ..MemoryHostSessionStore::default()
    });
    let mut persistence = Persistence::default();
    persistence.install_host_store(store.clone());

    assert!(
        persistence
            .load_host_session(&SessionId::new("host-session").unwrap())
            .unwrap()
    );
    persistence.commit_host_session().unwrap();

    assert_eq!(*store.committed_revisions.borrow(), vec![Some(b"first".to_vec())]);
    assert_eq!(persistence.host_session.as_ref().unwrap().revision, b"second");
    assert_eq!(persistence.active_session_id().unwrap().as_str(), "host-session");
}

#[test]
fn host_checkpoint_persists_live_preferences_under_the_same_parent_revision() {
    let initial = durable_session("host-live-preferences");
    let mut persistence = Persistence::default();
    persistence.install_loaded_host_session(LoadedHostSession {
        state: initial.clone(),
        revision: b"first".to_vec(),
    });
    persistence.configure_startup_preferences(
        initial.preferences.clone(),
        ConfigSource::CompiledDefault,
        initial.preferences.model.clone(),
    );
    persistence
        .apply_runtime_preferences(&SessionPreferencePatch {
            model: Some(trogonai_harness_config::SettingsModel::new("test/selected").unwrap()),
            fast_mode: Some(true),
            ..Default::default()
        })
        .unwrap();
    let failed = Rc::new(MemoryHostSessionStore {
        fail_commit: true,
        ..Default::default()
    });
    persistence.install_host_store(failed);
    assert_eq!(
        persistence.commit_host_session(),
        Err(HostSessionStoreError::CommitFailed)
    );
    let committed = Rc::new(MemoryHostSessionStore {
        next_revision: RefCell::new(b"second".to_vec()),
        ..Default::default()
    });
    persistence.install_host_store(committed.clone());
    persistence.commit_host_session().unwrap();
    let states = committed.committed_states.borrow();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].id, initial.id);
    assert_eq!(states[0].history, initial.history);
    assert_eq!(states[0].preferences.model.as_str(), "test/selected");
    assert!(states[0].preferences.fast_mode);
    assert_eq!(*committed.committed_revisions.borrow(), vec![Some(b"first".to_vec())]);
}

#[test]
fn a_fresh_host_commit_has_no_expected_revision() {
    let store = Rc::new(MemoryHostSessionStore {
        next_revision: RefCell::new(b"created".to_vec()),
        ..MemoryHostSessionStore::default()
    });
    let mut persistence = Persistence::default();
    persistence.install_host_store(store.clone());
    persistence.install_fresh_host_session(durable_session("fresh"));

    persistence.commit_host_session().unwrap();

    assert_eq!(*store.committed_revisions.borrow(), vec![None]);
}

#[test]
fn writable_preference_append_changes_the_replayable_session_state() {
    let harness = NativeHarness::new();
    let mut persistence = Persistence::default();
    persistence.install_store(native_store());
    start_native(&mut persistence, durable_session("preferences"), &harness.host());
    let patch = SessionPreferencePatch {
        model: Some(settings_model("changed")),
        effort: Some("high".parse().unwrap()),
        fast_mode: Some(true),
    };

    futures_executor::block_on(persistence.append_writable_preference_event(
        &patch,
        UnixMillis::new(2),
        persistence.writable().unwrap().state().clone(),
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .expect("preference event commits");

    let persisted = &persistence.writable().unwrap().state().preferences;
    assert_eq!(persisted.model.as_str(), "changed");
    assert_eq!(persisted.effort, "high".parse().unwrap());
    assert!(persisted.fast_mode);
}

#[test]
fn degraded_preference_tail_converges_before_the_next_write() {
    let harness = NativeHarness::new();
    let mut persistence = Persistence::default();
    persistence.install_store(native_store());
    start_native(&mut persistence, durable_session("degraded"), &harness.host());
    let stopping = SessionLogOptions {
        crash_points: Arc::new(StopsAt(Boundary::AfterEventSync)),
        ..SessionLogOptions::default()
    };
    let state = persistence.writable().unwrap().state().clone();

    let refused = futures_executor::block_on(persistence.append_writable_preference_event(
        &SessionPreferencePatch {
            fast_mode: Some(true),
            ..SessionPreferencePatch::default()
        },
        UnixMillis::new(2),
        state,
        &stopping,
        &harness.host(),
    ));

    assert_eq!(refused, Err(PreferenceSessionError::WritableSession));
    assert!(persistence.writable().unwrap().degraded_tail().is_some());
    assert!(persistence.degraded_warning_emitted());

    let mut current = persistence.writable().unwrap().state().clone();
    current.preferences.fast_mode = true;
    futures_executor::block_on(persistence.converge_degraded_tail(
        current,
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .expect("degraded tail converges");

    assert!(persistence.writable().unwrap().degraded_tail().is_none());
    assert!(!persistence.degraded_warning_emitted());
    assert!(persistence.writable().unwrap().state().preferences.fast_mode);
}

#[test]
fn native_close_handoff_can_be_resumed_by_the_same_persistence() {
    let harness = NativeHarness::new();
    let mut persistence = Persistence::default();
    persistence.install_store(native_store());
    start_native(&mut persistence, durable_session("resume-me"), &harness.host());
    let state = persistence.writable().unwrap().state().clone();
    futures_executor::block_on(persistence.append_writable_preference_event(
        &SessionPreferencePatch {
            fast_mode: Some(true),
            ..SessionPreferencePatch::default()
        },
        UnixMillis::new(2),
        state,
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .unwrap();
    persistence.request_resume_handoff();
    let state = persistence.writable().unwrap().state().clone();

    let closed = futures_executor::block_on(persistence.close_native_session(
        Some(state),
        &SessionLogOptions::default(),
        &harness.host(),
    ));

    assert!(closed.settlement_error.is_none());
    assert!(closed.checkpoint_error.is_none());
    assert_eq!(
        closed.handoff.as_ref().map(|handoff| handoff.session_id()),
        Some(&SessionId::new("resume-me").unwrap())
    );
    assert!(persistence.writable().is_none());

    futures_executor::block_on(persistence.resume_native_session(
        &ResumeTarget::Id(SessionId::new("resume-me").unwrap()),
        &ResumeOptions::default(),
        &NoImageRepair,
        &harness.wait(),
        &harness.host(),
    ))
    .expect("closed session resumes");
    assert_eq!(
        persistence.active_session_id().map(SessionId::as_str),
        Some("resume-me")
    );
    assert!(persistence.writable().unwrap().state().preferences.fast_mode);
}

#[test]
fn navigation_clamps_at_both_ends_instead_of_wrapping() {
    let mut runtime = loaded_runtime(&["first", "second"], false);

    assert!(route_session_picker_move(&mut runtime, false, MenuStep::Previous, 2,));
    assert_eq!(runtime.picker().selected(), 0);

    assert!(route_session_picker_move(&mut runtime, false, MenuStep::Next, 2,));
    assert!(route_session_picker_move(&mut runtime, false, MenuStep::Next, 2,));
    assert_eq!(runtime.picker().selected(), 1);
}

#[test]
fn searching_relists_the_first_page_with_the_query_and_a_new_generation() {
    let mut runtime = loaded_runtime(&["first", "second"], true);
    let opened = runtime.picker().generation;

    runtime.search("needle", Duration::ZERO);

    let request = runtime.take_page_request().expect("a search request");
    assert_eq!(request.query(), "needle");
    assert!(request.continuation().is_none());
    assert_ne!(request.generation(), opened);
    assert!(!runtime.picker().has_more());
}

#[test]
fn a_search_with_no_match_shows_no_rows_and_no_load_more() {
    let mut runtime = loaded_runtime(&["first", "second"], true);
    runtime.search("nothing", Duration::ZERO);
    let request = runtime.take_page_request().expect("a search request");

    let applied = runtime.complete(request.generation(), &page(&[], false), Duration::ZERO, 6);

    assert_eq!(applied, PageCompletion::Applied);
    assert_eq!(runtime.picker().summaries().len(), 0);
    assert!(!runtime.picker().has_more());
    assert_eq!(runtime.picker().navigation_item_count(), 0);
}

#[test]
fn a_search_lists_a_session_from_a_page_that_was_never_loaded() {
    let mut runtime = loaded_runtime(&["first", "second"], true);
    runtime.search("oldest", Duration::ZERO);
    let request = runtime.take_page_request().expect("a search request");
    let mut oldest = session("oldest", 1);
    oldest.title = Some("oldest marker".to_owned());
    oldest.display_metadata_present = true;

    runtime.complete(
        request.generation(),
        &ResumableSessionPage {
            summaries: vec![oldest],
            has_more: false,
        },
        Duration::ZERO,
        6,
    );

    assert_eq!(runtime.picker().filtered_item_count(), 1);
    assert_eq!(runtime.picker().selected_id().map(SessionId::as_str), Some("oldest"));
    assert!(!runtime.picker().has_more());
}

#[test]
fn searching_keeps_the_selection_by_id_when_it_is_listed_again() {
    let mut runtime = loaded_runtime(&["first", "second", "third"], false);
    runtime.picker.selected = 1;
    runtime.search("", Duration::from_secs(10_000));
    let request = runtime.take_page_request().expect("a refresh request");

    runtime.complete(
        request.generation(),
        &page(&["first", "second", "third"], false),
        Duration::from_secs(10_000),
        6,
    );

    assert_eq!(runtime.picker().selected_id().map(SessionId::as_str), Some("second"));
}

#[test]
fn a_search_abandons_the_listing_still_in_flight() {
    let mut runtime = SessionPickerRuntime::default();
    runtime.open(SessionPickerScope::CurrentWorkspace, "", None, 17, Duration::ZERO);
    let first = runtime.take_page_request().expect("initial request");

    runtime.search("needle", Duration::ZERO);

    assert!(runtime.take_page_request().is_none());
    assert_eq!(
        runtime.complete(first.generation(), &page(&["first"], false), Duration::ZERO, 6),
        PageCompletion::Stale
    );
    let second = runtime.take_page_request().expect("the search is dispatched next");
    assert_eq!(second.query(), "needle");
    assert_eq!(
        runtime.complete(second.generation(), &page(&["match"], false), Duration::ZERO, 6),
        PageCompletion::Applied
    );
    assert_eq!(runtime.picker().summaries().len(), 1);
}

#[test]
fn searched_pages_never_fill_the_initial_page_cache() {
    let mut runtime = SessionPickerRuntime::default();
    runtime.open(SessionPickerScope::CurrentWorkspace, "needle", None, 17, Duration::ZERO);
    let request = runtime.take_page_request().expect("initial request");
    assert_eq!(request.query(), "needle");
    runtime.complete(request.generation(), &page(&["match"], false), Duration::ZERO, 6);
    runtime.cancel();

    runtime.open(SessionPickerScope::CurrentWorkspace, "", None, 17, Duration::ZERO);

    assert_eq!(runtime.picker().load_state(), LoadState::Loading);
    assert_eq!(runtime.take_page_request().expect("a fresh request").query(), "");
}

#[test]
fn loading_more_carries_the_search_text() {
    let mut runtime = SessionPickerRuntime::default();
    runtime.open(SessionPickerScope::CurrentWorkspace, "match", None, 17, Duration::ZERO);
    let request = runtime.take_page_request().expect("initial request");
    runtime.complete(
        request.generation(),
        &page(&["match-a", "match-b"], true),
        Duration::ZERO,
        6,
    );
    runtime.picker.selected = runtime.picker.filtered_item_count();

    assert!(runtime.load_more());

    let more = runtime.take_page_request().expect("a continuation request");
    assert_eq!(more.query(), "match");
    assert!(more.continuation().is_some());
}

#[test]
fn changing_query_clears_selection_feedback_and_window() {
    let mut runtime = loaded_runtime(&["first", "second"], false);
    runtime.picker.set_selection_failure(ResumeFailure::Unavailable);
    runtime.picker.selected = 1;
    runtime.picker.window_start = 1;

    runtime.picker.set_query("first");

    assert_eq!(runtime.picker().query(), "first");
    assert_eq!(runtime.picker().selected(), 0);
    assert_eq!(runtime.picker().window_start(), 0);
    assert_eq!(runtime.picker().selection_failure(), None);
}

#[test]
fn empty_sessions_are_excluded_but_managed_children_are_resumable() {
    let mut empty = session("empty", 2);
    empty.history_len = 0;
    let mut child = session("child", 1);
    child.history_len = 0;
    child.has_managed_children = true;
    let mut runtime = SessionPickerRuntime::default();
    runtime.open(SessionPickerScope::CurrentWorkspace, "", None, 17, Duration::ZERO);
    let generation = runtime.take_page_request().unwrap().generation();

    runtime.complete(
        generation,
        &ResumableSessionPage {
            summaries: vec![empty, child],
            has_more: false,
        },
        Duration::ZERO,
        6,
    );

    assert_eq!(runtime.picker().summaries().len(), 1);
    assert_eq!(runtime.picker().summaries()[0].id.as_str(), "child");
}

#[test]
fn a_session_named_before_any_turn_stays_in_the_picker() {
    let mut empty = session("empty", 2);
    empty.history_len = 0;
    let mut named = session("named", 1);
    named.history_len = 0;
    named.display_metadata_present = true;
    named.title = Some("Plans for the week".to_owned());
    let mut runtime = SessionPickerRuntime::default();
    runtime.open(SessionPickerScope::CurrentWorkspace, "", None, 17, Duration::ZERO);
    let generation = runtime.take_page_request().unwrap().generation();

    runtime.complete(
        generation,
        &ResumableSessionPage {
            summaries: vec![empty, named],
            has_more: false,
        },
        Duration::ZERO,
        6,
    );

    assert_eq!(runtime.picker().summaries().len(), 1);
    assert_eq!(runtime.picker().summaries()[0].id.as_str(), "named");
}

#[test]
fn loaded_page_selects_the_first_new_session_or_the_remaining_action() {
    assert_eq!(selection_after_loaded_page(10, 20, true), 10);
    assert_eq!(selection_after_loaded_page(10, 10, true), 10);
    assert_eq!(selection_after_loaded_page(10, 10, false), 9);
    assert_eq!(selection_after_loaded_page(0, 0, false), 0);
}

#[test]
fn page_limit_reserves_chrome_and_never_drops_below_ten() {
    assert_eq!(resume_page_limit_for_rows(17), 10);
    assert_eq!(resume_page_limit_for_rows(40), 33);
    assert_eq!(resume_page_limit_for_rows(3), 10);
}

#[test]
fn moving_onto_last_loaded_session_prefetches_the_next_page() {
    let mut runtime = loaded_runtime(&["first", "second"], true);

    assert!(route_session_picker_move(&mut runtime, false, MenuStep::Next, 3,));

    let request = runtime.take_page_request().expect("prefetch request");
    assert_eq!(request.generation(), runtime.picker.generation);
    assert_eq!(request.continuation().unwrap().id.as_str(), "second",);
    assert!(runtime.picker().is_loading_more());
}

#[test]
fn prefetch_checks_for_an_empty_page_before_reading_its_last_row() {
    let mut runtime = loaded_runtime(&[], true);

    assert!(route_session_picker_move(&mut runtime, false, MenuStep::Next, 3,));

    assert!(runtime.take_page_request().is_none());
    assert!(!runtime.picker().is_loading_more());
}

#[test]
fn an_already_loading_page_consumes_load_more_without_scheduling_twice() {
    let mut runtime = loaded_runtime(&["only"], true);
    runtime.picker.selected = runtime.picker.filtered_item_count();

    assert!(runtime.load_more());
    let first = runtime.take_page_request().expect("first continuation");
    assert!(runtime.load_more());
    assert!(runtime.take_page_request().is_none());
    assert_eq!(first.continuation().unwrap().id.as_str(), "only");
}

#[test]
fn a_continuation_failure_clears_loading_without_discarding_ready_rows() {
    let mut runtime = loaded_runtime(&["only"], true);
    runtime.picker.selected = runtime.picker.filtered_item_count();
    assert!(runtime.load_more());
    let request = runtime.take_page_request().unwrap();

    assert_eq!(runtime.fail(request.generation()), PageCompletion::Applied);

    assert_eq!(runtime.picker().load_state(), LoadState::Ready);
    assert!(!runtime.picker().is_loading_more());
    assert_eq!(runtime.picker().summaries().len(), 1);
}

#[test]
fn a_fresh_matching_cache_avoids_a_second_page_request() {
    let mut runtime = loaded_runtime(&["cached"], false);
    runtime.cancel();

    runtime.open(
        SessionPickerScope::CurrentWorkspace,
        "",
        None,
        17,
        Duration::from_secs(4),
    );

    assert_eq!(runtime.picker().load_state(), LoadState::Ready);
    assert_eq!(runtime.picker().selected_id().unwrap().as_str(), "cached");
    assert!(runtime.take_page_request().is_none());
}

#[test]
fn a_stale_cache_stays_visible_while_its_refresh_is_in_flight() {
    let mut runtime = loaded_runtime(&["cached"], false);
    runtime.cancel();

    runtime.open(
        SessionPickerScope::CurrentWorkspace,
        "",
        None,
        17,
        Duration::from_secs(6),
    );

    assert_eq!(runtime.picker().load_state(), LoadState::Ready);
    assert_eq!(runtime.picker().selected_id().unwrap().as_str(), "cached");
    assert!(runtime.take_page_request().is_some());
}

#[test]
fn cache_freshness_rejects_a_clock_that_moved_backwards() {
    let mut runtime = loaded_runtime(&["cached"], false);
    runtime.cancel();

    runtime.open(SessionPickerScope::CurrentWorkspace, "", None, 17, Duration::ZERO);

    assert!(runtime.take_page_request().is_none());
    runtime.cancel();
    runtime.current_cache.loaded_at = Duration::from_secs(10);
    runtime.open(
        SessionPickerScope::CurrentWorkspace,
        "",
        None,
        17,
        Duration::from_secs(9),
    );
    assert!(runtime.take_page_request().is_some());
}

#[test]
fn stale_initial_completion_is_cached_before_generation_rejection() {
    let mut runtime = SessionPickerRuntime::default();
    runtime.prime(None, 17, Duration::ZERO);
    let request = runtime.take_page_request().expect("prewarm request");

    assert_eq!(
        runtime.complete(request.generation(), &page(&["prewarmed"], false), Duration::ZERO, 6,),
        PageCompletion::Stale
    );
    runtime.open(request.scope(), "", None, 17, Duration::from_secs(1));

    assert_eq!(runtime.picker().selected_id().unwrap().as_str(), "prewarmed");
}

#[test]
fn switching_scope_rejects_an_old_continuation_completion() {
    let mut runtime = loaded_runtime(&["foreign"], true);
    runtime.picker.selected = runtime.picker.filtered_item_count();
    assert!(runtime.load_more());
    let stale = runtime.take_page_request().unwrap();

    runtime.open(SessionPickerScope::AllWorkspaces, "", None, 17, Duration::ZERO);
    assert_eq!(
        runtime.complete(stale.generation(), &page(&["wrong-scope"], false), Duration::ZERO, 6,),
        PageCompletion::Stale
    );
    assert!(
        runtime
            .picker()
            .summaries()
            .iter()
            .all(|summary| summary.id.as_str() != "wrong-scope")
    );
}

#[test]
fn a_loaded_page_repairs_the_selected_row_into_the_visible_window() {
    let mut runtime = loaded_runtime(&["a", "b", "c", "d", "e"], true);
    runtime.picker.selected = runtime.picker.filtered_item_count();
    assert!(runtime.load_more());
    let request = runtime.take_page_request().unwrap();

    runtime.complete(request.generation(), &page(&["f", "g"], false), Duration::ZERO, 3);

    assert_eq!(runtime.picker().selected(), 5);
    assert_eq!(runtime.picker().window_start(), 3);
}

#[test]
fn query_storage_stops_at_256_bytes_without_splitting_utf8() {
    let mut picker = SessionPicker::default();
    let query = format!("{}é", "x".repeat(255));

    picker.set_query(&query);

    assert_eq!(picker.query().len(), 255);
    assert!(picker.query().chars().all(|character| character == 'x'));
}

#[test]
fn summaries_keep_their_conversation_language_when_pages_are_owned() {
    let mut summary = session("french", 1);
    summary.conversation_language = ConversationLanguage::new("fr").expect("valid conversation language");
    let mut runtime = SessionPickerRuntime::default();
    runtime.open(SessionPickerScope::CurrentWorkspace, "", None, 17, Duration::ZERO);
    let generation = runtime.take_page_request().unwrap().generation();

    runtime.complete(
        generation,
        &ResumableSessionPage {
            summaries: vec![summary],
            has_more: false,
        },
        Duration::ZERO,
        6,
    );

    assert_eq!(
        runtime.picker().summaries()[0].conversation_language,
        ConversationLanguage::new("fr").expect("valid conversation language")
    );
}

#[test]
fn hydration_restores_context_language_preferences_and_next_image_id() {
    let mut state = durable_session("resume");
    state.conversation_language = ConversationLanguage::new("ja").expect("valid conversation language");
    state.preferences = preferences("resumed-model");
    state.history = DurableHistory::restored(
        vec![
            HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(user_with_image(4), "first"))),
            HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("later"), "second"))),
        ],
        1,
    )
    .expect("valid context start");
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();

    let next = persistence
        .hydrate_resumed_session(&mut runtime, &state)
        .expect("hydrate");

    assert_eq!(next, 5);
    assert_eq!(runtime.context_history_start(), 1);
    assert_eq!(runtime.conversation_language().as_str(), "ja");
    assert_eq!(
        persistence.session_preferences().unwrap().model.as_str(),
        "resumed-model"
    );
}

#[test]
fn history_is_visible_and_titled_without_a_durable_backend() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("ship it"), "done")));

    let outcome = futures_executor::block_on(persistence.append_history_turn(
        &mut runtime,
        turn,
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::Strict,
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .expect("memory-only append");

    assert_eq!(outcome, HistoryAppendOutcome::Committed);
    assert_eq!(runtime.history().len(), 1);
    assert_eq!(persistence.cached_session_title(), Some("ship it"));
}

#[test]
fn visual_epoch_failure_keeps_history_title_and_snapshots_uncommitted_until_retry() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    persistence.install_store(native_store());
    start_native(&mut persistence, durable_session("visual-transaction"), &harness.host());
    let hold = Arc::new(CountingSnapshotHold::default());
    let finished = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("ship it"),
        "done",
    ))))
    .holding(hold.clone());
    let stopping = SessionLogOptions {
        crash_points: Arc::new(StopsAt(Boundary::AfterEventSync)),
        ..SessionLogOptions::default()
    };

    let first = futures_executor::block_on(persistence.append_finished_prompt(
        &mut runtime,
        &finished,
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::VisualEpoch,
        &stopping,
        &harness.host(),
    ))
    .expect("a definite durability refusal is an outcome");

    assert_eq!(first, HistoryAppendOutcome::Uncommitted);
    assert!(runtime.history().is_empty());
    assert_eq!(persistence.cached_session_title(), None);
    assert_eq!(hold.transfers.load(Ordering::Relaxed), 0);

    let retried = futures_executor::block_on(persistence.append_finished_prompt(
        &mut runtime,
        &finished,
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::VisualEpoch,
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .expect("the retained turn retries");

    assert_eq!(retried, HistoryAppendOutcome::Committed);
    assert_eq!(runtime.history().len(), 1);
    assert_eq!(persistence.writable().unwrap().state().history.len(), 1);
    assert_eq!(persistence.cached_session_title(), Some("ship it"));
    assert_eq!(hold.transfers.load(Ordering::Relaxed), 1);
}

#[test]
fn finished_prompt_keeps_running_after_a_definite_refusal_and_later_persists() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    persistence.install_store(native_store());
    start_native(
        &mut persistence,
        durable_session("finished-transaction"),
        &harness.host(),
    );
    let hold = Arc::new(CountingSnapshotHold::default());
    let first = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("first"),
        "visible",
    ))))
    .holding(hold.clone());
    let stopping = SessionLogOptions {
        crash_points: Arc::new(StopsAt(Boundary::AfterEventSync)),
        ..SessionLogOptions::default()
    };

    let outcome = futures_executor::block_on(persistence.append_finished_prompt(
        &mut runtime,
        &first,
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::FinishedPrompt,
        &stopping,
        &harness.host(),
    ))
    .expect("a definite refusal degrades after rendering");

    assert!(matches!(
        outcome,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(runtime.history().len(), 1);
    assert_eq!(persistence.cached_session_title(), Some("first"));
    assert_eq!(hold.transfers.load(Ordering::Relaxed), 1);
    assert!(persistence.take_shutdown_failure().is_some());

    let second = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("second"),
        "saved",
    ))));
    let outcome = futures_executor::block_on(persistence.append_finished_prompt(
        &mut runtime,
        &second,
        12,
        6,
        None,
        UnixMillis::new(10),
        HistoryAppendMode::FinishedPrompt,
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .expect("a later clean turn retries and persists");

    assert_eq!(outcome, HistoryAppendOutcome::Committed);
    assert_eq!(runtime.history().len(), 2);
    assert_eq!(persistence.writable().unwrap().state().history.len(), 2);
}

#[test]
fn strict_persistence_failure_does_not_mutate_live_history() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    persistence.install_store(native_store());
    start_native(&mut persistence, durable_session("strict-transaction"), &harness.host());
    let stopping = SessionLogOptions {
        crash_points: Arc::new(StopsAt(Boundary::AfterEventSync)),
        ..SessionLogOptions::default()
    };

    let refused = futures_executor::block_on(persistence.append_history_turn(
        &mut runtime,
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("ship it"), "done"))),
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::Strict,
        &stopping,
        &harness.host(),
    ));

    assert!(matches!(
        refused,
        Err(HistoryCommitError::Native(CommitError::Degraded))
    ));
    assert!(runtime.history().is_empty());
    assert_eq!(persistence.cached_session_title(), None);
}

#[test]
fn host_commit_failure_rolls_back_staged_state_and_live_history() {
    let harness = NativeHarness::new();
    let store = Rc::new(MemoryHostSessionStore {
        fail_commit: true,
        ..MemoryHostSessionStore::default()
    });
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    persistence.install_host_store(store);
    persistence.install_fresh_host_session(durable_session("host-transaction"));

    let outcome = futures_executor::block_on(persistence.append_history_turn(
        &mut runtime,
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("ship it"), "done"))),
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::VisualEpoch,
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .expect("host refusal is observable as uncommitted");

    assert_eq!(outcome, HistoryAppendOutcome::Uncommitted);
    assert!(runtime.history().is_empty());
    assert!(persistence.host_session.as_ref().unwrap().state.history.is_empty());
    assert_eq!(persistence.cached_session_title(), None);
}

#[test]
fn live_session_transition_defers_only_active_cooperative_requests() {
    let cases = [
        (
            false,
            true,
            None,
            LiveSessionTransitionEvent::Request(BackgroundSessionPolicy::CarryForward),
            LiveSessionTransitionDecision {
                pending_policy: None,
                action: LiveSessionTransitionAction::ApplyNow(BackgroundSessionPolicy::CarryForward),
            },
        ),
        (
            true,
            false,
            None,
            LiveSessionTransitionEvent::Request(BackgroundSessionPolicy::StopAndForget),
            LiveSessionTransitionDecision {
                pending_policy: None,
                action: LiveSessionTransitionAction::ApplyNow(BackgroundSessionPolicy::StopAndForget),
            },
        ),
        (
            true,
            true,
            None,
            LiveSessionTransitionEvent::Request(BackgroundSessionPolicy::CarryForward),
            LiveSessionTransitionDecision {
                pending_policy: Some(BackgroundSessionPolicy::CarryForward),
                action: LiveSessionTransitionAction::CancelAndDefer,
            },
        ),
        (
            true,
            true,
            Some(BackgroundSessionPolicy::CarryForward),
            LiveSessionTransitionEvent::Request(BackgroundSessionPolicy::StopAndForget),
            LiveSessionTransitionDecision {
                pending_policy: Some(BackgroundSessionPolicy::StopAndForget),
                action: LiveSessionTransitionAction::None,
            },
        ),
        (
            true,
            true,
            Some(BackgroundSessionPolicy::StopAndForget),
            LiveSessionTransitionEvent::Settle,
            LiveSessionTransitionDecision {
                pending_policy: Some(BackgroundSessionPolicy::StopAndForget),
                action: LiveSessionTransitionAction::None,
            },
        ),
        (
            true,
            false,
            Some(BackgroundSessionPolicy::StopAndForget),
            LiveSessionTransitionEvent::Settle,
            LiveSessionTransitionDecision {
                pending_policy: None,
                action: LiveSessionTransitionAction::ApplyPending(BackgroundSessionPolicy::StopAndForget),
            },
        ),
        (
            true,
            false,
            None,
            LiveSessionTransitionEvent::Settle,
            LiveSessionTransitionDecision {
                pending_policy: None,
                action: LiveSessionTransitionAction::None,
            },
        ),
    ];

    for (cooperative, processing, pending, event, expected) in cases {
        assert_eq!(
            decide_live_session_transition(cooperative, processing, pending, event),
            expected
        );
    }

    let mut persistence = Persistence::default();
    assert_eq!(
        persistence.apply_live_session_transition(
            true,
            true,
            LiveSessionTransitionEvent::Request(BackgroundSessionPolicy::CarryForward),
        ),
        LiveSessionTransitionAction::CancelAndDefer
    );
    assert_eq!(
        persistence.pending_live_session_policy(),
        Some(BackgroundSessionPolicy::CarryForward)
    );
    assert_eq!(
        persistence.apply_live_session_transition(true, false, LiveSessionTransitionEvent::Settle),
        LiveSessionTransitionAction::ApplyPending(BackgroundSessionPolicy::CarryForward)
    );
    assert_eq!(persistence.pending_live_session_policy(), None);
}

#[test]
fn upgrade_notice_body_identifies_stable_notes_and_dev_changes() {
    let cases = [
        (
            UpgradeNotice {
                version: "9.9.9".into(),
                channel: trogonai_harness_types::Channel::Stable,
                previous_revision: String::new(),
                revision: String::new(),
            },
            "trogonai-agent has been updated to v9.9.9 (\x1b]8;;https://github.com/TrogonStack/trogonai/releases\x1b\\\
                 \x1b[4mnotes\x1b[24m\x1b]8;;\x1b\\)",
        ),
        (
            UpgradeNotice {
                version: "9.9.9".into(),
                channel: trogonai_harness_types::Channel::Dev,
                previous_revision: "1111111111111111111111111111111111111111".into(),
                revision: "abcdef0123456789abcdef0123456789abcdef01".into(),
            },
            "trogonai-agent has been updated to dev abcdef012345 (v9.9.9) (\x1b]8;;https://github.com/TrogonStack/trogonai/compare/1111111111111111111111111111111111111111...abcdef0123456789abcdef0123456789abcdef01\x1b\\\
                 \x1b[4mchanges\x1b[24m\x1b]8;;\x1b\\)",
        ),
        (
            UpgradeNotice {
                version: "9.9.9".into(),
                channel: trogonai_harness_types::Channel::Dev,
                previous_revision: String::new(),
                revision: "abcdef0123456789abcdef0123456789abcdef01".into(),
            },
            "trogonai-agent has been updated to dev abcdef012345 (v9.9.9) (\x1b]8;;https://github.com/TrogonStack/trogonai/commit/abcdef0123456789abcdef0123456789abcdef01\x1b\\\
                 \x1b[4mchanges\x1b[24m\x1b]8;;\x1b\\)",
        ),
    ];

    for (upgrade, expected) in cases {
        let mut body = String::new();
        write_upgrade_notice_body(&upgrade, &mut body).expect("upgrade notice body");
        assert_eq!(body, expected);
    }
}

#[test]
fn a_cancelled_healthy_append_clears_an_earlier_degraded_warning() {
    let harness = NativeHarness::new();
    let host = harness.host();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    let root = futures_executor::block_on(SessionsRoot::from_home(home.as_ref(), "/home/test", OpenMode::Writable))
        .expect("sessions root");
    let mut persistence = Persistence::default();
    let mut live = SessionRuntime::new(20);
    persistence.install_store(SessionStore::new(
        root,
        WorkspaceRoot::new("/workspace").expect("workspace root"),
        Arc::new(NativeSettings),
    ));
    start_native(&mut persistence, durable_session("old"), &host);
    let turn = || HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("prompt"), "reply")));
    let stopping = SessionLogOptions {
        crash_points: Arc::new(StopsAt(Boundary::AfterEventSync)),
        ..Default::default()
    };
    assert!(
        futures_executor::block_on(persistence.append_history_turn(
            &mut live,
            turn(),
            0,
            0,
            None,
            UnixMillis::new(2),
            HistoryAppendMode::Strict,
            &stopping,
            &host,
        ))
        .is_err()
    );
    assert!(persistence.degraded_warning_emitted());
    start_native(&mut persistence, durable_session("new"), &host);
    assert!(
        persistence
            .writable()
            .expect("healthy writer")
            .degraded_tail()
            .is_none()
    );

    let gate = home.faults().hold_file_sync();
    let options = SessionLogOptions::default();
    let mut append = Box::pin(persistence.append_history_turn(
        &mut live,
        turn(),
        0,
        0,
        None,
        UnixMillis::new(3),
        HistoryAppendMode::Strict,
        &options,
        &host,
    ));
    assert!(
        append
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
            .is_pending()
    );
    assert!(gate.entered());
    drop(append);
    gate.release();

    assert!(live.history().is_empty());
    assert!(!persistence.degraded_warning_emitted());
}
