use futures_executor::block_on;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

fn completer(files: MemoryFileSystem) -> PathCompleter {
    PathCompleter::new(Arc::new(files) as Arc<dyn FileSystem>)
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("static root")
}

fn workspace() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory("/w")
        .with_directory("/w/src/empty")
        .with_directory("/w/src/nested/deeper")
        .with_file("/w/src/zeta.txt", "")
        .with_file("/w/src/Alpha.txt", "")
        .with_file("/w/src/beta.txt", "")
        .with_file("/w/src/.hidden.txt", "")
        .with_file("/w/src/space \" file.txt", "")
}

fn paths(found: &[PathCompletion]) -> Vec<&str> {
    found.iter().map(|entry| entry.path.as_str()).collect()
}

fn completing(files: MemoryFileSystem, query: &str, limit: usize) -> Vec<PathCompletion> {
    block_on(completer(files).complete(&root(), query, limit)).expect("a listing")
}

#[test]
fn a_query_is_a_path_query_the_moment_it_holds_a_separator() {
    assert_eq!(query_mode("main"), QueryMode::WorkspaceIndex);
    assert_eq!(query_mode("~"), QueryMode::WorkspaceIndex);
    assert_eq!(query_mode("~/Dow"), QueryMode::ExplicitPath);
    assert_eq!(query_mode("/tmp/fi"), QueryMode::ExplicitPath);
    assert_eq!(query_mode("./src/"), QueryMode::ExplicitPath);
    assert_eq!(query_mode("../shared/"), QueryMode::ExplicitPath);
}

#[test]
fn a_query_splits_at_its_last_separator_and_not_its_first() {
    let parsed = ExplicitQuery::of("../shared/na").expect("a path query");

    assert_eq!(parsed.parent, "../shared");
    assert_eq!(parsed.display_prefix, "../shared/");
    assert_eq!(parsed.basename_query, "na");
}

#[test]
fn a_query_with_nothing_to_split_on_belongs_to_the_index_and_not_here() {
    assert_eq!(ExplicitQuery::of("main"), None);
    assert!(completing(workspace(), "main", 8).is_empty());
}

#[test]
fn the_entries_offered_are_the_ones_that_sort_first_and_not_the_ones_listed_first() {
    let found = completing(workspace(), "./src/", 3);

    assert_eq!(
        paths(&found),
        ["./src/.hidden.txt", "./src/Alpha.txt", "./src/beta.txt"]
    );
}

#[test]
fn a_directory_is_listed_one_level_deep_because_that_is_what_was_asked_for() {
    let found = completing(workspace(), "./src/n", 8);

    assert_eq!(paths(&found), ["./src/nested", "./src/.hidden.txt"]);
    assert_eq!(found[0].kind, CandidateKind::Directory);
}

#[test]
fn what_was_typed_matches_regardless_of_how_it_was_capitalized() {
    let found = completing(workspace(), "src/al", 8);

    assert_eq!(paths(&found), ["src/Alpha.txt", "src/space \" file.txt"]);
    assert_eq!(found[0].kind, CandidateKind::File);
    assert_eq!(
        found[0].matched_spans,
        [MatchSpan {
            byte_start: 4,
            byte_end: 6
        }]
    );
}

#[test]
fn a_query_that_typed_no_name_yet_underlines_nothing() {
    let found = completing(workspace(), "./src/", 8);

    assert!(found.iter().all(|entry| entry.matched_spans.is_empty()));
}

#[test]
fn a_name_that_could_not_be_typed_back_into_the_line_is_not_offered() {
    let found = completing(workspace(), "src/space", 8);

    assert_eq!(paths(&found), ["src/space \" file.txt"]);
}

#[test]
fn a_name_carrying_an_escape_sequence_is_not_offered() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/unsafe-\u{1b}.txt", "")
        .with_file("/w/safe.txt", "");

    assert_eq!(paths(&completing(files, "./", 8)), ["./safe.txt"]);
}

#[test]
fn a_link_is_offered_as_whatever_it_points_at() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_directory("/w/target-dir")
        .with_file("/w/target.txt", "")
        .with_link("/w/linked-dir", "/w/target-dir")
        .with_link("/w/linked-file", "/w/target.txt");

    let found = completing(files, "./linked", 8);

    assert_eq!(paths(&found), ["./linked-dir", "./linked-file"]);
    assert_eq!(found[0].kind, CandidateKind::Directory);
    assert_eq!(found[1].kind, CandidateKind::File);
}

#[test]
fn a_parent_outside_the_workspace_is_listed_and_named_the_way_it_was_asked_for() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_directory("/outside/empty")
        .with_file("/outside/external.txt", "");

    let found = completing(files, "../outside/", 8);

    assert_eq!(paths(&found), ["../outside/empty", "../outside/external.txt"]);
    assert_eq!(found[0].kind, CandidateKind::Directory);
}

#[test]
fn an_absolute_query_is_answered_with_absolute_paths() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_directory("/outside")
        .with_file("/outside/external.txt", "");

    let found = completing(files, "/outside/ex", 8);

    assert_eq!(paths(&found), ["/outside/external.txt"]);
}

#[test]
fn a_query_that_is_only_a_separator_lists_the_root_rather_than_the_workspace() {
    let files = MemoryFileSystem::new().with_directory("/w").with_file("/top.txt", "");

    assert_eq!(paths(&completing(files, "/", 8)), ["/top.txt", "/w"]);
}

#[test]
fn a_parent_that_is_not_there_is_a_refusal_and_not_an_empty_listing() {
    let answered = block_on(completer(workspace()).complete(&root(), "/definitely/missing/trogonai-path/", 4));

    assert_eq!(answered, Err(PathUnavailableError));
}

#[test]
fn asking_for_no_answers_asks_the_host_nothing_at_all() {
    let answered = block_on(completer(workspace()).complete(&root(), "/missing/", 0));

    assert_eq!(answered, Ok(Vec::new()));
}

#[test]
fn a_cancelled_completion_stops_before_it_finishes() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let answered = block_on(completer(workspace()).complete_cancellable(&root(), "./src/", 8, &cancel));

    assert_eq!(answered, Err(CompletionError::Cancelled));
}

#[test]
fn a_candidate_is_still_what_it_was_offered_as_only_while_it_is() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_directory("/w/folder")
        .with_file("/w/file.txt", "");
    let completer = completer(files);

    assert!(block_on(completer.is_current_kind(
        &root(),
        "./folder",
        CandidateKind::Directory
    )));
    assert!(!block_on(completer.is_current_kind(
        &root(),
        "./folder",
        CandidateKind::File
    )));
    assert!(block_on(completer.is_current_kind(
        &root(),
        "./file.txt",
        CandidateKind::File
    )));
    assert!(!block_on(completer.is_current_kind(
        &root(),
        "./missing",
        CandidateKind::File
    )));
}
