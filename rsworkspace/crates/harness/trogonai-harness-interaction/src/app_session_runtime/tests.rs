use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::input_completion_runtime::route_session_picker_move;
use trogonai_harness_config::CommitFailure;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, Timer};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_types::history::{AssistantHistoryTurn, InterruptedHistoryTurn, SnapshotFileHold};
use trogonai_harness_types::{ConversationLanguage, ImageAttachment, Profile, UnixMillis, UserTurn};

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

/// Which file sync of a session's first turn is the log's own.
///
/// The title that turn gives the session is written first, to the manifest and then beside it, and
/// failing either of those does not fail the turn.
const FIRST_TURN_LOG_SYNC: u32 = 3;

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
}

#[derive(Debug)]
struct NativeSettings;

#[async_trait::async_trait]
impl MigrationSettings for NativeSettings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences("model")
    }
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
            .start_conversation_session(state, &SessionLogOptions::default(), host),
    )
    .expect("native session starts");
    persistence.replace_writable(Some(NativeWritableSession::from_conversation(writable)));
    persistence.session_preferences = Some(preferences);
}

/// How many turns the open session's log on disk reads back with.
fn saved_turns(persistence: &Persistence, host: &SessionHost<'_>) -> usize {
    let session_id = &persistence.writable().expect("an open session").state().id;
    saved_state(persistence, session_id, host).history.len()
}

/// The prompts of the turns a session's log on disk reads back with, in order.
fn saved_prompts(persistence: &Persistence, host: &SessionHost<'_>) -> Vec<String> {
    let session_id = &persistence.writable().expect("an open session").state().id;
    prompts_of(&saved_state(persistence, session_id, host).history.turns())
}

/// The durable state a session's log on disk reads back with.
fn saved_state(persistence: &Persistence, session_id: &SessionId, host: &SessionHost<'_>) -> DurableSessionState {
    futures_executor::block_on(persistence.store().expect("a native store").load_read_only(
        session_id,
        &ResumeOptions::default(),
        host,
    ))
    .expect("the saved session reads back")
}

/// The prompts of a history's turns, in order.
fn prompts_of(history: &[HistoryTurn]) -> Vec<String> {
    history
        .iter()
        .map(|turn| match turn {
            HistoryTurn::Assistant(assistant) => assistant.user.text.clone(),
            other => panic!("expected an assistant turn, got {other:?}"),
        })
        .collect()
}

fn native_store() -> SessionStore {
    native_store_in(&MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR))
}

fn native_store_in(home: &MemoryPrivateDir) -> SessionStore {
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    let root = futures_executor::block_on(SessionsRoot::from_home(home, "/home/test", OpenMode::Writable))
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
fn an_ordinary_handoff_passes_over_a_pristine_session() {
    let id = SessionId::new("session").unwrap();
    let state = ResumeHandoffState::from_facts(ResumeHandoffIntent::Requested, Some((&id, true)));

    assert_eq!(state, ResumeHandoffState::PristineSession);
}

#[test]
fn upgrade_handoff_owns_a_validated_pristine_session_id() {
    let id = SessionId::new("session").unwrap();
    let state = ResumeHandoffState::from_facts(ResumeHandoffIntent::UpgradeRequested, Some((&id, true)));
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
        next_revision: RefCell::new(b"second".to_vec()),
        ..MemoryHostSessionStore::default()
    });
    let mut persistence = Persistence::default();
    persistence.install_host_store(store.clone());
    persistence.install_loaded_host_session(first);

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
fn native_close_hands_off_the_session_it_released() {
    let harness = NativeHarness::new();
    let mut persistence = Persistence::default();
    persistence.install_store(native_store());
    start_native(&mut persistence, durable_session("resume-me"), &harness.host());
    persistence.request_upgrade_resume_handoff();

    let handoff =
        futures_executor::block_on(persistence.close_native_session(&SessionLogOptions::default(), &harness.host()));

    assert_eq!(
        handoff.as_ref().map(|handoff| handoff.session_id()),
        Some(&SessionId::new("resume-me").unwrap())
    );
    assert!(persistence.writable().is_none());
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
fn a_session_being_opened_holds_the_selection_and_search_until_refused_or_closed() {
    let mut runtime = loaded_runtime(&["first", "second"], false);

    assert!(runtime.begin_resume());
    assert!(runtime.picker().is_resuming());
    assert!(!runtime.begin_resume(), "a second Enter does not open another session");
    assert!(!route_session_picker_move(&mut runtime, false, MenuStep::Next, 2));
    assert_eq!(
        runtime.picker().selected(),
        0,
        "the selection holds while the session opens"
    );
    runtime.search("needle", Duration::ZERO);
    assert!(
        runtime.take_page_request().is_none(),
        "the search holds while the session opens"
    );

    runtime.refuse_selection(ResumeFailure::OpenElsewhere);
    assert!(!runtime.picker().is_resuming(), "a refusal ends the open");
    assert!(runtime.begin_resume());
    runtime.cancel();
    assert!(!runtime.picker().is_resuming(), "closing the picker ends the open");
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
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("visual-transaction"), &harness.host());
    let hold = Arc::new(CountingSnapshotHold::default());
    let finished = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("ship it"),
        "done",
    ))))
    .holding(hold.clone());
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);

    let first = futures_executor::block_on(persistence.append_finished_prompt(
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
    assert_eq!(saved_turns(&persistence, &harness.host()), 1);
    assert_eq!(persistence.cached_session_title(), Some("ship it"));
    assert_eq!(hold.transfers.load(Ordering::Relaxed), 1);
}

#[test]
fn a_refused_finished_prompt_stays_live_and_later_prompts_are_saved() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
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
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);

    let outcome = futures_executor::block_on(persistence.append_finished_prompt(
        &mut runtime,
        &first,
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::FinishedPrompt,
        &SessionLogOptions::default(),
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
    assert!(persistence.shutdown_failure.is_some());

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
    .expect("a later clean turn is saved");

    assert_eq!(outcome, HistoryAppendOutcome::Committed);
    assert_eq!(runtime.history().len(), 2);
    // The refused turn is written again, ahead of the turn that came after it: TrogonStack/trogonai#3826.
    assert_eq!(saved_turns(&persistence, &harness.host()), 2);
    assert_eq!(saved_prompts(&persistence, &harness.host()), ["first", "second"]);
    assert!(
        !persistence
            .writable()
            .expect("an open session")
            .has_refused_history_turns()
    );
    // Writing the kept turn recovers the save, so the session shuts down cleanly.
    assert!(persistence.take_shutdown_failure().is_none());

    // A resume after that shows both turns, in order.
    let saved = saved_state(
        &persistence,
        &SessionId::new("finished-transaction").unwrap(),
        &harness.host(),
    );
    let mut resumed = SessionRuntime::new(20);
    persistence
        .hydrate_resumed_session(&mut resumed, &saved)
        .expect("the recovered session resumes");
    assert_eq!(resumed.history().len(), 2);
    assert_eq!(prompts_of(resumed.history()), ["first", "second"]);
}

#[test]
fn a_refused_turn_is_written_in_order_when_the_session_closes() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("close-flush"), &harness.host());
    let hold = Arc::new(CountingSnapshotHold::default());
    let first = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("first"),
        "visible",
    ))))
    .holding(hold.clone());
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);

    let outcome = futures_executor::block_on(persistence.append_finished_prompt(
        &mut runtime,
        &first,
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::FinishedPrompt,
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .expect("a definite refusal degrades after rendering");

    assert!(matches!(
        outcome,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);
    assert!(
        persistence
            .writable()
            .expect("an open session")
            .has_refused_history_turns()
    );

    persistence.request_upgrade_resume_handoff();
    let handoff =
        futures_executor::block_on(persistence.close_native_session(&SessionLogOptions::default(), &harness.host()));

    assert_eq!(
        handoff.as_ref().map(|handoff| handoff.session_id()),
        Some(&SessionId::new("close-flush").unwrap())
    );
    assert!(persistence.writable().is_none());
    // Closing wrote the kept turn, so the refusal is recovered, not a failure.
    assert!(persistence.take_shutdown_failure().is_none());
    let saved = saved_state(&persistence, &SessionId::new("close-flush").unwrap(), &harness.host());
    assert_eq!(prompts_of(saved.history.turns()), ["first"]);
    let mut resumed = SessionRuntime::new(20);
    persistence
        .hydrate_resumed_session(&mut resumed, &saved)
        .expect("the closed session resumes");
    assert_eq!(resumed.history().len(), 1);
}

#[test]
fn an_unrelated_shutdown_failure_survives_a_recovered_refusal() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("unrelated-failure"), &harness.host());
    let finished = |prompt: &str, reply: &str| {
        FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new(prompt),
            reply,
        ))))
    };
    let append =
        |runtime: &mut SessionRuntime, persistence: &mut Persistence, finished: &FinishedPrompt, timestamp: i64| {
            futures_executor::block_on(persistence.append_finished_prompt(
                runtime,
                finished,
                10,
                4,
                None,
                UnixMillis::new(timestamp),
                HistoryAppendMode::FinishedPrompt,
                &SessionLogOptions::default(),
                &harness.host(),
            ))
        };

    // A definite refusal is recorded as one that writing the kept turn recovers.
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);
    append(&mut runtime, &mut persistence, &finished("first", "one"), 9)
        .expect("a definite refusal degrades after rendering");
    assert!(persistence.take_shutdown_failure().is_some());

    // A later, unrelated failure replaces it and is never dropped by a recovery.
    persistence.record_shutdown_failure("durable queue confirmation failed");
    home.faults().heal();
    let second = append(&mut runtime, &mut persistence, &finished("second", "two"), 10)
        .expect("the refused turn and the next one are saved");
    assert_eq!(second, HistoryAppendOutcome::Committed);
    assert_eq!(saved_turns(&persistence, &harness.host()), 2);
    assert_eq!(
        persistence.take_shutdown_failure().as_deref(),
        Some("durable queue confirmation failed")
    );
}

#[test]
fn a_recoverable_refusal_never_replaces_an_unrecoverable_failure() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(
        &mut persistence,
        durable_session("unrecoverable-first"),
        &harness.host(),
    );
    let finished = |prompt: &str, reply: &str| {
        FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new(prompt),
            reply,
        ))))
    };
    let append =
        |runtime: &mut SessionRuntime, persistence: &mut Persistence, finished: &FinishedPrompt, timestamp: i64| {
            futures_executor::block_on(persistence.append_finished_prompt(
                runtime,
                finished,
                10,
                4,
                None,
                UnixMillis::new(timestamp),
                HistoryAppendMode::FinishedPrompt,
                &SessionLogOptions::default(),
                &harness.host(),
            ))
        };

    // A definite refusal is recorded as one that writing the kept turn recovers.
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);
    append(&mut runtime, &mut persistence, &finished("first", "one"), 9)
        .expect("a definite refusal degrades after rendering");

    // A failure that recovery cannot fix replaces it and stays recorded.
    persistence.record_shutdown_failure("durable queue confirmation failed");

    // A later definite refusal must not make that failure recoverable again.
    home.faults().fail_file_sync_at(1);
    let second = append(&mut runtime, &mut persistence, &finished("second", "two"), 10)
        .expect("a second definite refusal degrades after rendering");
    assert!(matches!(
        second,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert!(persistence.shutdown_failure.is_some());

    // Storage heals; the next append writes every kept turn, in order, and recovers.
    home.faults().heal();
    let third = append(&mut runtime, &mut persistence, &finished("third", "three"), 11)
        .expect("the refused turns and the next one are saved");
    assert_eq!(third, HistoryAppendOutcome::Committed);
    assert_eq!(saved_turns(&persistence, &harness.host()), 3);
    assert_eq!(
        persistence.take_shutdown_failure().as_deref(),
        Some("durable queue confirmation failed"),
        "a failure recovery cannot fix is never replaced by a recoverable one"
    );
}

#[test]
fn refused_turns_are_retried_in_order_across_later_appends() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("retried-tail"), &harness.host());
    let finished = |prompt: &str, reply: &str| {
        FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new(prompt),
            reply,
        ))))
    };
    let append =
        |runtime: &mut SessionRuntime, persistence: &mut Persistence, finished: &FinishedPrompt, timestamp: i64| {
            futures_executor::block_on(persistence.append_finished_prompt(
                runtime,
                finished,
                10,
                4,
                None,
                UnixMillis::new(timestamp),
                HistoryAppendMode::FinishedPrompt,
                &SessionLogOptions::default(),
                &harness.host(),
            ))
        };

    // The first turn's own log sync fails, so it stays live but unsaved.
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);
    let first = append(&mut runtime, &mut persistence, &finished("first", "one"), 9)
        .expect("a definite refusal degrades after rendering");
    assert!(matches!(
        first,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(runtime.history().len(), 1);
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);

    // The next append retries the refused turn first, and that write is refused too.
    home.faults().fail_file_sync_at(1);
    let second = append(&mut runtime, &mut persistence, &finished("second", "two"), 10)
        .expect("a second definite refusal degrades after rendering");
    assert!(matches!(
        second,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(runtime.history().len(), 2);
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);

    // Once storage works again, the next append writes both refused turns, in order, ahead of it.
    home.faults().heal();
    let third = append(&mut runtime, &mut persistence, &finished("third", "three"), 11)
        .expect("the refused turns and the next one are saved");
    assert_eq!(third, HistoryAppendOutcome::Committed);
    assert_eq!(runtime.history().len(), 3);
    assert_eq!(saved_turns(&persistence, &harness.host()), 3);
    assert_eq!(
        saved_prompts(&persistence, &harness.host()),
        ["first", "second", "third"]
    );
    assert!(
        !persistence
            .writable()
            .expect("an open session")
            .has_refused_history_turns()
    );
}

#[test]
fn an_uncertain_write_is_not_saved_twice() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("uncertain"), &harness.host());
    let hold = Arc::new(CountingSnapshotHold::default());
    let first = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("first"),
        "visible",
    ))))
    .holding(hold.clone());
    // A sticky sync fault fails the log's sync and the rollback's, so the write may have landed.
    home.faults().fail_file_sync();

    let outcome = futures_executor::block_on(persistence.append_finished_prompt(
        &mut runtime,
        &first,
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::FinishedPrompt,
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .expect("an uncertain refusal still keeps the rendered turn");

    assert!(matches!(
        outcome,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(runtime.history().len(), 1);
    assert_eq!(hold.transfers.load(Ordering::Relaxed), 1);
    // The write may have landed, so the turn is never kept to write again.
    assert!(
        !persistence
            .writable()
            .expect("an open session")
            .has_refused_history_turns()
    );
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);

    home.faults().heal();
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
    .expect("the writer stays usable as an outcome, though its writes are refused");

    // The writer stays failed after an uncertain write, no turn is written twice, and
    // the refusal is never recovered into a clean shutdown.
    assert!(matches!(
        outcome,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(runtime.history().len(), 2);
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);
    assert!(persistence.take_shutdown_failure().is_some());
}

#[test]
fn an_uncertain_flush_of_a_refused_turn_neither_duplicates_nor_hands_off() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("uncertain-flush"), &harness.host());
    let finished = |prompt: &str, reply: &str| {
        FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new(prompt),
            reply,
        ))))
    };
    let append =
        |runtime: &mut SessionRuntime, persistence: &mut Persistence, finished: &FinishedPrompt, timestamp: i64| {
            futures_executor::block_on(persistence.append_finished_prompt(
                runtime,
                finished,
                10,
                4,
                None,
                UnixMillis::new(timestamp),
                HistoryAppendMode::FinishedPrompt,
                &SessionLogOptions::default(),
                &harness.host(),
            ))
        };

    // The first turn is definitely refused and kept to write again.
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);
    let first = append(&mut runtime, &mut persistence, &finished("first", "one"), 9)
        .expect("a definite refusal degrades after rendering");
    assert!(matches!(
        first,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);
    assert!(
        persistence
            .writable()
            .expect("an open session")
            .has_refused_history_turns()
    );

    // The next prompt retries the kept turn, and that retry's write is uncertain: the log
    // may already hold the first turn, and the second prompt's own write was never attempted.
    home.faults().fail_file_sync();
    let second = append(&mut runtime, &mut persistence, &finished("second", "two"), 10)
        .expect("an uncertain refusal still keeps the rendered turn");
    assert!(matches!(
        second,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(runtime.history().len(), 2);
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);
    assert!(
        persistence
            .writable()
            .expect("an open session")
            .has_refused_history_turns(),
        "the turn whose retry was uncertain stays owed, so the writer is not used again"
    );

    // Storage heals, but the writer stays failed: a later prompt's own write is never
    // attempted, and the kept turn is not written a second time.
    home.faults().heal();
    let third =
        append(&mut runtime, &mut persistence, &finished("third", "three"), 11).expect("a later prompt still renders");
    assert!(matches!(
        third,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(runtime.history().len(), 3);
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);

    // Closing cannot hand off a session whose log may be missing turns.
    persistence.request_upgrade_resume_handoff();
    let handoff =
        futures_executor::block_on(persistence.close_native_session(&SessionLogOptions::default(), &harness.host()));
    assert!(handoff.is_none());
    assert!(persistence.writable().is_none());
    assert!(persistence.take_shutdown_failure().is_some());
    let saved = saved_state(
        &persistence,
        &SessionId::new("uncertain-flush").unwrap(),
        &harness.host(),
    );
    assert!(saved.history.is_empty());
}

#[test]
fn close_refuses_handoff_when_a_refused_turn_cannot_be_written() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("close-refusal"), &harness.host());
    let finished = |prompt: &str, reply: &str| {
        FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new(prompt),
            reply,
        ))))
    };
    let append =
        |runtime: &mut SessionRuntime, persistence: &mut Persistence, finished: &FinishedPrompt, timestamp: i64| {
            futures_executor::block_on(persistence.append_finished_prompt(
                runtime,
                finished,
                10,
                4,
                None,
                UnixMillis::new(timestamp),
                HistoryAppendMode::FinishedPrompt,
                &SessionLogOptions::default(),
                &harness.host(),
            ))
        };

    // Both turns are definitely refused, so both are owed to the log in order.
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);
    append(&mut runtime, &mut persistence, &finished("first", "one"), 9)
        .expect("a definite refusal degrades after rendering");
    home.faults().fail_file_sync_at(1);
    append(&mut runtime, &mut persistence, &finished("second", "two"), 10)
        .expect("a second definite refusal degrades after rendering");
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);

    // Closing writes the first turn, then storage refuses the second: no handoff is promised.
    home.faults().fail_file_sync_at(2);
    persistence.request_upgrade_resume_handoff();
    let handoff =
        futures_executor::block_on(persistence.close_native_session(&SessionLogOptions::default(), &harness.host()));
    assert!(handoff.is_none());
    assert!(persistence.writable().is_none());
    assert!(persistence.take_shutdown_failure().is_some());
    let saved = saved_state(&persistence, &SessionId::new("close-refusal").unwrap(), &harness.host());
    assert_eq!(prompts_of(saved.history.turns()), ["first"]);
}

#[test]
fn close_refuses_handoff_when_a_refused_turn_write_is_uncertain() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("close-uncertain"), &harness.host());
    let first = FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("first"),
        "visible",
    ))));
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);
    let outcome = futures_executor::block_on(persistence.append_finished_prompt(
        &mut runtime,
        &first,
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::FinishedPrompt,
        &SessionLogOptions::default(),
        &harness.host(),
    ))
    .expect("a definite refusal degrades after rendering");
    assert!(matches!(
        outcome,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);

    // Closing retries the kept turn, and that write is uncertain: the log may hold the turn
    // or not, so no handoff is promised and the session is not written again.
    home.faults().fail_file_sync();
    persistence.request_upgrade_resume_handoff();
    let handoff =
        futures_executor::block_on(persistence.close_native_session(&SessionLogOptions::default(), &harness.host()));
    assert!(handoff.is_none());
    assert!(persistence.writable().is_none());
    assert!(persistence.take_shutdown_failure().is_some());
    let saved = saved_state(
        &persistence,
        &SessionId::new("close-uncertain").unwrap(),
        &harness.host(),
    );
    assert!(saved.history.is_empty());
}

#[test]
fn a_later_uncertain_write_after_a_recovered_refusal_is_not_retried() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(
        &mut persistence,
        durable_session("recovered-then-uncertain"),
        &harness.host(),
    );
    let finished = |prompt: &str, reply: &str| {
        FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new(prompt),
            reply,
        ))))
    };
    let append =
        |runtime: &mut SessionRuntime, persistence: &mut Persistence, finished: &FinishedPrompt, timestamp: i64| {
            futures_executor::block_on(persistence.append_finished_prompt(
                runtime,
                finished,
                10,
                4,
                None,
                UnixMillis::new(timestamp),
                HistoryAppendMode::FinishedPrompt,
                &SessionLogOptions::default(),
                &harness.host(),
            ))
        };

    // The first turn is definitely refused and kept.
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);
    append(&mut runtime, &mut persistence, &finished("first", "one"), 9)
        .expect("a definite refusal degrades after rendering");
    assert_eq!(saved_turns(&persistence, &harness.host()), 0);

    // The kept turn is written cleanly, ahead of the next prompt, whose own write is uncertain.
    futures_executor::block_on(
        persistence
            .writable_mut()
            .expect("an open session")
            .flush_refused_history_turns(&SessionLogOptions::default(), &harness.host()),
    )
    .expect("the kept turn is written");
    assert_eq!(saved_prompts(&persistence, &harness.host()), ["first"]);
    home.faults().fail_file_sync();
    let second = append(&mut runtime, &mut persistence, &finished("second", "two"), 10)
        .expect("an uncertain refusal still keeps the rendered turn");
    assert!(matches!(
        second,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert!(
        !persistence
            .writable()
            .expect("an open session")
            .has_refused_history_turns(),
        "an uncertain write may have landed, so it is never kept to write again"
    );

    // The writer stays failed after the uncertain write: nothing is written twice, and closing
    // refuses to hand off a log that may be missing the second turn.
    home.faults().heal();
    let third =
        append(&mut runtime, &mut persistence, &finished("third", "three"), 11).expect("a later prompt still renders");
    assert!(matches!(
        third,
        HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
    ));
    assert_eq!(runtime.history().len(), 3);
    assert_eq!(saved_prompts(&persistence, &harness.host()), ["first"]);
    persistence.request_upgrade_resume_handoff();
    let handoff =
        futures_executor::block_on(persistence.close_native_session(&SessionLogOptions::default(), &harness.host()));
    assert!(handoff.is_none());
    assert!(persistence.take_shutdown_failure().is_some());
    let saved = saved_state(
        &persistence,
        &SessionId::new("recovered-then-uncertain").unwrap(),
        &harness.host(),
    );
    assert_eq!(prompts_of(saved.history.turns()), ["first"]);
}

#[test]
fn strict_persistence_failure_does_not_mutate_live_history() {
    let harness = NativeHarness::new();
    let mut runtime = SessionRuntime::new(20);
    let mut persistence = Persistence::default();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("strict-transaction"), &harness.host());
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);

    let refused = futures_executor::block_on(persistence.append_history_turn(
        &mut runtime,
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("ship it"), "done"))),
        10,
        4,
        None,
        UnixMillis::new(9),
        HistoryAppendMode::Strict,
        &SessionLogOptions::default(),
        &harness.host(),
    ));

    assert!(matches!(refused, Err(HistoryCommitError::Native(_))));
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
fn a_cancelled_healthy_append_clears_an_earlier_degraded_warning() {
    let harness = NativeHarness::new();
    let host = harness.host();
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let mut persistence = Persistence::default();
    let mut live = SessionRuntime::new(20);
    persistence.install_store(native_store_in(&home));
    start_native(&mut persistence, durable_session("old"), &host);
    let turn = || HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("prompt"), "reply")));
    home.faults().fail_file_sync_at(FIRST_TURN_LOG_SYNC);
    assert!(
        futures_executor::block_on(persistence.append_history_turn(
            &mut live,
            turn(),
            0,
            0,
            None,
            UnixMillis::new(2),
            HistoryAppendMode::Strict,
            &SessionLogOptions::default(),
            &host,
        ))
        .is_err()
    );
    assert!(persistence.degraded_warning_emitted());
    start_native(&mut persistence, durable_session("new"), &host);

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
