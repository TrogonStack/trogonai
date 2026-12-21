use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_state::LeafName;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode};
use trogonai_harness_types::config::{EffortName, ReasoningEffort};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, Profile};

use crate::durable_state::DurableSessionPreferences;
use crate::event_log_session::write_event_log_session;
use crate::latest_publish::HeldCommitWait;
use crate::log::Options;
use crate::start::start_writable_session;

use super::*;

const LEGACY: &str = r#"{"schema_version":2,"id":"s1","workspace_root":"/kept","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":7,"total_output_tokens":3}"#;

struct Counting(AtomicU8);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: FixedTimer,
    entropy: Counting,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer,
            entropy: Counting(AtomicU8::new(1)),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: &self.timer,
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("r-model").expect("a model name"),
        effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort")),
        fast_mode: false,
    }
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/asked-here").expect("an absolute root")
}

fn session(id: &str) -> SessionId {
    SessionId::new(id).expect("a session id")
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new(format!("settings-for{}", workspace_root.as_str())).expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

fn store(home: &Arc<MemoryPrivateDir>, mode: OpenMode) -> SessionStore {
    let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", mode)).expect("a root under a fresh home");
    SessionStore::new(root, workspace(), Arc::new(Settings))
}

fn with_legacy(text: &str) -> Arc<MemoryPrivateDir> {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    sessions
        .put_dir("s1", Mode::PRIVATE_DIR)
        .put_file(MANIFEST_FILE, text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    home
}

fn resume(allow_large: bool) -> ResumeOptions {
    ResumeOptions {
        allow_large_legacy: allow_large,
        seed_preferences: Some(preferences()),
        log: Options::default(),
        keep_recorded_workspace: false,
    }
}

fn read(store: &SessionStore, harness: &Harness, options: &ResumeOptions) -> ReadOnlyDetail {
    block_on(store.load_read_only_detail(&session("s1"), options, &harness.host())).expect("the session reads")
}

fn empty_home() -> Arc<MemoryPrivateDir> {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    home
}

fn started(store: &SessionStore, harness: &Harness, id: &str) {
    let state = DurableSessionState::new(session(id), workspace(), UnixMillis::new(100), preferences());
    let wait = HeldCommitWait {
        within: Duration::from_millis(2000),
        clock: Arc::clone(&harness.clock),
        timer: Arc::new(FixedTimer::on(FixedClock::new())),
        cancel: harness.cancel.clone(),
    };
    block_on(start_writable_session(
        store,
        state,
        &Options::default(),
        wait,
        &harness.host(),
    ))
    .expect("a fresh session");
}

#[test]
fn the_session_a_project_is_pointed_at_is_the_one_started_in_it() {
    let home = empty_home();
    let store = store(&home, OpenMode::Writable);
    let harness = Harness::new();
    started(&store, &harness, "s1");

    let pointer = block_on(store.latest_pointer(&workspace()))
        .expect("a pointer that reads")
        .expect("a project that has been in a session");

    assert_eq!(pointer.session_id, session("s1"));
    assert!(block_on(store.latest_pointer_still_matches(&workspace(), &pointer)));
}

#[test]
fn a_pointer_naming_a_different_session_than_the_one_read_is_not_a_match() {
    let home = empty_home();
    let store = store(&home, OpenMode::Writable);
    let harness = Harness::new();
    started(&store, &harness, "s1");

    let stale = LatestPointer {
        session_id: session("s2"),
        updated_at: UnixMillis::new(100),
    };

    assert!(!block_on(store.latest_pointer_still_matches(&workspace(), &stale)));
}

#[test]
fn a_store_with_nowhere_to_keep_sessions_points_at_nothing() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let store = store(&home, OpenMode::ReadOnly);

    assert!(
        block_on(store.latest_pointer(&workspace()))
            .expect("nothing there is not a failure")
            .is_none()
    );
    assert!(
        block_on(store.pending_latest_session_id(&workspace()))
            .expect("nothing there is not a failure")
            .is_none()
    );
}

#[test]
fn a_session_written_as_a_snapshot_is_read_as_one_rather_than_migrated_past() {
    let home = with_legacy(LEGACY);
    let store = store(&home, OpenMode::ReadOnly);
    let harness = Harness::new();

    let detail = read(&store, &harness, &resume(false));

    assert_eq!(detail.storage_format, StorageFormat::LegacyV2);
    assert_eq!(detail.state.total_input_tokens, 7);
    assert_eq!(
        detail.state.workspace_root.as_str(),
        "/kept",
        "reading a session does not move it into the project it was read from"
    );
    assert_eq!(detail.summary.id, session("s1"));
}

#[test]
fn a_snapshot_naming_another_session_is_not_the_one_that_was_asked_for() {
    let home = with_legacy(&LEGACY.replace("\"id\":\"s1\"", "\"id\":\"s2\""));
    let store = store(&home, OpenMode::ReadOnly);
    let harness = Harness::new();

    assert!(matches!(
        block_on(store.load_read_only_detail(&session("s1"), &resume(false), &harness.host())),
        Err(ReadError::Malformed(_))
    ));
}

#[test]
fn a_snapshot_recording_no_preferences_is_read_with_the_ones_its_own_project_settles_on() {
    let home = with_legacy(LEGACY);
    let store = store(&home, OpenMode::ReadOnly);
    let harness = Harness::new();

    let detail = read(&store, &harness, &ResumeOptions::default());

    assert_eq!(
        detail.state.preferences.model.as_str(),
        "settings-for/kept",
        "the settings that apply are the ones of the project the session names, not the one it was read from"
    );
}

#[test]
fn a_session_nobody_stored_is_not_found() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let store = store(&home, OpenMode::Writable);
    let harness = Harness::new();

    assert!(matches!(
        block_on(store.load_read_only_detail(&session("s1"), &resume(false), &harness.host())),
        Err(ReadError::Open(SessionOpenError::NotFound))
    ));
}

#[test]
fn a_session_written_as_a_log_reads_back_as_the_session_it_holds() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let store = store(&home, OpenMode::Writable);
    let harness = Harness::new();
    let id = session("s1");
    let directory = block_on(
        store
            .root()
            .require_writable()
            .expect("a writable root")
            .child(&LeafName::from_static("s1")),
    )
    .expect("a session directory");
    block_on(write_event_log_session(
        &directory,
        &DurableSessionState::new(id.clone(), workspace(), UnixMillis::new(100), preferences()),
        harness.host().entropy,
    ));

    let detail =
        block_on(store.load_read_only_detail(&id, &resume(false), &harness.host())).expect("the session reads");

    assert_eq!(detail.storage_format, StorageFormat::SchemaV3);
    assert_eq!(detail.state.id, id);
}

#[test]
fn a_cache_nobody_wrote_is_no_answer_rather_than_a_failure() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let store = store(&home, OpenMode::Writable);

    assert!(block_on(store.read_state_summary(&MemoryFileSystem::new())).is_none());
}

#[test]
fn a_page_length_is_at_least_one_session_long() {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);

    assert_eq!(store(&home, OpenMode::ReadOnly).showing(0).resume_page_limit(), 1);
    assert_eq!(store(&home, OpenMode::ReadOnly).showing(4).resume_page_limit(), 4);
}

fn snapshotted(id: usize, digest: &str, stored: Option<&str>) -> HistoryTurn {
    let mut user = UserTurn::new("look");
    user.images.push(ImageAttachment {
        id,
        path: "/tmp/a.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: stored.map(str::to_owned),
        snapshot_sha256: Some(digest.to_owned()),
    });
    AssistantHistoryTurn::new(user, "seen").into()
}

#[test]
fn a_snapshot_recorded_beside_a_session_is_resolved_against_where_it_was_read_from() {
    let digest = "a".repeat(64);
    let mut history = vec![snapshotted(3, &digest, Some("images/image-3-aaaaaaaaaaaaaaaa.bin"))];

    resolve_snapshot_locators(
        &mut history,
        Path::new("/home/ada/.trogonai-agent/sessions"),
        &session("s1"),
    )
    .expect("a name the image itself decides");

    assert_eq!(
        history[0].user().expect("a user turn").images[0]
            .snapshot_path
            .as_deref(),
        Some("/home/ada/.trogonai-agent/sessions/s1/images/image-3-aaaaaaaaaaaaaaaa.bin")
    );
}

#[test]
fn a_recorded_path_that_is_not_the_name_the_image_decides_is_refused() {
    let digest = "a".repeat(64);
    for stored in [
        "images/../../etc/passwd",
        "/etc/passwd",
        "images/image-3-bbbbbbbbbbbbbbbb.bin",
        "image-3-aaaaaaaaaaaaaaaa.bin",
    ] {
        let mut history = vec![snapshotted(3, &digest, Some(stored))];
        assert!(
            resolve_snapshot_locators(
                &mut history,
                Path::new("/home/ada/.trogonai-agent/sessions"),
                &session("s1"),
            )
            .is_err(),
            "{stored} is not a name trogonai writes"
        );
    }
}

#[test]
fn an_image_with_nothing_snapshotted_is_left_where_it_is() {
    let digest = "a".repeat(64);
    let mut history = vec![snapshotted(3, &digest, None)];

    resolve_snapshot_locators(&mut history, Path::new("/s"), &session("s1")).expect("nothing to resolve");

    assert!(
        history[0].user().expect("a user turn").images[0]
            .snapshot_path
            .is_none()
    );
}

#[test]
fn an_image_that_was_never_catalogued_names_no_snapshot() {
    let digest = "a".repeat(64);
    assert!(
        SnapshotLeaf::of(&ImageAttachment {
            id: 0,
            path: "/tmp/a.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: Some(digest),
        })
        .is_err()
    );
}
