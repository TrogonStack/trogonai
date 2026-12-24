#![allow(clippy::expect_used, clippy::panic)]
//! What a keyword search ranks, and what it admits it did not look at.
//!
//! The tool answers with a list the model reads before deciding what to open,
//! so the two things worth pinning are the ordering and the closing notes. A
//! list that silently stopped early is worse than a short list: the model reads
//! it as the whole answer and stops looking.

use futures_executor::block_on;
use trogonai_harness_contracts::{PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolRisk};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tools::SemanticSearchTool;
use trogonai_harness_types::{SessionId, ToolCallId};

fn context(files: MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn searching(files: MemoryFileSystem, arguments: serde_json::Value) -> Result<String, ToolError> {
    block_on(SemanticSearchTool::new().call(arguments, &context(files))).map(|outcome| outcome.content)
}

fn body(files: MemoryFileSystem, arguments: serde_json::Value) -> String {
    match searching(files, arguments) {
        Ok(body) => body,
        Err(error) => panic!("expected an answer, got {error:?}"),
    }
}

fn sentence(answered: Result<String, ToolError>) -> String {
    match answered {
        Err(ToolError::InvalidArguments(reason) | ToolError::Failed(reason) | ToolError::Denied(reason)) => reason,
        Err(other) => panic!("expected a refusal with a sentence, got {other:?}"),
        Ok(body) => panic!("expected a refusal, got {body}"),
    }
}

#[test]
fn a_query_of_nothing_but_carrier_words_is_not_a_search() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/notes.txt", "the and it\n");

    let answered = body(files, serde_json::json!({ "query": "the and it" }));

    assert_eq!(answered, "[search] empty query\n");
}

#[test]
fn a_match_is_reported_by_the_path_the_line_number_and_the_line() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/docs/guide.txt", "nothing here\nalpha topic line\n");

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert_eq!(
        answered,
        "[search] 1 results for: alpha\ndocs/guide.txt:2: alpha topic line\n"
    );
}

#[test]
fn a_file_whose_name_says_alpha_outranks_one_that_only_mentions_it() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/beta.txt", "alpha\n")
        .with_file("/w/alpha-name.txt", "alpha\n");

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert_eq!(
        answered,
        "[search] 2 results for: alpha\nalpha-name.txt:1: alpha\nbeta.txt:1: alpha\n"
    );
}

#[test]
fn a_line_that_answers_more_of_the_query_is_the_line_shown_for_the_file() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/notes.txt", "alpha alone\nalpha and beta together\nbeta alone\n");

    let answered = body(files, serde_json::json!({ "query": "alpha, beta" }));

    assert_eq!(
        answered,
        "[search] 1 results for: alpha, beta\nnotes.txt:2: alpha and beta together\n"
    );
}

#[test]
fn a_query_nothing_answers_says_so_rather_than_listing_the_workspace() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/readme.txt", "nothing useful here\n");

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert_eq!(answered, "[search] no results for: alpha\n");
}

#[test]
fn a_search_root_that_is_one_file_searches_that_file_and_names_it_whole() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/src/one.txt", "alpha here\n")
        .with_file("/w/src/two.txt", "alpha there\n");

    let answered = body(files, serde_json::json!({ "query": "alpha", "path": "src/one.txt" }));

    assert_eq!(answered, "[search] 1 results for: alpha\nsrc/one.txt:1: alpha here\n");
}

#[test]
fn a_search_root_below_the_workspace_still_names_paths_from_the_workspace() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/src/deep/one.txt", "alpha here\n")
        .with_file("/w/other.txt", "alpha elsewhere\n");

    let answered = body(files, serde_json::json!({ "query": "alpha", "path": "src" }));

    assert_eq!(
        answered,
        "[search] 1 results for: alpha\nsrc/deep/one.txt:1: alpha here\n"
    );
}

#[test]
fn a_directory_the_walk_never_descends_into_is_not_searched() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/kept.txt", "alpha kept\n")
        .with_file("/w/node_modules/dep/index.js", "alpha vendored\n");

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert_eq!(answered, "[search] 1 results for: alpha\nkept.txt:1: alpha kept\n");
}

#[test]
fn a_dot_directory_is_searched_because_a_project_keeps_its_own_work_there() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/.github/workflows/ci.yml", "alpha step\n");

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert_eq!(
        answered,
        "[search] 1 results for: alpha\n.github/workflows/ci.yml:1: alpha step\n"
    );
}

#[test]
fn a_file_too_large_to_read_whole_is_left_out_rather_than_ranked_on_its_opening() {
    let long = format!("alpha\n{}", "x".repeat(100 * 1024));
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/huge.txt", long)
        .with_file("/w/small.txt", "alpha\n");

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert_eq!(
        answered,
        "... results may be incomplete; 1 file(s) exceeded the 102400-byte search limit\n[search] 1 results for: alpha\nsmall.txt:1: alpha\n"
    );
}

#[test]
fn a_file_that_is_not_text_is_left_out_however_well_its_bytes_would_score() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_bytes("/w/binary.bin", b"alpha\0alpha\n".to_vec())
        .with_file("/w/plain.txt", "alpha\n");

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert_eq!(answered, "[search] 1 results for: alpha\nplain.txt:1: alpha\n");
}

#[test]
fn a_link_out_of_the_workspace_is_not_read_and_a_link_inside_it_is() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/target/internal.txt", "alpha internal\n")
        .with_file("/outside/external.txt", "alpha external\n")
        .with_directory("/w/links")
        .with_link("/w/links/internal.txt", "/w/target/internal.txt")
        .with_link("/w/links/external.txt", "/outside/external.txt");

    let answered = body(files, serde_json::json!({ "query": "alpha", "path": "links" }));

    assert_eq!(
        answered,
        "[search] 1 results for: alpha\nlinks/internal.txt:1: alpha internal\n"
    );
}

#[test]
fn a_line_longer_than_the_read_ceiling_is_clipped_where_the_ceiling_falls() {
    let line = format!("alpha {}", "b".repeat(4000));
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/wide.txt", format!("{line}\n"));

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    let shown = answered
        .lines()
        .nth(1)
        .expect("a result line")
        .strip_prefix("wide.txt:1: ")
        .expect("the path and line number");
    assert_eq!(shown.len(), 2000);
    assert!(line.starts_with(shown));
}

#[test]
fn a_query_longer_than_the_keyword_ceiling_is_searched_by_its_opening() {
    let query = "one two three four five six seven eight nine tenn \
                 elev twel thir four teen sixt sevn";
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/last.txt", "sevn\n");

    let answered = body(files, serde_json::json!({ "query": query }));

    assert_eq!(answered, format!("[search] no results for: {query}\n"));
}

#[test]
fn more_matches_than_the_list_shows_are_counted_rather_than_dropped_in_silence() {
    let mut files = MemoryFileSystem::new().with_directory("/w");
    for index in 0..101 {
        files = files.with_file(format!("/w/file-{index:04}.txt"), "alpha\n");
    }

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert!(answered.starts_with("[search] 100 results for: alpha\n"));
    assert!(answered.ends_with("... and 1 more\n"));
}

#[test]
fn a_search_that_stopped_scoring_early_says_the_ranking_is_not_the_whole_ranking() {
    let mut files = MemoryFileSystem::new().with_directory("/w");
    for index in 0..201 {
        files = files.with_file(format!("/w/file-{index:04}.txt"), "alpha\n");
    }

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert!(answered.starts_with("[search] 100 results for: alpha\n"));
    assert!(answered.ends_with(
        "... and 100 more\n... results may be incomplete; result cap reached before all matching files were scored\n"
    ));
}

#[test]
fn a_walk_that_stopped_early_says_so_even_when_everything_it_saw_matched() {
    let mut files = MemoryFileSystem::new().with_directory("/w");
    for index in 0..2001 {
        files = files.with_file(format!("/w/file-{index:04}.txt"), "beta\n");
    }
    files = files.with_file("/w/zzz-alpha.txt", "alpha\n");

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert_eq!(
        answered,
        "... candidate list may be incomplete; candidate cap 2000 reached before all files were discovered\n[search] no results for: alpha\n"
    );
}

#[test]
fn a_search_root_sent_as_a_number_is_refused_rather_than_read_past() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/notes.txt", "alpha\n");

    let answered = searching(files, serde_json::json!({ "query": "alpha", "path": 7 }));

    assert_eq!(sentence(answered), "semantic_search field \"path\" must be a string");
}

#[test]
fn a_call_with_no_query_is_told_which_field_it_left_out() {
    let files = MemoryFileSystem::new().with_directory("/w");

    let answered = searching(files, serde_json::json!({ "path": "." }));

    assert_eq!(sentence(answered), "semantic_search requires string field \"query\"");
}

#[test]
fn a_search_root_that_is_not_there_is_refused_in_the_contract_wording() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/notes.txt", "alpha\n");

    let answered = searching(files, serde_json::json!({ "query": "alpha", "path": "missing" }));

    assert_eq!(sentence(answered), "semantic_search failed: FileNotFound");
}

#[test]
fn a_call_cancelled_before_the_walk_starts_is_refused_rather_than_walked() {
    // `search_directory` used to build its own `CancelToken::new()` for the
    // walk instead of reading `context.cancel`, so a caller's cancellation
    // could never reach it. Proves the fix changes the outcome, not merely
    // that `context.cancel` is reachable: the same file is found when the
    // token is left uncancelled (the sibling assertion below).
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/notes.txt", "alpha\n");
    let context = context(files);
    context.cancel.cancel();

    let answered = block_on(SemanticSearchTool::new().call(serde_json::json!({ "query": "alpha" }), &context))
        .map(|outcome| outcome.content);

    assert!(
        matches!(answered, Err(ToolError::Cancelled)),
        "cancellation must return no search results: {answered:?}"
    );
}

#[test]
fn an_uncancelled_call_with_the_same_files_still_finds_the_match() {
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/notes.txt", "alpha\n");

    let answered = body(files, serde_json::json!({ "query": "alpha" }));

    assert!(answered.contains("notes.txt"));
}

#[test]
fn searching_changes_nothing_and_scopes_to_the_root_it_was_given() {
    let spec = SemanticSearchTool::new();

    assert_eq!(spec.spec().risk, ToolRisk::ReadOnly);
    assert_eq!(spec.spec().permission_target, PermissionTarget::PathOptionalExisting);
}
