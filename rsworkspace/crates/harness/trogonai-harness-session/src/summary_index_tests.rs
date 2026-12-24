use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

const INDEX: &str = concat!(
    r#"{"schema_version":3,"sessions":["#,
    r#"{"id":"newer","created_at_ms":1,"updated_at_ms":20,"workspace_root":"/tmp/ws","conversation_language":"en","history_len":1},"#,
    r#"{"id":"older","created_at_ms":1,"updated_at_ms":10,"workspace_root":"/tmp/other","conversation_language":"en","history_len":1}]}"#
);

fn sessions_dir() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::new();
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn holding(text: &str) -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let (dir, store) = sessions_dir();
    dir.put_file(INDEX_FILE, text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    (dir, store)
}

fn session_id(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a valid identifier")
}

fn workspace(raw: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(raw).expect("an absolute root")
}

const CACHE: &str = concat!(
    r#"{"schema_version":1,"count":3,"latest_id":"01","latest_by_workspace":["#,
    r#"{"workspace_root":"/one","id":"01"},"#,
    r#"{"workspace_root":"/two","id":"02"}]}"#
);

fn cached(text: &str) -> MemoryFileSystem {
    MemoryFileSystem::new().with_file("/sessions/summary.json", text)
}

#[test]
fn the_cache_says_how_many_sessions_there_are_without_reading_the_index() {
    let summary = parse_state_summary(CACHE).expect("a cache trogonai wrote");

    assert_eq!(summary.count, 3);
    assert_eq!(summary.latest_id, Some(session_id("01")));
}

#[test]
fn a_cache_that_names_no_latest_session_is_still_a_cache() {
    let summary = parse_state_summary(r#"{"schema_version":1,"count":0,"latest_id":null}"#)
        .expect("an empty store still has a cache");

    assert_eq!(summary.count, 0);
    assert_eq!(summary.latest_id, None);
}

#[test]
fn a_cache_written_to_another_schema_is_not_read() {
    for refused in [
        r#"{"schema_version":2,"count":1,"latest_id":"01"}"#,
        r#"{"count":1,"latest_id":"01"}"#,
        r#"{"schema_version":1,"latest_id":"01"}"#,
        r#"{"schema_version":1,"count":1,"latest_id":"not an identifier"}"#,
        r#"["schema_version",1]"#,
        "{",
    ] {
        assert_eq!(
            parse_state_summary(refused).expect_err("not a cache trogonai wrote"),
            InvalidSessionIndexError,
            "{refused}"
        );
    }
}

#[test]
fn the_cache_says_which_session_a_project_was_last_working_in() {
    assert_eq!(
        parse_latest_workspace_session_id(CACHE, &workspace("/two")).expect("a cache trogonai wrote"),
        Some(session_id("02"))
    );
    assert_eq!(
        parse_latest_workspace_session_id(CACHE, &workspace("/three")).expect("a cache trogonai wrote"),
        None
    );
}

#[test]
fn a_project_named_twice_is_answered_by_the_first_entry() {
    let text = concat!(
        r#"{"schema_version":1,"count":2,"latest_by_workspace":["#,
        r#"{"workspace_root":"/one","id":"01"},"#,
        r#"{"workspace_root":"/one","id":"09"}]}"#
    );

    assert_eq!(
        parse_latest_workspace_session_id(text, &workspace("/one")).expect("a cache trogonai wrote"),
        Some(session_id("01"))
    );
}

#[test]
fn an_entry_trogonai_could_not_have_written_refuses_the_whole_cache() {
    let text = concat!(
        r#"{"schema_version":1,"count":2,"latest_by_workspace":["#,
        r#"{"workspace_root":"/one","id":"01"},"#,
        r#"{"workspace_root":7,"id":"09"}]}"#
    );

    assert_eq!(
        parse_latest_workspace_session_id(text, &workspace("/one"))
            .expect_err("a cache holding a number where a path goes"),
        InvalidSessionIndexError
    );
}

#[test]
fn a_matched_entry_with_no_session_in_it_is_refused() {
    let text = concat!(
        r#"{"schema_version":1,"count":1,"latest_by_workspace":["#,
        r#"{"workspace_root":"/one"}]}"#
    );

    assert_eq!(
        parse_latest_workspace_session_id(text, &workspace("/one"))
            .expect_err("an entry naming a project and nothing else"),
        InvalidSessionIndexError
    );
}

#[test]
fn a_cache_that_lists_no_projects_answers_for_none_of_them() {
    assert_eq!(
        parse_latest_workspace_session_id(r#"{"schema_version":1,"count":0,"latest_id":null}"#, &workspace("/one"))
            .expect("a cache trogonai wrote"),
        None
    );
}

#[test]
fn the_cache_is_read_from_beside_the_index() {
    let files = cached(CACHE);
    let path = Path::new("/sessions/summary.json");

    let summary = block_on(read_state_summary(&files, path)).expect("a cache trogonai wrote");
    assert_eq!(summary.count, 3);

    let latest =
        block_on(read_latest_workspace_session_id(&files, path, &workspace("/two"))).expect("a cache trogonai wrote");
    assert_eq!(latest, Some(session_id("02")));
}

#[test]
fn a_store_with_no_cache_yet_is_told_apart_from_one_with_a_broken_cache() {
    let files = cached(CACHE);

    assert!(matches!(
        block_on(read_state_summary(&files, Path::new("/sessions/none.json"))),
        Err(CacheError::Missing)
    ));
    assert!(matches!(
        block_on(read_state_summary(
            &MemoryFileSystem::new().with_file("/sessions/summary.json", "{"),
            Path::new("/sessions/summary.json")
        )),
        Err(CacheError::Invalid(_))
    ));
}

#[test]
fn something_far_larger_than_a_cache_is_refused_rather_than_parsed() {
    let oversized = "x".repeat(MAX_CACHE_BYTES + 1);
    let files = cached(&oversized);

    assert!(matches!(
        block_on(read_state_summary(&files, Path::new("/sessions/summary.json"))),
        Err(CacheError::TooLarge)
    ));
}

#[test]
fn a_project_keeps_the_later_of_the_two_sessions_it_is_told_about() {
    let mut latest = Vec::new();
    record_workspace_latest(&mut latest, &workspace("/one"), &session_id("05"));
    record_workspace_latest(&mut latest, &workspace("/two"), &session_id("01"));
    record_workspace_latest(&mut latest, &workspace("/one"), &session_id("02"));
    record_workspace_latest(&mut latest, &workspace("/one"), &session_id("09"));

    assert_eq!(
        latest,
        vec![
            WorkspaceLatest {
                workspace_root: workspace("/one"),
                session_id: session_id("09"),
            },
            WorkspaceLatest {
                workspace_root: workspace("/two"),
                session_id: session_id("01"),
            },
        ]
    );
}

fn page_of(count: usize) -> NonZeroUsize {
    NonZeroUsize::new(count).expect("a page holds at least one session")
}

fn summary(id: &str, updated_at_ms: i64) -> SessionSummary {
    SessionSummary::new(session_id(id), UnixMillis::new(1), UnixMillis::new(updated_at_ms), 1)
}

fn titled(id: &str, updated_at_ms: i64, title: &str) -> SessionSummary {
    let mut item = summary(id, updated_at_ms);
    item.display_metadata_present = true;
    item.title = Some(title.to_owned());
    item.preview = Some(title.to_owned());
    item
}

const WORKSPACE_INDEX: &str = r#"{"schema_version":3,"sessions":[{"id":"older","created_at_ms":1,"updated_at_ms":10,"workspace_root":"/tmp/ws","origin_workspace_root":null,"conversation_language":"en","history_len":1,"display_metadata_present":true,"title":"Older","preview":"Older"},{"id":"other-workspace","created_at_ms":1,"updated_at_ms":100,"workspace_root":"/tmp/other","origin_workspace_root":null,"conversation_language":"ja","history_len":1,"display_metadata_present":true,"title":"Other","preview":"Other"},{"id":"empty","created_at_ms":1,"updated_at_ms":90,"workspace_root":"/tmp/ws","origin_workspace_root":null,"conversation_language":"en","history_len":0,"display_metadata_present":true,"title":"Untitled session","preview":null},{"id":"newest","created_at_ms":1,"updated_at_ms":40,"workspace_root":"/tmp/ws","origin_workspace_root":null,"conversation_language":"fr","history_len":2,"display_metadata_present":true,"title":"Newest 🚀","preview":"مرحبا"},{"id":"active","created_at_ms":1,"updated_at_ms":80,"workspace_root":"/tmp/ws","origin_workspace_root":null,"conversation_language":"en","history_len":1,"display_metadata_present":true,"title":"Active","preview":"Active"},{"id":"middle-b","created_at_ms":1,"updated_at_ms":30,"workspace_root":"/tmp/ws","origin_workspace_root":null,"conversation_language":"en","history_len":1,"display_metadata_present":true,"title":"Middle B","preview":"Middle B"},{"id":"middle-a","created_at_ms":1,"updated_at_ms":30,"workspace_root":"/tmp/ws","origin_workspace_root":null,"conversation_language":"en","history_len":1,"display_metadata_present":true,"title":"Middle A","preview":"Middle A"}]}"#;

#[test]
fn a_listing_shows_the_most_recently_written_session_first() {
    let mut summaries: Vec<SessionSummary> = (0..500)
        .map(|index| summary(&format!("session-{index:03}"), if index % 2 == 0 { 200 } else { 100 }))
        .collect();

    sort_newest_first(&mut summaries);

    for pair in summaries.windows(2) {
        assert!(pair[0].updated_at_ms >= pair[1].updated_at_ms);
    }
    assert_eq!(summaries[0].id.as_str(), "session-498");
    assert_eq!(summaries[249].id.as_str(), "session-000");
    assert_eq!(summaries[250].id.as_str(), "session-499");
}

#[test]
fn a_row_naming_a_session_that_could_not_be_a_directory_is_refused() {
    assert_eq!(
        SessionIndex::parse(
            r#"{"schema_version":3,"sessions":[{"id":"../outside","workspace_root":"/tmp/ws","created_at_ms":1,"updated_at_ms":2,"conversation_language":"en","history_len":0}]}"#
        ),
        Err(InvalidSessionIndexError)
    );
}

#[test]
fn an_index_written_before_resumability_was_recorded_is_rebuilt_rather_than_read() {
    assert_eq!(
        SessionIndex::parse(r#"{"schema_version":2,"sessions":[]}"#),
        Err(InvalidSessionIndexError)
    );
}

#[test]
fn a_row_written_before_titles_existed_reads_as_a_session_nobody_named() {
    let index = SessionIndex::parse(
            r#"{"schema_version":3,"sessions":[{"id":"old-session","workspace_root":"/tmp/ws","created_at_ms":1,"updated_at_ms":2,"conversation_language":"en","history_len":1}]}"#,
        )
        .expect("an index trogonai can read");

    let [only] = index.summaries() else {
        panic!("one row was written")
    };
    assert!(!only.display_metadata_present);
    assert_eq!(only.title, None);
    assert_eq!(only.preview, None);
    assert_eq!(only.origin_workspace_root, None);
}

#[test]
fn a_row_that_says_nothing_about_a_column_is_not_the_same_as_one_that_says_nothing_is_there() {
    assert_eq!(
        SessionIndex::parse(
            r#"{"schema_version":3,"sessions":[{"id":"old-session","created_at_ms":1,"updated_at_ms":2,"conversation_language":"en","history_len":1,"display_metadata_present":null}]}"#
        ),
        Err(InvalidSessionIndexError)
    );
}

#[test]
fn only_the_sessions_filed_under_this_project_are_kept() {
    let index = SessionIndex::parse(
            r#"{"schema_version":3,"sessions":[{"id":"current","created_at_ms":1,"updated_at_ms":2,"workspace_root":"/tmp/ws","origin_workspace_root":null,"conversation_language":"en","history_len":0,"title":"brace } inside string"},{"id":"other","created_at_ms":1,"updated_at_ms":3,"workspace_root":"/tmp/other","origin_workspace_root":null,"conversation_language":"en","history_len":0,"title":"\"workspace_root\":\"/tmp/ws\""}]}"#,
        )
        .expect("an index trogonai can read")
        .for_workspace(&workspace("/tmp/ws"));

    let [only] = index.summaries() else {
        panic!("one row belongs to this project")
    };
    assert_eq!(only.id.as_str(), "current");
}

#[test]
fn a_project_named_with_a_trailing_slash_is_the_project_it_names() {
    let index = SessionIndex::parse(
            r#"{"schema_version":3,"sessions":[{"id":"current","created_at_ms":1,"updated_at_ms":2,"workspace_root":"/tmp/ws/","conversation_language":"en","history_len":0}]}"#,
        )
        .expect("an index trogonai can read")
        .for_workspace(&workspace("/tmp/ws"));

    assert_eq!(index.summaries().len(), 1);
}

#[test]
fn a_row_holding_a_title_reads_back_and_writes_out_again_unchanged() {
    let text = r#"{"schema_version":3,"sessions":[{"id":"new-session","created_at_ms":1,"updated_at_ms":2,"workspace_root":"/tmp/ws","origin_workspace_root":"/tmp/origin","conversation_language":"en","history_len":2,"has_checkpoint":false,"has_managed_children":false,"display_metadata_present":true,"title":"First prompt title","preview":"First prompt title\nsecond line"}]}"#;

    let index = SessionIndex::parse(text).expect("an index trogonai can read");

    let [only] = index.summaries() else {
        panic!("one row was written")
    };
    assert!(only.display_metadata_present);
    assert_eq!(only.title.as_deref(), Some("First prompt title"));
    assert_eq!(only.preview.as_deref(), Some("First prompt title\nsecond line"));
    assert_eq!(
        only.origin_workspace_root.as_ref().map(WorkspaceRoot::as_str),
        Some("/tmp/origin")
    );
    assert_eq!(index.encode(), text);
}

#[test]
fn an_index_reads_back_saying_what_it_was_written_saying() {
    let mut written = titled("round-trip", 7, "Round trip");
    written.workspace_root = Some(workspace("/tmp/ws"));
    written.origin_workspace_root = Some(workspace("/tmp/origin"));
    written.has_managed_children = true;
    let index = SessionIndex::new(vec![written, summary("bare", 3)]);

    let read_back = SessionIndex::parse(&index.encode()).expect("what trogonai wrote, trogonai reads");

    assert_eq!(read_back, index);
}

#[test]
fn a_resumable_page_offers_a_turnless_session_somebody_named() {
    let mut named = titled("named", 20, "Plans");
    named.history_len = 0;
    let mut unnamed = summary("unnamed", 30);
    unnamed.history_len = 0;
    let options = PageOptions::new(page_of(10)).only_resumable();

    let page = resumable_page(&[unnamed, named], &options);

    let [offered] = page.summaries.as_slice() else {
        panic!("only the named session is offered")
    };
    assert_eq!(offered.id.as_str(), "named");
}

#[test]
fn a_search_page_reaches_past_the_first_page_and_has_more_only_while_matches_follow() {
    let summaries = [
        titled("new", 40, "alpha"),
        titled("mid", 30, "alpha"),
        titled("old", 20, "beta"),
        titled("oldest", 10, "needle"),
    ];

    let first = resumable_page(&summaries, &PageOptions::new(page_of(1)).matching("needle"));
    let [found] = first.summaries.as_slice() else {
        panic!("the oldest session is found before its page loads")
    };
    assert_eq!(found.id.as_str(), "oldest");
    assert!(!first.has_more);

    let alphas = resumable_page(&summaries, &PageOptions::new(page_of(1)).matching("alpha"));
    assert_eq!(alphas.summaries.len(), 1);
    assert!(alphas.has_more);

    let none = resumable_page(&summaries, &PageOptions::new(page_of(1)).matching("nothing"));
    assert!(none.summaries.is_empty());
    assert!(!none.has_more);
}

#[test]
fn a_page_holds_the_newest_sessions_and_says_there_are_more() {
    let index = SessionIndex::parse(WORKSPACE_INDEX).expect("an index trogonai can read");
    let options = PageOptions::new(page_of(2))
        .in_workspace(workspace("/tmp/ws"))
        .excluding(session_id("active"))
        .only_resumable();

    let first = resumable_page(index.summaries(), &options);

    assert!(first.has_more);
    let [newest, middle_b] = first.summaries.as_slice() else {
        panic!("a page of two")
    };
    assert_eq!(newest.id.as_str(), "newest");
    assert_eq!(middle_b.id.as_str(), "middle-b");
    assert_eq!(newest.title.as_deref(), Some("Newest 🚀"));
    assert_eq!(newest.preview.as_deref(), Some("مرحبا"));

    let second = resumable_page(
        index.summaries(),
        &options.clone().after(ResumableSessionContinuation {
            updated_at_ms: middle_b.updated_at_ms,
            id: middle_b.id.clone(),
        }),
    );

    assert!(!second.has_more);
    let [middle_a, older] = second.summaries.as_slice() else {
        panic!("a page of two")
    };
    assert_eq!(middle_a.id.as_str(), "middle-a");
    assert_eq!(older.id.as_str(), "older");
}

#[test]
fn a_listing_shows_the_sessions_a_resume_list_leaves_out() {
    let index = SessionIndex::parse(WORKSPACE_INDEX).expect("an index trogonai can read");
    let options = PageOptions::new(page_of(10)).in_workspace(workspace("/tmp/ws"));

    let page = session_list_page(index.summaries(), &options);

    let shown: Vec<&str> = page.summaries.iter().map(|summary| summary.id.as_str()).collect();
    assert_eq!(shown, ["empty", "active", "newest", "middle-b", "middle-a", "older"]);
    assert!(!page.has_more);
    assert_eq!(page.skipped_invalid, 0);
}

#[test]
fn a_session_nothing_was_said_in_can_still_be_resumed_when_it_owns_children() {
    let mut ordinary = summary("ordinary-empty", 3);
    ordinary.workspace_root = Some(workspace("/tmp/ws"));
    ordinary.history_len = 0;
    let mut parent = summary("managed-parent", 2);
    parent.workspace_root = Some(workspace("/tmp/ws"));
    parent.history_len = 0;
    parent.has_managed_children = true;
    let index = SessionIndex::new(vec![ordinary, parent]);
    let options = PageOptions::new(page_of(10))
        .in_workspace(workspace("/tmp/ws"))
        .only_resumable();

    let page = resumable_page(index.summaries(), &options);

    let [only] = page.summaries.as_slice() else {
        panic!("one session is worth resuming")
    };
    assert_eq!(only.id.as_str(), "managed-parent");
    assert!(index.encode().contains(r#""has_managed_children":true"#));
}

#[test]
fn checkpoint_only_summaries_are_resumable_without_changing_turn_counts() {
    let mut checkpoint = summary("checkpoint", 2);
    checkpoint.workspace_root = Some(workspace("/tmp/ws"));
    checkpoint.history_len = 0;
    checkpoint.has_checkpoint = true;
    let mut empty = summary("empty", 1);
    empty.workspace_root = Some(workspace("/tmp/ws"));
    empty.history_len = 0;
    let index = SessionIndex::new(vec![checkpoint, empty]);
    let options = PageOptions::new(page_of(10))
        .in_workspace(workspace("/tmp/ws"))
        .only_resumable();

    let page = resumable_page(index.summaries(), &options);

    let [only] = page.summaries.as_slice() else {
        panic!("only the checkpointed session is worth resuming")
    };
    assert_eq!(only.id.as_str(), "checkpoint");
    assert!(only.has_checkpoint);
    assert_eq!(only.history_len, 0);
}

#[test]
fn a_title_already_written_down_is_kept_over_one_derived_again() {
    let index = SessionIndex::new(vec![titled("frozen-session", 2, "Frozen")]);
    let mut replacement = titled("frozen-session", 9, "Rederived");
    replacement.preview = None;

    index.preserve_display_metadata(&mut replacement);

    assert_eq!(replacement.title.as_deref(), Some("Frozen"));
    assert_eq!(replacement.preview.as_deref(), Some("Frozen"));
    assert!(replacement.display_metadata_present);
    assert_eq!(replacement.updated_at_ms, UnixMillis::new(9));
}

#[test]
fn a_written_down_row_that_names_the_session_nothing_leaves_the_fresh_title_alone() {
    let mut indexed = titled("degenerate-session", 2, "Stale");
    indexed.title = None;
    let index = SessionIndex::new(vec![indexed]);
    let mut replacement = titled("degenerate-session", 9, "Fresh");

    index.preserve_display_metadata(&mut replacement);

    assert_eq!(replacement.title.as_deref(), Some("Fresh"));
    assert_eq!(replacement.preview.as_deref(), Some("Fresh"));
}

#[test]
fn a_session_nobody_had_named_yet_takes_the_first_title_it_is_given() {
    let index = SessionIndex::new(vec![summary("bare-session", 2)]);
    let mut replacement = titled("bare-session", 9, "First");

    index.preserve_display_metadata(&mut replacement);

    assert_eq!(replacement.title.as_deref(), Some("First"));
    assert_eq!(replacement.preview.as_deref(), Some("First"));
}

#[test]
fn a_session_written_again_moves_to_the_top_of_the_index() {
    let mut index = SessionIndex::new(vec![summary("first", 10), summary("second", 20)]);

    index.replace(titled("first", 30, "Now the newest"));

    let shown: Vec<&str> = index.summaries().iter().map(|summary| summary.id.as_str()).collect();
    assert_eq!(shown, ["first", "second"]);
    assert_eq!(index.summaries()[0].title.as_deref(), Some("Now the newest"));
}

#[test]
fn a_session_the_index_had_never_heard_of_is_added_to_it() {
    let mut index = SessionIndex::new(vec![summary("known", 10)]);

    index.replace(summary("newcomer", 5));

    assert_eq!(index.summaries().len(), 2);
    assert_eq!(index.summaries()[1].id.as_str(), "newcomer");
}

#[test]
fn the_index_is_read_back_from_the_sessions_directory() {
    let (_dir, store) = holding(INDEX);

    let index = block_on(read_index(&store)).expect("an index trogonai wrote");

    assert_eq!(index.summaries().len(), 2);
    assert_eq!(index.summaries()[0].id, session_id("newer"));
}

#[test]
fn an_index_being_rewritten_is_refused_rather_than_read() {
    let (dir, store) = holding(INDEX);
    dir.put_file(MARKER_FILE, MARKER_CONTENTS.as_bytes().to_vec(), Mode::PRIVATE_FILE);

    let refused = block_on(read_index(&store)).expect_err("a half-written listing");

    assert!(matches!(refused, IndexError::Invalid(_)));
}

#[test]
fn a_projects_candidates_are_still_answered_while_the_index_is_rewritten() {
    let (dir, store) = holding(INDEX);
    dir.put_file(MARKER_FILE, MARKER_CONTENTS.as_bytes().to_vec(), Mode::PRIVATE_FILE);

    let candidates = block_on(read_index_workspace_candidates(&store, &workspace("/tmp/ws")))
        .expect("candidates are read through a rewrite");

    assert_eq!(candidates.summaries().len(), 1);
    assert_eq!(candidates.summaries()[0].id, session_id("newer"));
}

#[test]
fn a_directory_with_no_index_yet_is_told_apart_from_one_with_a_broken_index() {
    let (_dir, store) = sessions_dir();
    let missing = block_on(read_index(&store)).expect_err("nothing has been written yet");
    assert!(matches!(missing, IndexError::Missing));

    let (_broken_dir, broken) = holding("not json");
    let invalid = block_on(read_index(&broken)).expect_err("what is there is not an index");
    assert!(matches!(invalid, IndexError::Invalid(_)));
}

#[test]
fn an_index_anybody_could_have_written_is_not_believed() {
    let (dir, store) = sessions_dir();
    dir.put_file(INDEX_FILE, INDEX.as_bytes().to_vec(), Mode::new(0o644));

    let refused = block_on(read_index(&store)).expect_err("somebody else could write this");

    assert!(matches!(refused, IndexError::Invalid(_)));
}

#[test]
fn an_index_answering_to_a_second_name_is_not_believed() {
    let (dir, store) = sessions_dir();
    dir.put_linked_file(INDEX_FILE, INDEX.as_bytes().to_vec(), Mode::PRIVATE_FILE, 2);

    let refused = block_on(read_index(&store)).expect_err("another name reaches these bytes");

    assert!(matches!(refused, IndexError::Invalid(_)));
}

#[test]
fn a_link_standing_where_the_index_should_be_is_not_believed() {
    let (dir, store) = sessions_dir();
    dir.put_symlink(INDEX_FILE);

    let refused = block_on(read_index(&store)).expect_err("a link is not trogonai's own file");

    assert!(matches!(refused, IndexError::Invalid(_)));
}

#[test]
fn what_the_index_was_written_with_is_what_is_read_back() {
    let (dir, store) = sessions_dir();
    let written = SessionIndex::parse(INDEX).expect("an index trogonai can read");

    block_on(write_index(&store, &written)).expect("the directory takes the index");

    assert_eq!(dir.mode_of(INDEX_FILE), Some(Mode::PRIVATE_FILE));
    let read_back = block_on(read_index(&store)).expect("what was just written");
    assert_eq!(read_back.summaries(), written.summaries());
}

#[test]
fn the_marker_says_a_rewrite_is_under_way_and_taking_it_away_says_it_is_finished() {
    let (dir, store) = holding(INDEX);

    block_on(write_index_marker(&store)).expect("the directory takes the marker");
    assert_eq!(dir.read(MARKER_FILE).as_deref(), Some(MARKER_CONTENTS.as_bytes()));
    assert!(block_on(read_index(&store)).is_err());

    block_on(remove_index_marker(&store)).expect("the rewrite is finished");
    assert_eq!(dir.read(MARKER_FILE), None);
    assert!(block_on(read_index(&store)).is_ok());
}

#[test]
fn taking_away_a_marker_that_is_already_gone_is_the_state_it_asks_for() {
    let (_dir, store) = sessions_dir();

    block_on(remove_index_marker(&store)).expect("there is no rewrite under way");
}

#[test]
fn a_page_of_the_index_is_read_newest_first() {
    let (_dir, store) = holding(INDEX);
    let options = PageOptions::new(NonZeroUsize::new(1).expect("one is not zero"));

    let page = block_on(read_index_page(&store, &options)).expect("an index trogonai wrote");

    assert_eq!(page.summaries.len(), 1);
    assert_eq!(page.summaries[0].id, session_id("newer"));
    assert!(page.has_more);
}

#[test]
fn something_far_larger_than_an_index_is_refused_rather_than_parsed() {
    let (dir, store) = sessions_dir();
    dir.put_file(INDEX_FILE, vec![b' '; MAX_INDEX_BYTES + 1], Mode::PRIVATE_FILE);

    let refused = block_on(read_index(&store)).expect_err("more than an index may hold");

    assert!(matches!(refused, IndexError::Invalid(_)));
}

fn migration_index(ids: &[&str]) -> String {
    let mut text = String::from(r#"{"schema_version":3,"sessions":["#);
    for (position, id) in ids.iter().enumerate() {
        if position > 0 {
            text.push(',');
        }
        text.push_str(&format!(
                r#"{{"id":"{id}","created_at_ms":1,"updated_at_ms":{},"workspace_root":"/tmp/ws","conversation_language":"en","history_len":1}}"#,
                ids.len() - position
            ));
    }
    text.push_str("]}");
    text
}

fn holding_snapshot(text: &str) -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let (dir, store) = sessions_dir();
    dir.put_file(MIGRATION_SNAPSHOT_FILE, text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    (dir, store)
}

fn walked(ids: &[&str]) -> Vec<SessionId> {
    ids.iter().map(|id| session_id(id)).collect()
}

#[test]
fn the_index_is_copied_and_the_copy_is_walked_for_the_sessions_it_names() {
    let (dir, store) = holding(INDEX);

    block_on(refresh_migration_snapshot(&store)).expect("an index a migration walks");
    let page = block_on(read_migration_candidate_page(&store, MigrationCursor::default())).expect("a snapshot to walk");

    assert_eq!(dir.read(MIGRATION_SNAPSHOT_FILE).as_deref(), Some(INDEX.as_bytes()));
    assert_eq!(page.ids, walked(&["newer", "older"]));
    assert!(!page.has_more);
}

#[test]
fn a_migration_asked_before_a_copy_was_taken_is_told_there_is_none() {
    let (_dir, store) = sessions_dir();

    let refused =
        block_on(read_migration_candidate_page(&store, MigrationCursor::default())).expect_err("no snapshot to walk");

    assert!(matches!(refused, IndexError::Missing));
}

#[test]
fn an_index_that_does_not_end_the_way_an_index_ends_is_not_copied() {
    let (dir, store) = holding(&INDEX[..INDEX.len() - 2]);

    let refused = block_on(refresh_migration_snapshot(&store)).expect_err("half of an index is not one");

    assert!(matches!(refused, IndexError::Invalid(_)));
    assert!(dir.read(MIGRATION_SNAPSHOT_FILE).is_none());
}

#[test]
fn a_listing_from_a_schema_a_migration_does_not_read_is_neither_copied_nor_walked() {
    let unread = INDEX.replace(r#""schema_version":3"#, r#""schema_version":9"#);
    let (_dir, index_store) = holding(&unread);
    let (_snapshot_dir, snapshot_store) = holding_snapshot(&unread);

    let uncopied = block_on(refresh_migration_snapshot(&index_store)).expect_err("a schema trogonai does not read");
    let unwalked = block_on(read_migration_candidate_page(
        &snapshot_store,
        MigrationCursor::default(),
    ))
    .expect_err("a schema trogonai does not read");

    assert!(matches!(uncopied, IndexError::Invalid(_)));
    assert!(matches!(unwalked, IndexError::Invalid(_)));
}

#[test]
fn a_pass_stops_at_what_it_looks_at_and_the_next_takes_up_where_it_left_off() {
    let owned: Vec<String> = (0..20).map(|number| format!("session-{number:02}")).collect();
    let ids: Vec<&str> = owned.iter().map(String::as_str).collect();
    let (_dir, store) = holding(&migration_index(&ids));
    block_on(refresh_migration_snapshot(&store)).expect("an index a migration walks");

    let first = block_on(read_migration_candidate_page(&store, MigrationCursor::default())).expect("a first pass");
    let second = block_on(read_migration_candidate_page(&store, first.cursor)).expect("a second pass");
    let third = block_on(read_migration_candidate_page(&store, second.cursor)).expect("a pass with nothing left");

    assert_eq!(first.ids, walked(&ids[..RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT]));
    assert!(first.has_more);
    assert_eq!(second.ids, walked(&ids[RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT..]));
    assert!(!second.has_more);
    assert!(third.ids.is_empty());
    assert!(!third.has_more);
}

#[test]
fn a_copy_taken_again_since_the_last_pass_is_walked_from_the_start() {
    let owned: Vec<String> = (0..20).map(|number| format!("session-{number:02}")).collect();
    let ids: Vec<&str> = owned.iter().map(String::as_str).collect();
    let (_dir, store) = holding(&migration_index(&ids));
    block_on(refresh_migration_snapshot(&store)).expect("an index a migration walks");
    let first = block_on(read_migration_candidate_page(&store, MigrationCursor::default())).expect("a first pass");

    block_on(refresh_migration_snapshot(&store)).expect("a second copy");
    let after = block_on(read_migration_candidate_page(&store, first.cursor)).expect("a pass over the second copy");

    assert_eq!(after.ids, walked(&ids[..RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT]));
    assert_ne!(after.cursor.inode, first.cursor.inode);
}

#[test]
fn something_under_a_key_spelled_id_that_is_not_an_identifier_is_stepped_over() {
    let (_dir, store) = holding_snapshot(&migration_index(&["not a name", "kept"]));

    let page = block_on(read_migration_candidate_page(&store, MigrationCursor::default())).expect("a snapshot to walk");

    assert_eq!(page.ids, walked(&["kept"]));
}
