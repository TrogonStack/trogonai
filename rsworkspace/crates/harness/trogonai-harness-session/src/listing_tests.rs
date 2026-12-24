use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::counting::CountingPrivateDir;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, PrivateDirHandle};
use trogonai_harness_types::Profile;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, UnixMillis, id::SessionId};

use crate::durable_state::DurableSessionPreferences;
use crate::layout::WorkspaceRoot;
use crate::log_markers::MANIFEST_FILE;
use crate::migration::MigrationSettings;
use crate::root::SessionsRoot;

use super::*;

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

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn snapshot(id: &str, workspace_root: &str, updated_at_ms: i64, turns: &str) -> String {
    let history_len = usize::from(!turns.is_empty());
    format!(
        r#"{{"schema_version":2,"id":"{id}","workspace_root":"{workspace_root}","created_at_ms":100,"updated_at_ms":{updated_at_ms},"conversation_language":"en","history_len":{history_len},"history":[{turns}],"total_input_tokens":0,"total_output_tokens":0}}"#
    )
}

struct Home {
    home: Arc<MemoryPrivateDir>,
    sessions: Arc<MemoryPrivateDir>,
}

impl Home {
    fn new() -> Self {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let sessions = home
            .put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
        Self { home, sessions }
    }

    fn stored(self, name: &str, contents: &str) -> Self {
        self.sessions.put_dir(name, Mode::PRIVATE_DIR).put_file(
            MANIFEST_FILE,
            contents.as_bytes().to_vec(),
            Mode::PRIVATE_FILE,
        );
        self
    }

    fn empty_dir(self, name: &str) -> Self {
        self.sessions.put_dir(name, Mode::PRIVATE_DIR);
        self
    }

    fn store(&self) -> SessionStore {
        self.opened(OpenMode::ReadOnly)
    }

    fn writable_store(&self) -> SessionStore {
        self.opened(OpenMode::Writable)
    }

    fn opened(&self, mode: OpenMode) -> SessionStore {
        let root = block_on(SessionsRoot::from_home(self.home.as_ref(), "/home/ada", mode))
            .expect("a root under a fresh home");
        SessionStore::new(root, workspace(), Arc::new(Settings))
    }

    fn counted_writable_store(&self) -> (SessionStore, Arc<CountingPrivateDir>) {
        let counting = CountingPrivateDir::wrap(Arc::clone(&self.home) as _);
        let root = block_on(SessionsRoot::from_home(
            counting.as_ref(),
            "/home/ada",
            OpenMode::Writable,
        ))
        .expect("a root under a fresh home");
        (SessionStore::new(root, workspace(), Arc::new(Settings)), counting)
    }

    fn canonical_bytes(&self) -> Vec<(String, String, Option<Vec<u8>>)> {
        let mut files = Vec::new();
        for id in self.sessions.names() {
            let Some(dir) = self.sessions.dir(&id) else {
                continue;
            };
            for name in dir.names() {
                if name != crate::display_metadata::SIDECAR_FILE {
                    let bytes = dir.read(&name);
                    files.push((id.clone(), name, bytes));
                }
            }
        }
        files
    }
}

const SPOKEN_IN: &str = r#"{"kind":"assistant","user":{"text":"go","images":[]},"assistant":"ok"}"#;

fn spoken_home() -> Home {
    Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, SPOKEN_IN))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 900, SPOKEN_IN))
}

fn resumable(store: &SessionStore, harness: &Harness) -> ResumableSessionPage {
    block_on(list_resumable_page(
        store,
        SessionListScope::CurrentWorkspace,
        None,
        None,
        &harness.host(),
    ))
    .expect("a page of what can be resumed")
}

fn at_once<T>(future: impl std::future::Future<Output = T>) -> T {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(future).poll(&mut context) {
        std::task::Poll::Ready(value) => value,
        std::task::Poll::Pending => panic!("a memory host answers at once"),
    }
}

fn when_opening(counting: &CountingPrivateDir, suffix: &'static str, mut then: impl FnMut() + Send + 'static) {
    let mut fired = false;
    counting.on_open(move |path| {
        if !fired && path.as_str().ends_with(suffix) {
            fired = true;
            then();
        }
    });
}

#[test]
fn a_session_rewritten_while_the_index_is_rebuilt_keeps_the_index_unwritten() {
    let home = spoken_home();
    let harness = Harness::new();
    let (store, counting) = home.counted_writable_store();
    let sessions = Arc::clone(&home.sessions);
    when_opening(&counting, "/s1/session.json", move || {
        sessions.dir("s2").expect("s2").put_file(
            MANIFEST_FILE,
            snapshot("s2", "/projects/trogonai", 950, SPOKEN_IN).into_bytes(),
            Mode::PRIVATE_FILE,
        );
    });

    let page = resumable(&store, &harness);

    assert_eq!(ids(&page.summaries), ["s2", "s1"]);
    assert!(home.sessions.read(summary_index::INDEX_FILE).is_none());
    assert_eq!(
        ids(&resumable(&home.writable_store(), &harness).summaries),
        ["s2", "s1"]
    );
    assert!(home.sessions.read(summary_index::INDEX_FILE).is_some());
}

#[test]
fn a_session_appended_to_while_the_index_is_rebuilt_keeps_the_index_unwritten() {
    let home = spoken_home();
    let harness = Harness::new();
    let (store, counting) = home.counted_writable_store();
    let sessions = Arc::clone(&home.sessions);
    when_opening(&counting, "/s1/session.json", move || {
        let dir = sessions.dir("s2").expect("s2");
        let mut file = at_once(dir.open_existing_child_file(&LeafName::new(MANIFEST_FILE).expect("a name")))
            .expect("opens")
            .expect("is there");
        let length = dir.read(MANIFEST_FILE).expect("bytes").len() as u64;
        at_once(file.write_at(length, b"\n")).expect("appended");
    });

    resumable(&store, &harness);

    assert!(home.sessions.read(summary_index::INDEX_FILE).is_none());
}

#[test]
fn a_session_taken_away_while_the_index_is_rebuilt_keeps_the_index_unwritten() {
    let home = spoken_home();
    let harness = Harness::new();
    let (store, counting) = home.counted_writable_store();
    let sessions = Arc::clone(&home.sessions);
    when_opening(&counting, "/s1/session.json", move || {
        at_once(sessions.remove_child_tree(&LeafName::new("s2").expect("a name"))).expect("removed");
    });

    resumable(&store, &harness);

    assert!(home.sessions.read(summary_index::INDEX_FILE).is_none());
}

#[test]
fn a_rebuild_cancelled_partway_keeps_the_index_unwritten() {
    let home = spoken_home();
    let harness = Harness::new();
    let (store, counting) = home.counted_writable_store();
    let cancel = harness.cancel.clone();
    when_opening(&counting, "/s1/session.json", move || cancel.cancel());

    resumable(&store, &harness);

    assert!(home.sessions.read(summary_index::INDEX_FILE).is_none());
}

#[test]
fn listing_and_picking_leave_every_session_file_as_they_found_it() {
    let home = spoken_home()
        .stored("s3", &snapshot("s3", "/projects/trogonai", 500, ""))
        .stored("s4", "{not a session}");
    let harness = Harness::new();
    let before = home.canonical_bytes();

    block_on(list(&home.store(), &harness.host()));
    resumable(&home.store(), &harness);
    resumable(&home.writable_store(), &harness);
    resumable(&home.writable_store(), &harness);

    assert_eq!(home.canonical_bytes(), before);
}

#[test]
fn listing_and_picking_agree_on_order_and_break_ties_by_the_larger_name() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 500, SPOKEN_IN))
        .stored("s3", &snapshot("s3", "/projects/trogonai", 500, SPOKEN_IN))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 500, SPOKEN_IN))
        .stored("s0", &snapshot("s0", "/projects/trogonai", 900, SPOKEN_IN));
    let harness = Harness::new();

    let listed = block_on(list(&home.store(), &harness.host()));
    let walked = resumable(&home.store(), &harness);
    let rebuilt = resumable(&home.writable_store(), &harness);
    let indexed = resumable(&home.writable_store(), &harness);

    for page in [&listed, &walked.summaries, &rebuilt.summaries, &indexed.summaries] {
        assert_eq!(ids(page), ["s0", "s3", "s2", "s1"]);
    }
}

fn listed(store: &SessionStore, harness: &Harness) -> SessionListPage {
    block_on(list_page(
        store,
        SessionListScope::CurrentWorkspace,
        None,
        10,
        &harness.host(),
    ))
    .expect("a page")
}

fn indexed_ids(home: &Home) -> Vec<String> {
    let sessions = home.store();
    let index = block_on(summary_index::read_index(
        sessions.root().sessions().expect("a sessions directory"),
    ))
    .expect("an index");
    index
        .summaries()
        .iter()
        .map(|summary| summary.id.as_str().to_owned())
        .collect()
}

fn removed(home: &Home, id: &str) {
    let dir = home.sessions.dir(id).expect("the session");
    for name in dir.names() {
        block_on(dir.remove_child(&LeafName::new(&name).expect("a name"))).expect("removed");
    }
    block_on(home.sessions.remove_child(&LeafName::new(id).expect("a name"))).expect("removed");
}

#[test]
fn a_session_copied_in_behind_the_index_is_listed_picked_and_then_indexed() {
    let home = spoken_home();
    let harness = Harness::new();
    resumable(&home.writable_store(), &harness);
    assert_eq!(indexed_ids(&home), ["s2", "s1"]);

    let home = home
        .stored("s3", &snapshot("s3", "/projects/trogonai", 1200, SPOKEN_IN))
        .stored("s4", "{not a session}");

    let listing = listed(&home.store(), &harness);
    assert_eq!(ids(&listing.summaries), ["s3", "s2", "s1"]);
    assert_eq!(listing.skipped_invalid, 1);
    assert_eq!(ids(&resumable(&home.store(), &harness).summaries), ["s3", "s2", "s1"]);
    assert_eq!(indexed_ids(&home), ["s2", "s1"]);

    assert_eq!(
        ids(&resumable(&home.writable_store(), &harness).summaries),
        ["s3", "s2", "s1"]
    );
    assert_eq!(indexed_ids(&home), ["s3", "s2", "s1"]);
}

#[test]
fn a_session_removed_behind_the_index_is_offered_no_longer() {
    let home = spoken_home();
    let harness = Harness::new();
    resumable(&home.writable_store(), &harness);

    removed(&home, "s2");

    assert_eq!(ids(&listed(&home.store(), &harness).summaries), ["s1"]);
    assert_eq!(ids(&resumable(&home.store(), &harness).summaries), ["s1"]);
    assert_eq!(ids(&resumable(&home.writable_store(), &harness).summaries), ["s1"]);
    assert_eq!(indexed_ids(&home), ["s1"]);
}

#[test]
fn an_index_in_step_reads_only_itself_and_the_sessions_that_will_not_read() {
    let home = spoken_home().stored("s3", "{not a session}");
    let harness = Harness::new();
    resumable(&home.writable_store(), &harness);
    let (store, counting) = home.counted_writable_store();

    let opened = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&opened);
    counting.on_open(move |path| {
        seen.lock().expect("one test").push(path.as_str().to_owned());
    });
    let page = listed(&store, &harness);

    assert_eq!(ids(&page.summaries), ["s2", "s1"]);
    assert_eq!(page.skipped_invalid, 1);
    let opened = opened.lock().expect("one test");
    assert!(
        opened.iter().all(|path| {
            path.ends_with(summary_index::INDEX_FILE)
                || path.ends_with(summary_index::MARKER_FILE)
                || path.contains("/s3/")
        }),
        "{opened:?}"
    );
}

#[test]
fn a_session_file_that_is_not_a_regular_file_is_counted_as_unreadable() {
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""));
    home.sessions
        .put_dir("s2", Mode::PRIVATE_DIR)
        .put_socket(MANIFEST_FILE, Mode::PRIVATE_FILE);
    home.sessions
        .put_dir("s3", Mode::PRIVATE_DIR)
        .put_symlink(MANIFEST_FILE);
    let harness = Harness::new();

    let scan = block_on(scan(&home.store(), DiscoveryMode::ReadOnlyList, &harness.host()));

    assert_eq!(ids(&scan.summaries), ["s1"]);
    assert_eq!(scan.skipped_invalid, 2);
}

fn ids(summaries: &[SessionSummary]) -> Vec<&str> {
    summaries.iter().map(|summary| summary.id.as_str()).collect()
}

#[test]
fn a_directory_of_sessions_is_listed_with_the_one_written_last_at_the_front() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 900, ""))
        .stored("s3", &snapshot("s3", "/projects/trogonai", 500, ""));
    let harness = Harness::new();

    let summaries = block_on(list(&home.store(), &harness.host()));

    assert_eq!(ids(&summaries), ["s2", "s3", "s1"]);
}

#[test]
fn a_name_no_session_is_stored_under_is_not_a_session_that_would_not_read() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .empty_dir(LATEST_SESSIONS_DIR)
        .empty_dir("not a session id");
    let harness = Harness::new();

    let scan = block_on(scan(&home.store(), DiscoveryMode::ReadOnlyList, &harness.host()));

    assert_eq!(ids(&scan.summaries), ["s1"]);
    assert_eq!(
        scan.skipped_invalid, 0,
        "somebody else's directory is not a session trogonai failed to read"
    );
}

#[test]
fn a_session_that_will_not_read_is_counted_rather_than_passed_over_in_silence() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .stored("s2", "{not a session}");
    let harness = Harness::new();

    let scan = block_on(scan(&home.store(), DiscoveryMode::ReadOnlyList, &harness.host()));

    assert_eq!(ids(&scan.summaries), ["s1"]);
    assert_eq!(scan.skipped_invalid, 1);
}

#[test]
fn a_listing_of_this_project_leaves_out_the_sessions_of_another() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .stored("s2", &snapshot("s2", "/projects/elsewhere", 900, ""));
    let harness = Harness::new();

    let summaries = block_on(list_for_workspace(&home.store(), &harness.host()));

    assert_eq!(ids(&summaries), ["s1"]);
}

#[test]
fn a_page_of_no_sessions_or_of_more_than_a_page_holds_is_refused() {
    let home = Home::new();
    let store = home.store();
    let harness = Harness::new();

    for limit in [0, SESSION_LIST_MAX_LIMIT + 1] {
        assert_eq!(
            block_on(list_workspace_page(&store, None, limit, &harness.host())),
            Err(InvalidSessionListLimitError)
        );
    }
}

#[test]
fn a_page_says_whether_there_are_more_sessions_behind_it() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 900, ""))
        .stored("s3", &snapshot("s3", "/projects/trogonai", 500, ""));
    let store = home.store();
    let harness = Harness::new();

    let page = block_on(list_workspace_page(&store, None, 2, &harness.host())).expect("a page of two");

    assert_eq!(ids(&page.summaries), ["s2", "s3"]);
    assert!(page.has_more);

    let rest = block_on(list_workspace_page(
        &store,
        Some(ResumableSessionContinuation {
            updated_at_ms: page.summaries[1].updated_at_ms,
            id: page.summaries[1].id.clone(),
        }),
        2,
        &harness.host(),
    ))
    .expect("the rest");

    assert_eq!(ids(&rest.summaries), ["s1"]);
    assert!(!rest.has_more);
}

#[test]
fn the_session_listing_pages_through_only_the_sessions_there_is_something_to_resume_in() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, SPOKEN_IN))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 900, ""))
        .stored("s3", &snapshot("s3", "/projects/trogonai", 500, SPOKEN_IN))
        .stored("s4", &snapshot("s4", "/projects/trogonai", 50, ""));
    let harness = Harness::new();
    let walked = home.store();
    resumable(&home.writable_store(), &harness);
    let indexed = home.store();

    for store in [walked, indexed] {
        let page = block_on(list_resumable_sessions_page(
            &store,
            SessionListScope::CurrentWorkspace,
            None,
            1,
            &harness.host(),
        ))
        .expect("a page of one");

        assert_eq!(ids(&page.summaries), ["s3"]);
        assert!(page.has_more);

        let rest = block_on(list_resumable_sessions_page(
            &store,
            SessionListScope::CurrentWorkspace,
            Some(ResumableSessionContinuation {
                updated_at_ms: page.summaries[0].updated_at_ms,
                id: page.summaries[0].id.clone(),
            }),
            1,
            &harness.host(),
        ))
        .expect("the rest");

        assert_eq!(ids(&rest.summaries), ["s1"]);
        assert!(!rest.has_more);
    }
}

#[test]
fn the_newest_session_of_this_project_is_the_one_written_last_in_it() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .stored("s2", &snapshot("s2", "/projects/elsewhere", 900, ""));
    let harness = Harness::new();

    let latest =
        block_on(latest_workspace_summary(&home.store(), &workspace(), &harness.host())).expect("this project has one");

    assert_eq!(latest.id.as_str(), "s1");
    assert_eq!(
        block_on(latest_summary(&home.store(), &harness.host()))
            .expect("the machine has one")
            .id
            .as_str(),
        "s2",
        "the newest on the machine is not the newest here"
    );
}

#[test]
fn nothing_stored_and_nothing_that_reads_back_are_different_answers() {
    let harness = Harness::new();

    assert_eq!(
        block_on(latest_summary(&Home::new().store(), &harness.host())),
        Err(NoLatestSessionError::NoneSaved)
    );
    assert_eq!(
        block_on(latest_summary(
            &Home::new().stored("s1", "{not a session}").store(),
            &harness.host()
        )),
        Err(NoLatestSessionError::NoneReadable)
    );
}

#[test]
fn a_session_the_index_never_caught_up_with_is_shown_by_what_was_said_in_it() {
    let spoken_in = r#"{"kind":"assistant","user":{"text":"what happened","images":[]},"assistant":"ok"}"#;
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, spoken_in));
    let mut stale = SessionSummary::new(
        SessionId::new("s1").expect("a session id"),
        UnixMillis::new(100),
        UnixMillis::new(100),
        1,
    );
    stale.workspace_root = Some(workspace());
    home.sessions.put_file(
        summary_index::INDEX_FILE,
        SessionIndex::new(vec![stale]).encode().into_bytes(),
        Mode::PRIVATE_FILE,
    );
    let harness = Harness::new();

    let page = block_on(list_resumable_page(
        &home.store(),
        SessionListScope::CurrentWorkspace,
        None,
        None,
        &harness.host(),
    ))
    .expect("a page of what can be resumed");

    assert_eq!(
        page.summaries.first().expect("the one session stored").title.as_deref(),
        Some("what happened"),
        "an index row nobody filled in is filled in from the session rather than dropped"
    );
}

fn indexed(home: &Home, id: &str, title: Option<&str>) {
    let mut row = SessionSummary::new(
        SessionId::new(id).expect("a session id"),
        UnixMillis::new(100),
        UnixMillis::new(100),
        1,
    );
    row.workspace_root = Some(workspace());
    row.title = title.map(str::to_owned);
    row.display_metadata_present = title.is_some();
    home.sessions.put_file(
        summary_index::INDEX_FILE,
        SessionIndex::new(vec![row]).encode().into_bytes(),
        Mode::PRIVATE_FILE,
    );
}

#[test]
fn every_session_that_reads_is_one_a_subagent_could_be_controlled_through() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .stored("s2", &snapshot("s2", "/elsewhere", 900, ""))
        .stored("s3", "{not a session}");
    let harness = Harness::new();

    let ids = block_on(subagent_control_candidates(&home.store(), &harness.host()));

    assert_eq!(
        ids.iter().map(SessionId::as_str).collect::<Vec<_>>(),
        ["s2", "s1"],
        "a control session is an ordinary session of any project, and one that will not read is not one"
    );
}

/// Writes an index that lists each of `ids`, in that order.
fn indexed_all(home: &Home, ids: &[&str]) {
    let rows = ids
        .iter()
        .map(|id| {
            let mut row = SessionSummary::new(
                SessionId::new(*id).expect("a session id"),
                UnixMillis::new(100),
                UnixMillis::new(100),
                1,
            );
            row.workspace_root = Some(workspace());
            row
        })
        .collect();
    home.sessions.put_file(
        summary_index::INDEX_FILE,
        SessionIndex::new(rows).encode().into_bytes(),
        Mode::PRIVATE_FILE,
    );
}

/// The sessions a page offers, in name order: the index keeps its own order.
fn page_ids(page: &MigrationCandidatePage) -> Vec<&str> {
    let mut ids: Vec<&str> = page.ids.iter().map(SessionId::as_str).collect();
    ids.sort_unstable();
    ids
}

#[test]
fn a_migration_walks_a_snapshot_it_takes_once_rather_than_the_directory() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 100, ""));
    indexed_all(&home, &["s1", "s2"]);
    let store = home.writable_store();
    let harness = Harness::new();

    let page = block_on(relationship_migration_candidates(
        &store,
        MigrationCursor::default(),
        &harness.host(),
    ))
    .expect("a page of what a migration still has to look at");

    assert_eq!(
        page_ids(&page),
        ["s1", "s2"],
        "the sessions worth asking come from the snapshot the migration walks"
    );
    assert!(
        home.sessions
            .names()
            .iter()
            .any(|name| name == crate::constants::MIGRATION_SNAPSHOT_FILE),
        "an index of more than one session is copied before it is walked: {:?}",
        home.sessions.names()
    );
    let finished = block_on(relationship_migration_candidates(&store, page.cursor, &harness.host()))
        .expect("the rest of the snapshot");
    assert!(finished.ids.is_empty() && !finished.has_more, "{finished:?}");
}

#[test]
fn a_first_migration_pass_over_an_index_of_one_session_takes_no_lock_and_writes_no_snapshot() {
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""));
    indexed(&home, "s1", None);
    let store = home.writable_store();
    let harness = Harness::new();
    let entries_before = home.sessions.names();
    let syncs_before = home.home.faults().dir_syncs();

    let page = block_on(relationship_migration_candidates(
        &store,
        MigrationCursor::default(),
        &harness.host(),
    ))
    .expect("a page of what a migration still has to look at");

    assert_eq!(page_ids(&page), ["s1"], "the one session is still offered");
    assert!(!page.has_more);
    assert_eq!(
        home.home.faults().dir_syncs() - syncs_before,
        0,
        "a one-session index is walked where it is, so nothing is made durable"
    );
    assert_eq!(
        home.sessions.names(),
        entries_before,
        "no index-claim lock file and no migration snapshot"
    );

    let again = block_on(relationship_migration_candidates(&store, page.cursor, &harness.host()))
        .expect("a pass that already reached the end");
    assert!(
        again.ids.is_empty() && !again.has_more,
        "a pass that reached the end of the index finds nothing more while it holds still: {again:?}"
    );
    assert_eq!(home.home.faults().dir_syncs() - syncs_before, 0);
}

#[test]
fn a_lone_index_that_is_being_rewritten_is_not_walked_where_it_is() {
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""));
    indexed(&home, "s1", None);
    let store = home.writable_store();
    let sessions = store.root().sessions().expect("an open sessions directory");
    block_on(summary_index::write_index_marker(sessions)).expect("a marker that lands");

    assert_eq!(
        block_on(summary_index::read_lone_session_migration_page(
            sessions,
            MigrationCursor::default(),
        ))
        .expect("an answer"),
        None,
        "a listing marked as half-written is left to the snapshot path"
    );
}

#[test]
fn a_migration_that_walked_a_lone_index_walks_the_snapshot_once_another_session_is_indexed() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 100, ""));
    indexed(&home, "s1", None);
    let store = home.writable_store();
    let harness = Harness::new();
    let lone = block_on(relationship_migration_candidates(
        &store,
        MigrationCursor::default(),
        &harness.host(),
    ))
    .expect("a page from the index");

    indexed_all(&home, &["s1", "s2"]);
    let page = block_on(relationship_migration_candidates(&store, lone.cursor, &harness.host()))
        .expect("a page from the snapshot");

    assert_eq!(
        page_ids(&page),
        ["s1", "s2"],
        "a cursor into the index does not resume a snapshot, so the walk starts over"
    );
    assert!(
        home.sessions
            .names()
            .iter()
            .any(|name| name == crate::constants::MIGRATION_SNAPSHOT_FILE)
    );
}

#[test]
fn a_snapshot_whose_sync_failed_is_refused_and_the_next_pass_walks_it() {
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 100, ""));
    indexed_all(&home, &["s1", "s2"]);
    // The claim's lock file is already there, so the one directory sync the
    // first pass makes is the snapshot's own.
    home.sessions.put_file(
        crate::constants::LATEST_SESSIONS_LOCK_FILE,
        Vec::new(),
        Mode::PRIVATE_FILE,
    );
    let store = home.writable_store();
    let harness = Harness::new();
    home.home.faults().fail_dir_sync_at(1);

    let refused = block_on(relationship_migration_candidates(
        &store,
        MigrationCursor::default(),
        &harness.host(),
    ));

    assert!(
        refused.is_err(),
        "a pass whose snapshot may not survive a crash says so instead of walking it"
    );
    assert_eq!(home.home.faults().dir_syncs(), 1, "the failed sync was the snapshot's");
    assert!(
        home.sessions
            .names()
            .iter()
            .any(|name| name == crate::constants::MIGRATION_SNAPSHOT_FILE),
        "the copy reached the directory before its sync failed"
    );
    let retried = block_on(relationship_migration_candidates(
        &store,
        MigrationCursor::default(),
        &harness.host(),
    ))
    .expect("the next pass walks the copy");
    assert_eq!(page_ids(&retried), ["s1", "s2"]);
}

#[test]
fn a_migration_that_may_not_write_cannot_take_the_snapshot_it_needs() {
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""));
    let harness = Harness::new();

    assert!(
        block_on(relationship_migration_candidates(
            &home.store(),
            MigrationCursor::default(),
            &harness.host(),
        ))
        .is_err(),
        "taking a snapshot is a write, so a read-only store has to say it cannot"
    );
}

#[test]
fn a_renamed_session_is_offered_under_the_name_it_was_given() {
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""));
    indexed(&home, "s1", Some("the old name"));
    let store = home.writable_store();

    block_on(set_indexed_title(
        &store,
        &SessionId::new("s1").expect("a session id"),
        "the new name",
    ))
    .expect("an index that takes the new name");

    let index = block_on(summary_index::read_index(
        store.root().sessions().expect("an open sessions directory"),
    ))
    .expect("an index that reads back");
    assert_eq!(
        index.summaries().first().expect("the one row").title,
        Some("the new name".to_owned()),
        "the index has to follow a rename or the picker keeps the first name forever"
    );
}

#[test]
fn renaming_a_session_the_index_never_heard_of_does_not_add_it() {
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""));
    indexed(&home, "s1", Some("the old name"));
    let store = home.writable_store();

    block_on(set_indexed_title(
        &store,
        &SessionId::new("s2").expect("a session id"),
        "a name for nobody",
    ))
    .expect("an index left as it was");

    let index = block_on(summary_index::read_index(
        store.root().sessions().expect("an open sessions directory"),
    ))
    .expect("an index that reads back");
    assert_eq!(
        ids(index.summaries()),
        ["s1"],
        "a rename says what a session is called, not that there is one"
    );
}

#[test]
fn an_index_set_aside_is_not_read_again_until_something_rebuilds_it() {
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, ""));
    indexed(&home, "s1", Some("the old name"));
    let store = home.writable_store();
    let harness = Harness::new();

    block_on(invalidate_index(&store, &harness.host())).expect("an index that can be set aside");

    assert!(
        block_on(summary_index::read_index(
            store.root().sessions().expect("an open sessions directory"),
        ))
        .is_err(),
        "an index nobody has rebuilt yet must not answer a listing"
    );
}

#[test]
fn a_listing_that_may_write_leaves_the_index_behind_for_the_next_one() {
    let spoken_in = r#"{"kind":"assistant","user":{"text":"go","images":[]},"assistant":"ok"}"#;
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, spoken_in));
    let harness = Harness::new();

    let page = block_on(list_resumable_page(
        &home.writable_store(),
        SessionListScope::CurrentWorkspace,
        None,
        None,
        &harness.host(),
    ))
    .expect("a page of what can be resumed");

    assert_eq!(ids(&page.summaries), ["s1"]);
    assert!(
        home.sessions.read(summary_index::INDEX_FILE).is_some(),
        "a listing that walked the whole directory should leave what it found written down"
    );
}

#[test]
fn a_session_stored_without_a_name_is_listed_under_what_was_said_in_it() {
    let spoken_in = r#"{"kind":"assistant","user":{"text":"what happened","images":[]},"assistant":"ok"}"#;
    let home = Home::new().stored("s1", &snapshot("s1", "/projects/trogonai", 100, spoken_in));
    let harness = Harness::new();

    let page = block_on(list_resumable_page(
        &home.writable_store(),
        SessionListScope::CurrentWorkspace,
        None,
        None,
        &harness.host(),
    ))
    .expect("a page of what can be resumed");

    assert_eq!(
        page.summaries.first().expect("the one session stored").title.as_deref(),
        Some("what happened"),
        "a session nobody named is shown by what was first said in it"
    );
}

#[test]
fn a_session_nothing_was_ever_said_in_is_not_offered_to_resume() {
    let spoken_in = r#"{"kind":"assistant","user":{"text":"go","images":[]},"assistant":"ok"}"#;
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, spoken_in))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 900, ""));
    let harness = Harness::new();

    let page = block_on(list_resumable_page(
        &home.store(),
        SessionListScope::CurrentWorkspace,
        None,
        None,
        &harness.host(),
    ))
    .expect("a page of what can be resumed");

    assert_eq!(ids(&page.summaries), ["s1"]);
}

#[test]
fn a_session_named_by_hand_before_anything_was_said_stays_offered_to_resume() {
    let home = Home::new();
    let harness = Harness::new();
    let store = home.writable_store();
    let mut named = block_on(store.root().start_conversation_session(
        crate::durable_state::DurableSessionState::new(
            SessionId::new("named").expect("a session id"),
            workspace(),
            UnixMillis::new(100),
            DurableSessionPreferences {
                provider: None,
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: ModelId::new("r-model").expect("a model name"),
                effort: ReasoningEffort::Auto,
                fast_mode: false,
            },
        ),
        &crate::log::Options::default(),
        &harness.host(),
    ))
    .expect("a fresh session");
    block_on(named.rename_conversation("Plans for the week")).expect("the name is stored");
    drop(named);

    for store in [home.writable_store(), home.store()] {
        let page = block_on(list_resumable_page(
            &store,
            SessionListScope::CurrentWorkspace,
            None,
            None,
            &harness.host(),
        ))
        .expect("a page of what can be resumed");

        let summary = page.summaries.first().expect("the named session is offered");
        assert_eq!(summary.id.as_str(), "named");
        assert_eq!(summary.title.as_deref(), Some("Plans for the week"));
        assert_eq!(summary.history_len, 0);
    }
}

#[test]
fn the_session_already_open_is_not_offered_as_one_to_go_back_to() {
    let spoken_in = r#"{"kind":"assistant","user":{"text":"go","images":[]},"assistant":"ok"}"#;
    let home = Home::new()
        .stored("s1", &snapshot("s1", "/projects/trogonai", 100, spoken_in))
        .stored("s2", &snapshot("s2", "/projects/trogonai", 900, spoken_in));
    let harness = Harness::new();

    let page = block_on(list_resumable_page(
        &home.store(),
        SessionListScope::CurrentWorkspace,
        None,
        Some(SessionId::new("s2").expect("a session id")),
        &harness.host(),
    ))
    .expect("a page of what can be resumed");

    assert_eq!(ids(&page.summaries), ["s1"]);
}

#[test]
fn a_page_of_turns_is_cut_from_the_end_of_what_the_session_holds() {
    let home = Home::new().stored(
        "s1",
        &snapshot(
            "s1",
            "/projects/trogonai",
            100,
            r#"{"kind":"assistant","user":{"text":"what happened","images":[]},"assistant":"this did"}"#,
        ),
    );
    let harness = Harness::new();
    let page = block_on(load_history_page(
        &home.store(),
        &SessionId::new("s1").expect("a session id"),
        None,
        10,
        &harness.host(),
    ))
    .expect("the session reads");

    assert_eq!(page.history_len, 1);
    assert_eq!(page.turns.len(), 1);
    assert!(page.next_cursor.is_none(), "there is nothing before the first turn");
}

#[test]
fn a_page_of_turns_from_a_session_nobody_stored_is_not_found() {
    let harness = Harness::new();

    assert_eq!(
        block_on(load_history_page(
            &Home::new().store(),
            &SessionId::new("s1").expect("a session id"),
            None,
            10,
            &harness.host(),
        )),
        Err(LoadHistoryPageError::SessionNotFound)
    );
}

#[test]
fn earlier_sessions_named_to_skip_are_not_read_and_the_rest_carry_their_listed_write_time() {
    let home = spoken_home();
    let harness = Harness::new();
    let store = home.store();
    let listed = block_on(list_for_workspace(&store, &harness.host()));

    let all = block_on(crate::project_transcripts::earlier_transcripts(
        &store,
        &harness.host(),
        None,
        |_| false,
    ));
    let rest = block_on(crate::project_transcripts::earlier_transcripts(
        &store,
        &harness.host(),
        None,
        |summary| summary.id.as_str() == "s1",
    ));

    for transcript in &all {
        let summary = listed.iter().find(|summary| summary.id == transcript.id);
        assert_eq!(
            summary.map(|summary| summary.updated_at_ms),
            Some(transcript.updated_at),
            "what the review records matches what a listing shows, so an unchanged session is skipped"
        );
    }
    let ids = |transcripts: &[crate::project_transcripts::ProjectTranscript]| {
        transcripts
            .iter()
            .map(|transcript| transcript.id.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&all), ["s1", "s2"]);
    assert_eq!(ids(&rest), ["s2"]);
}
