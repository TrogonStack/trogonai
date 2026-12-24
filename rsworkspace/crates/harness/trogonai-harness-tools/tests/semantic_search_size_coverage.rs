#![allow(clippy::unwrap_used)]
//! Registered searches disclose files omitted by the scoring byte limit.

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::{AllowAll, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{DispatchOutcome, Dispatcher, OutputLimit};
use trogonai_harness_tools::builtin_tools::builtin_registry;
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

const FILE_LIMIT: usize = 100 * 1024;
const SIZE_NOTICE: &str = "1 file(s) exceeded the 102400-byte search limit";

fn search(files: MemoryFileSystem, path: &str) -> DispatchOutcome {
    let context = ToolContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("search-size-session").unwrap(),
        call_id: ToolCallId::new("search-size-call").unwrap(),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let call = ToolCall::local(
        context.call_id.clone(),
        ToolName::new("semantic_search").unwrap(),
        serde_json::json!({"query":"alpha", "path":path}).to_string(),
    );
    let dispatcher = Dispatcher::new(builtin_registry("/managed/skills"), Arc::new(AllowAll));
    assert!(
        dispatcher
            .advertised(&context.host, context.mode)
            .iter()
            .any(|spec| spec.name == call.name)
    );
    block_on(dispatcher.dispatch(&call, &context))
}

fn oversized() -> String {
    format!("alpha hidden candidate\n{}", "x".repeat(FILE_LIMIT))
}

fn assert_size_omission(result: &DispatchOutcome) {
    assert!(result.is_success(), "{}", result.content);
    assert!(
        result.content.contains("results may be incomplete"),
        "{}",
        result.content
    );
    assert!(result.content.contains(SIZE_NOTICE), "{}", result.content);
    assert!(
        !result.content.contains("hidden candidate"),
        "an oversized prefix must not be ranked: {}",
        result.content
    );
}

#[test]
fn an_explicit_oversized_file_is_distinct_from_a_complete_negative_search() {
    let result = search(
        MemoryFileSystem::new().with_file("/w/large.txt", oversized()),
        "large.txt",
    );
    assert_size_omission(&result);
    assert!(result.content.contains("[search] no results for: alpha"));
    assert!(!result.content.contains("could not be read"));
}

#[test]
fn an_oversized_directory_candidate_cannot_look_like_complete_coverage() {
    let result = search(MemoryFileSystem::new().with_file("/w/large.txt", oversized()), ".");
    assert_size_omission(&result);
    assert!(!result.content.contains("could not be read"));
}

#[test]
fn readable_hits_remain_visible_beside_oversized_omissions() {
    let files = MemoryFileSystem::new()
        .with_file("/w/large.txt", oversized())
        .with_file("/w/visible.txt", "alpha readable hit\n");
    let result = search(files, ".");
    assert_size_omission(&result);
    assert!(result.content.contains("visible.txt:1: alpha readable hit"));
    assert!(result.content.contains("[search] 1 results for: alpha"));
}

#[test]
fn oversized_omissions_and_host_failures_have_separate_counts() {
    let files = MemoryFileSystem::new()
        .with_file("/w/large.txt", oversized())
        .with_file("/w/locked.txt", "alpha unavailable\n")
        .with_refused("/w/locked.txt");
    let result = search(files, ".");
    assert_size_omission(&result);
    assert!(result.content.contains("1 file(s) could not be read"));
    assert!(!result.content.contains("2 file(s) could not be read"));
}

#[test]
fn the_size_coverage_notice_survives_the_dispatcher_output_cap() {
    let mut files = MemoryFileSystem::new().with_file("/w/large.txt", oversized());
    for index in 0..40 {
        files = files.with_file(
            format!("/w/visible-{index:02}.txt"),
            format!("alpha{}", "x".repeat(2200)),
        );
    }
    let result = search(files, ".");
    assert_size_omission(&result);
    assert!(result.memory.was_truncated());
    assert!(result.content.len() <= OutputLimit::DEFAULT.max_bytes);
}

#[test]
fn a_file_exactly_at_the_search_limit_is_scored_normally() {
    let content = format!("alpha\n{}", "x".repeat(FILE_LIMIT - "alpha\n".len()));
    let result = search(
        MemoryFileSystem::new().with_file("/w/boundary.txt", content),
        "boundary.txt",
    );
    assert!(result.is_success());
    assert!(result.content.contains("boundary.txt:1: alpha"));
    assert!(!result.content.contains("results may be incomplete"));
}

#[test]
fn a_complete_negative_search_has_no_omission_notice() {
    let result = search(
        MemoryFileSystem::new().with_file("/w/plain.txt", "nothing matches\n"),
        ".",
    );
    assert!(result.is_success());
    assert_eq!(result.content, "[search] no results for: alpha\n");
}

#[test]
fn a_deliberate_binary_skip_keeps_its_existing_policy() {
    let result = search(
        MemoryFileSystem::new().with_bytes("/w/binary.dat", b"alpha\0hidden\n".to_vec()),
        ".",
    );
    assert!(result.is_success());
    assert_eq!(result.content, "[search] no results for: alpha\n");
}

#[test]
fn an_explicit_host_read_failure_keeps_its_error_status() {
    let result = search(
        MemoryFileSystem::new()
            .with_file("/w/locked.txt", "alpha unavailable\n")
            .with_refused("/w/locked.txt"),
        "locked.txt",
    );
    assert_eq!(result.status, ToolStatus::Error);
    assert!(result.content.contains("AccessDenied"));
    assert!(!result.content.contains("search limit"));
}
