#![allow(clippy::expect_used)]
//! Registered keyword searches distinguish unreadable files from absent matches.

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::{AllowAll, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{DispatchOutcome, Dispatcher, OutputLimit};
use trogonai_harness_tools::builtin_tools::builtin_registry;
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

fn search(files: MemoryFileSystem, path: &str) -> DispatchOutcome {
    let context = ToolContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("search-session").expect("session"),
        call_id: ToolCallId::new("search-call").expect("call"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let call = ToolCall::local(
        context.call_id.clone(),
        ToolName::new("semantic_search").expect("registered tool"),
        json!({"query":"alpha", "path":path}).to_string(),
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

#[test]
fn an_explicit_unreadable_file_is_a_read_failure_instead_of_no_matches() {
    let files = MemoryFileSystem::new()
        .with_file("/w/locked.txt", "alpha hidden here\n")
        .with_refused("/w/locked.txt");

    let result = search(files, "locked.txt");

    assert_eq!(result.status, ToolStatus::Error, "{}", result.content);
    assert!(result.content.contains("AccessDenied"), "{}", result.content);
    assert!(!result.content.contains("no results"));
    assert!(!result.content.contains("alpha hidden here"));
}

#[test]
fn a_directory_search_keeps_readable_hits_and_discloses_unreadable_candidates() {
    let files = MemoryFileSystem::new()
        .with_file("/w/locked.txt", "alpha hidden here\n")
        .with_refused("/w/locked.txt")
        .with_file("/w/visible.txt", "alpha visible here\n");

    let result = search(files, ".");

    assert!(result.is_success(), "{}", result.content);
    assert!(result.content.contains("visible.txt:1: alpha visible here"));
    assert!(result.content.contains("results may be incomplete"));
    assert!(result.content.contains("1 file(s) could not be read"));
    assert!(!result.content.contains("alpha hidden here"));
}

#[test]
fn only_unreadable_candidates_cannot_look_like_a_complete_negative_search() {
    let files = MemoryFileSystem::new()
        .with_file("/w/locked.txt", "alpha\n")
        .with_refused("/w/locked.txt")
        .with_file("/w/also-locked.txt", "alpha\n")
        .with_refused("/w/also-locked.txt");

    let result = search(files, ".");

    assert!(result.is_success(), "{}", result.content);
    assert!(result.content.contains("results may be incomplete"));
    assert!(result.content.contains("2 file(s) could not be read"));
    assert!(result.content.contains("no results"));
}

#[test]
fn a_complete_negative_search_keeps_its_existing_answer() {
    let files = MemoryFileSystem::new().with_file("/w/ordinary.txt", "nothing matches\n");

    let result = search(files, ".");

    assert!(result.is_success());
    assert_eq!(result.content, "[search] no results for: alpha\n");
}

#[test]
fn deliberate_size_and_binary_skips_are_not_reported_as_host_read_failures() {
    let files = MemoryFileSystem::new()
        .with_bytes("/w/binary.dat", b"alpha\0hidden\n".to_vec())
        .with_file("/w/large.txt", format!("alpha{}", "x".repeat(100 * 1024)));

    let result = search(files, ".");

    assert!(result.is_success());
    assert_eq!(
        result.content,
        "... results may be incomplete; 1 file(s) exceeded the 102400-byte search limit\n[search] no results for: alpha\n"
    );
    assert!(!result.content.contains("could not be read"));
}

#[test]
fn the_incomplete_coverage_notice_survives_the_default_dispatcher_output_cap() {
    let mut files = MemoryFileSystem::new()
        .with_file("/w/locked.txt", "alpha hidden here\n")
        .with_refused("/w/locked.txt");
    for index in 0..40 {
        files = files.with_file(
            format!("/w/visible-{index:02}.txt"),
            format!("alpha{}", "x".repeat(2200)),
        );
    }

    let result = search(files, ".");

    assert!(result.is_success());
    assert!(result.memory.was_truncated());
    assert!(result.content.len() <= OutputLimit::DEFAULT.max_bytes);
    assert!(result.content.contains("results may be incomplete"));
    assert!(result.content.contains("1 file(s) could not be read"));
}
