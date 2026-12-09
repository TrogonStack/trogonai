use super::*;
use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::ModelId;

use crate::durable_state::DurableSessionPreferences;
use crate::summary_index::MARKER_FILE;

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/work/project").expect("a root")
}

fn session(name: &str) -> SessionId {
    SessionId::new(name).expect("a session id")
}

fn sessions() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn waiting<'a>(clock: &'a FixedClock, timer: &'a FixedTimer, cancel: &'a CancelToken) -> CommitWait<'a> {
    CommitWait {
        within: Duration::from_millis(200),
        clock,
        timer,
        cancel,
    }
}

fn committed(id: &str, updated_at_ms: i64) -> DurableSessionState {
    let mut state = DurableSessionState::new(
        session(id),
        root(),
        UnixMillis::new(1_700_000_000_000),
        DurableSessionPreferences::new(ModelId::new("anthropic/claude-opus-4").expect("a model name")),
    );
    state.updated_at = UnixMillis::new(updated_at_ms);
    state
}

fn pointer_bytes(dir: &Arc<MemoryPrivateDir>, workspace_root: &WorkspaceRoot) -> Option<Vec<u8>> {
    let latest = block_on(dir.open_child_dir(&leaf(LATEST_SESSIONS_DIR))).ok()??;
    let file = block_on(latest.open_child_file(&leaf(&latest_pointer_filename(workspace_root)))).ok()??;
    block_on(file.read_all(MAX_LATEST_POINTER_BYTES)).ok()
}

#[test]
fn a_commit_says_it_is_in_progress_before_it_says_what_it_did() {
    let (dir, store) = sessions();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut cache = LatestCache::new(store, InitialIndexEffect::Maintain);

    block_on(cache.begin(&session("s-1"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect("a boundary nobody else holds");

    let written = pointer_bytes(&dir, &root()).expect("a pending pointer");
    assert_eq!(
        pending_session_id(&written, &root()).expect("a pending pointer"),
        Some(session("s-1"))
    );

    block_on(cache.publish(&committed("s-1", 5))).expect("a commit that finishes");

    let written = pointer_bytes(&dir, &root()).expect("a ready pointer");
    assert_eq!(
        ready_pointer(&written, &root()).expect("a ready pointer"),
        LatestPointer {
            session_id: session("s-1"),
            updated_at: UnixMillis::new(5),
        }
    );
}

#[test]
fn a_session_that_moved_leaves_the_project_it_came_from_told_about_it() {
    let (dir, store) = sessions();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let elsewhere = WorkspaceRoot::new("/work/elsewhere").expect("a root");
    let mut cache = LatestCache::new(store, InitialIndexEffect::Maintain);

    block_on(cache.begin(&session("s-1"), &elsewhere, &root(), waiting(&clock, &timer, &cancel)))
        .expect("a boundary nobody else holds");

    let left_behind = pointer_bytes(&dir, &elsewhere).expect("a pending pointer");
    assert_eq!(
        pending_session_id(&left_behind, &elsewhere).expect("a pending pointer"),
        Some(session("s-1"))
    );
}

#[test]
fn a_pointer_naming_a_later_session_is_not_replaced_by_an_earlier_one() {
    let (dir, store) = sessions();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut first = LatestCache::new(store.clone(), InitialIndexEffect::Maintain);
    block_on(first.begin(&session("s-late"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect("a boundary nobody else holds");
    block_on(first.publish(&committed("s-late", 900))).expect("a commit that finishes");

    let mut second = LatestCache::new(store, InitialIndexEffect::Maintain);
    block_on(second.begin(&session("s-early"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect("a boundary nobody else holds");
    block_on(second.publish(&committed("s-early", 100))).expect("a commit that finishes");

    let written = pointer_bytes(&dir, &root()).expect("a ready pointer");
    assert_eq!(
        ready_pointer(&written, &root()).expect("a ready pointer").session_id,
        session("s-late")
    );
}

#[test]
fn a_commit_told_to_replace_a_pointer_that_has_since_moved_does_not_replace_it() {
    let (_dir, store) = sessions();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut standing = LatestCache::new(store.clone(), InitialIndexEffect::Maintain);
    block_on(standing.begin(&session("s-1"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect("a boundary nobody else holds");
    block_on(standing.publish(&committed("s-1", 10))).expect("a commit that finishes");

    let observed = block_on(read_latest_snapshot_token(&store, &root())).expect("a pointer that is there");

    let mut moved = LatestCache::new(store.clone(), InitialIndexEffect::Maintain);
    block_on(moved.begin(&session("s-2"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect("a boundary nobody else holds");
    block_on(moved.publish(&committed("s-2", 20))).expect("a commit that finishes");

    let mut stale = LatestCache::new(
        store,
        InitialIndexEffect::ReplaceLatestIfCurrent(ConditionalLatestReplacement {
            expected_current_id: session("s-1"),
            discovered_latest: None,
            observed_snapshot: observed,
        }),
    );
    let refused = block_on(stale.begin(&session("s-3"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect_err("a pointer that is no longer the one that was read");

    assert!(matches!(refused, LatestError::BaselineChanged));
}

#[test]
fn a_project_that_has_never_been_committed_in_has_no_pointer_to_read() {
    let (_dir, store) = sessions();

    assert_eq!(
        block_on(read_latest_snapshot_token(&store, &root())).expect("nothing is not a failure"),
        LatestSnapshotToken::Missing
    );
    assert_eq!(
        block_on(read_latest_pointer(&store, &root())).expect("nothing is not a failure"),
        None
    );
    assert_eq!(
        block_on(read_pending_latest_session_id(&store, &root())).expect("nothing is not a failure"),
        None
    );
}

#[test]
fn a_commit_nobody_can_get_the_boundary_for_is_told_so() {
    let (dir, store) = sessions();
    dir.put_file(LATEST_SESSIONS_LOCK_FILE, Vec::new(), Mode::PRIVATE_FILE);
    dir.hold_lock(LATEST_SESSIONS_LOCK_FILE);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut cache = LatestCache::new(store, InitialIndexEffect::Maintain);

    let refused = block_on(cache.begin(&session("s-1"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect_err("somebody else is committing");

    assert!(matches!(refused, LatestError::BoundaryUnavailable));
}

#[test]
fn a_commit_that_is_given_up_on_leaves_the_pending_pointer_where_it_is() {
    let (dir, store) = sessions();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut cache = LatestCache::new(store.clone(), InitialIndexEffect::Maintain);
    block_on(cache.begin(&session("s-1"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect("a boundary nobody else holds");

    cache.abort();

    let written = pointer_bytes(&dir, &root()).expect("a pending pointer");
    assert_eq!(
        pending_session_id(&written, &root()).expect("a pending pointer"),
        Some(session("s-1"))
    );
    let mut next = LatestCache::new(store, InitialIndexEffect::Maintain);
    block_on(next.begin(&session("s-2"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect("a boundary the abandoned commit gave up");
}

#[test]
fn a_commit_asked_to_leave_the_index_alone_leaves_it_alone() {
    let (dir, store) = sessions();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut cache = LatestCache::new(store, InitialIndexEffect::Preserve);

    block_on(cache.begin(&session("s-1"), &root(), &root(), waiting(&clock, &timer, &cancel)))
        .expect("a boundary nobody else holds");

    assert!(
        !dir.names().iter().any(|name| name == MARKER_FILE),
        "an index nobody is rewriting is not marked as being rewritten"
    );
}

#[test]
fn a_pointer_written_is_a_pointer_read_back() {
    let bytes = encode_latest_pointer(
        &root(),
        PointerStatus::Ready,
        &session("s-1"),
        Some(UnixMillis::new(1_700_000_000_000)),
    );
    assert_eq!(
        ready_pointer(bytes.as_bytes(), &root()).expect("a ready pointer"),
        LatestPointer {
            session_id: session("s-1"),
            updated_at: UnixMillis::new(1_700_000_000_000),
        }
    );
}

#[test]
fn a_pointer_still_being_written_names_the_session_but_not_a_ready_one() {
    let bytes = encode_latest_pointer(&root(), PointerStatus::Pending, &session("s-1"), None);
    assert_eq!(
        pending_session_id(bytes.as_bytes(), &root()).expect("a pending pointer"),
        Some(session("s-1"))
    );
    assert_eq!(ready_pointer(bytes.as_bytes(), &root()), Err(PointerError));
}

#[test]
fn a_pointer_that_is_ready_is_no_longer_half_written() {
    let bytes = encode_latest_pointer(&root(), PointerStatus::Ready, &session("s-1"), Some(UnixMillis::new(7)));
    assert_eq!(
        pending_session_id(bytes.as_bytes(), &root()).expect("a decoded pointer"),
        None
    );
}

#[test]
fn a_pointer_that_claims_a_moment_it_cannot_know_yet_is_not_pending() {
    let bytes = br#"{"schema_version":2,"status":"pending","workspace_root":"/work/project","session_id":"s-1","updated_at_ms":5}"#;
    assert_eq!(pending_session_id(bytes, &root()), Err(PointerError));
}

#[test]
fn a_pointer_that_is_neither_ready_nor_pending_is_neither() {
    let bytes = br#"{"schema_version":2,"status":"committed","workspace_root":"/work/project","session_id":"s-1","updated_at_ms":null}"#;
    assert_eq!(pending_session_id(bytes, &root()), Err(PointerError));
    assert_eq!(ready_pointer(bytes, &root()), Err(PointerError));
}

#[test]
fn a_ready_pointer_that_names_nothing_names_nothing_to_resume() {
    let missing_id = br#"{"schema_version":2,"status":"ready","workspace_root":"/work/project","session_id":null,"updated_at_ms":5}"#;
    let missing_moment = br#"{"schema_version":2,"status":"ready","workspace_root":"/work/project","session_id":"s-1","updated_at_ms":null}"#;
    assert_eq!(ready_pointer(missing_id, &root()), Err(PointerError));
    assert_eq!(ready_pointer(missing_moment, &root()), Err(PointerError));
}

#[test]
fn a_pointer_naming_something_no_session_could_be_called_is_not_read() {
    let escaping = br#"{"schema_version":2,"status":"ready","workspace_root":"/work/project","session_id":"../elsewhere","updated_at_ms":5}"#;
    assert_eq!(ready_pointer(escaping, &root()), Err(PointerError));
    let pending = br#"{"schema_version":2,"status":"pending","workspace_root":"/work/project","session_id":"../elsewhere","updated_at_ms":null}"#;
    assert_eq!(pending_session_id(pending, &root()), Err(PointerError));
}

#[test]
fn another_projects_pointer_is_not_this_projects_pointer() {
    let bytes = encode_latest_pointer(
        &WorkspaceRoot::new("/work/other").expect("a root"),
        PointerStatus::Ready,
        &session("s-1"),
        Some(UnixMillis::new(5)),
    );
    assert_eq!(decode_latest_pointer(bytes.as_bytes(), &root()), Err(PointerError));
}

#[test]
fn a_pointer_from_an_trogonai_that_wrote_a_different_record_is_not_read() {
    let older = br#"{"schema_version":1,"status":"ready","workspace_root":"/work/project","session_id":"s-1","updated_at_ms":5}"#;
    assert_eq!(decode_latest_pointer(older, &root()), Err(PointerError));
}

#[test]
fn what_is_not_a_pointer_is_not_read_as_one() {
    let payloads: [&[u8]; 10] = [
        b"",
        b"{}",
        b"[]",
        b"null",
        br#"{"schema_version":2,"status":"ready","workspace_root":"/work/project"}x"#,
        br#"{"schema_version":2.5,"status":"ready","workspace_root":"/work/project"}"#,
        br#"{"schema_version":2,"workspace_root":"/work/project"}"#,
        br#"{"schema_version":2,"status":"ready","workspace_root":"/work/project","extra":1}"#,
        br#"{"schema_version":2,"status":"ready","status":"pending","workspace_root":"/work/project"}"#,
        br#"{"schema_version":2,"status":7,"workspace_root":"/work/project"}"#,
    ];
    for payload in payloads {
        assert_eq!(
            decode_latest_pointer(payload, &root()),
            Err(PointerError),
            "read {} as a pointer",
            String::from_utf8_lossy(payload)
        );
    }
}

#[test]
fn a_pointer_longer_than_one_is_allowed_to_be_is_not_read() {
    let padded = format!(
        "{{\"schema_version\":2,\"status\":\"ready\",\"workspace_root\":\"/work/project\",\"session_id\":\"{}\",\"updated_at_ms\":5}}",
        "s".repeat(MAX_LATEST_POINTER_BYTES)
    );
    assert_eq!(decode_latest_pointer(padded.as_bytes(), &root()), Err(PointerError));
}

#[test]
fn the_later_of_two_sessions_is_the_one_that_moved_last() {
    let earlier = LatestCandidate {
        session_id: session("s-1"),
        updated_at: UnixMillis::new(1),
    };
    let later = LatestCandidate {
        session_id: session("s-2"),
        updated_at: UnixMillis::new(2),
    };
    assert!(latest_candidate_newer(&later, &earlier));
    assert!(!latest_candidate_newer(&earlier, &later));
}

#[test]
fn two_sessions_written_in_the_same_moment_are_still_ordered() {
    let first = LatestCandidate {
        session_id: session("s-1"),
        updated_at: UnixMillis::new(1),
    };
    let second = LatestCandidate {
        session_id: session("s-2"),
        updated_at: UnixMillis::new(1),
    };
    assert!(latest_candidate_newer(&second, &first));
    assert!(!latest_candidate_newer(&first, &second));
    assert!(!latest_candidate_newer(&first, &first.clone()));
}

#[test]
fn every_project_has_one_pointer_file_and_always_the_same_one() {
    let name = latest_pointer_filename(&root());
    assert_eq!(name.len(), 69);
    assert!(name.ends_with(".json"));
    assert!(name[..64].bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(name, latest_pointer_filename(&root()));
    assert_ne!(
        name,
        latest_pointer_filename(&WorkspaceRoot::new("/work/other").expect("a root"))
    );
}

#[test]
fn a_project_whose_path_has_separators_still_names_one_file() {
    let nested = WorkspaceRoot::new("/work/project/deeper/still").expect("a root");
    let name = latest_pointer_filename(&nested);
    assert!(!name.contains('/'));
    assert!(!name.contains(".."));
}

fn leaf(name: &str) -> trogonai_harness_host::private_state::LeafName {
    trogonai_harness_host::private_state::LeafName::new(name).expect("a test name is a leaf name")
}
