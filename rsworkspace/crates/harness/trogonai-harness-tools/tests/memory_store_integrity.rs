#![allow(clippy::expect_used)]
//! Registered memory updates preserve existing facts when storage cannot be read safely.

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_contracts::{AllowAll, PermissionMode, ToolContext};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{DispatchOutcome, Dispatcher};
use trogonai_harness_tools::builtin_tools::builtin_registry;
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

const STORE: &str = "/home/dev/.trogonai-agent/memories.json";
const LIMIT: usize = 1024 * 1024;

fn context(files: MemoryFileSystem, session: &str) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new(session).expect("session id"),
        call_id: ToolCallId::new("memory-call").expect("call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/w")],
        home: Some(PathBuf::from("/home/dev")),
        tool_result_store: None,
    }
}

fn dispatcher() -> Dispatcher {
    Dispatcher::new(builtin_registry("/managed/skills"), Arc::new(AllowAll))
}

fn dispatch(context: &ToolContext, arguments: Value) -> DispatchOutcome {
    let call = ToolCall::local(
        context.call_id.clone(),
        ToolName::new("memory").expect("registered tool name"),
        arguments.to_string(),
    );
    block_on(dispatcher().dispatch(&call, context))
}

fn encoded_fact(fact: &str) -> String {
    format!("[\n  {}\n]\n", serde_json::to_string(fact).expect("string JSON"))
}

fn assert_refused(outcome: &DispatchOutcome, reason: &str) {
    assert_eq!(outcome.status, ToolStatus::Error, "{}", outcome.content);
    assert!(outcome.content.contains(reason), "{}", outcome.content);
}

#[test]
fn a_save_preserves_malformed_stored_bytes_instead_of_replacing_them() {
    for stored in ["not JSON", "{\"saved\":\"fact\"}", "[\"kept\",17]"] {
        let files = MemoryFileSystem::new().with_file(STORE, stored);
        let context = context(files.clone(), "original-session");
        let outcome = dispatch(&context, json!({"action":"save", "fact":"new preference"}));

        assert_refused(&outcome, "valid JSON array of strings");
        assert!(files.snapshot(STORE).as_deref() == Some(stored));
        assert_refused(
            &dispatch(&context, json!({"action":"list"})),
            "valid JSON array of strings",
        );
        assert!(dispatch(&context, json!({"action":"clear"})).is_success());
        assert!(dispatch(&context, json!({"action":"save", "fact":"recovered"})).is_success());
    }
}

#[test]
fn a_save_preserves_non_utf8_stored_bytes() {
    let stored = vec![b'[', b'"', 0xff, b'"', b']'];
    let files = MemoryFileSystem::new().with_bytes(STORE, stored.clone());
    let context = context(files.clone(), "original-session");

    assert_refused(
        &dispatch(&context, json!({"action":"save", "fact":"new preference"})),
        "valid JSON array of strings",
    );
    assert_eq!(
        block_on(files.read(std::path::Path::new(STORE))).expect("stored bytes"),
        stored
    );
}

#[test]
fn an_oversized_existing_store_is_never_replaced_with_a_new_fact() {
    let stored = encoded_fact(&"x".repeat(LIMIT));
    let files = MemoryFileSystem::new().with_file(STORE, &stored);
    let context = context(files.clone(), "original-session");
    let outcome = dispatch(&context, json!({"action":"save", "fact":"new preference"}));

    assert_refused(&outcome, "size limit");
    assert!(files.snapshot(STORE).as_deref() == Some(stored.as_str()));
}

#[test]
fn a_valid_prefix_of_an_oversized_store_is_not_treated_as_the_complete_store() {
    let mut stored = String::from("[\"keep this fact\"]");
    stored.extend(std::iter::repeat_n(' ', LIMIT - stored.len()));
    stored.push('x');
    let files = MemoryFileSystem::new().with_file(STORE, &stored);
    let context = context(files.clone(), "original-session");
    let outcome = dispatch(&context, json!({"action":"save", "fact":"new preference"}));

    assert_refused(&outcome, "size limit");
    assert!(files.snapshot(STORE).as_deref() == Some(stored.as_str()));
}

#[test]
fn a_save_that_would_make_the_store_unreadable_preserves_its_existing_facts() {
    let stored = encoded_fact("already remembered");
    let files = MemoryFileSystem::new().with_file(STORE, &stored);
    let context = context(files.clone(), "original-session");
    let outcome = dispatch(&context, json!({"action":"save", "fact":"x".repeat(LIMIT)}));

    assert_refused(&outcome, "size limit");
    assert!(files.snapshot(STORE).as_deref() == Some(stored.as_str()));
}

#[test]
fn the_write_limit_counts_encoded_bytes_including_json_escapes() {
    let stored = encoded_fact("already remembered");
    let files = MemoryFileSystem::new().with_file(STORE, &stored);
    let context = context(files.clone(), "original-session");
    let fact = "\n".repeat(LIMIT / 2);
    assert!(fact.len() < LIMIT);
    let outcome = dispatch(&context, json!({"action":"save", "fact":fact}));

    assert_refused(&outcome, "size limit");
    assert!(files.snapshot(STORE).as_deref() == Some(stored.as_str()));
}

#[test]
fn a_new_store_one_encoded_byte_over_the_limit_is_rejected_before_creating_it() {
    let fact = "é".repeat((LIMIT - encoded_fact("").len()).div_ceil(2));
    assert!(fact.chars().count() < LIMIT);
    assert_eq!(encoded_fact(&fact).len(), LIMIT + 1);
    let files = MemoryFileSystem::new();
    let context = context(files.clone(), "original-session");

    assert_refused(&dispatch(&context, json!({"action":"save", "fact":fact})), "size limit");
    assert!(files.snapshot(STORE).is_none());
    assert!(!block_on(files.entry_exists(std::path::Path::new("/home/dev/.trogonai-agent"))).expect("directory state"));
}

#[test]
fn an_exact_limit_store_remains_readable_and_duplicate_saves_do_not_change_it() {
    let fact = "x".repeat(LIMIT - encoded_fact("").len());
    let files = MemoryFileSystem::new();
    let first = context(files.clone(), "original-session");
    assert!(dispatch(&first, json!({"action":"save", "fact":fact})).is_success());
    let stored = files.snapshot(STORE).expect("saved facts");
    assert_eq!(stored.len(), LIMIT);

    let resumed = context(files.clone(), "new-session");
    assert!(dispatch(&resumed, json!({"action":"list"})).is_success());
    assert!(dispatch(&resumed, json!({"action":"save", "fact":fact})).is_success());
    assert!(files.snapshot(STORE).as_deref() == Some(stored.as_str()));
    assert_refused(
        &dispatch(&resumed, json!({"action":"save", "fact":"next"})),
        "size limit",
    );
    assert!(files.snapshot(STORE).as_deref() == Some(stored.as_str()));
}

#[test]
fn an_unreadable_store_is_reported_as_unavailable_instead_of_empty() {
    let stored = encoded_fact("already remembered");
    let files = MemoryFileSystem::new().with_file(STORE, &stored).with_refused(STORE);
    let context = context(files.clone(), "original-session");

    assert_refused(&dispatch(&context, json!({"action":"list"})), "permission denied");
    assert_refused(
        &dispatch(&context, json!({"action":"save", "fact":"new preference"})),
        "permission denied",
    );
    assert!(files.snapshot(STORE).as_deref() == Some(stored.as_str()));
}

#[test]
fn a_missing_store_can_be_created_and_recalled_by_a_new_session() {
    let files = MemoryFileSystem::new();
    let first = context(files.clone(), "original-session");
    assert!(dispatch(&first, json!({"action":"list"})).is_success());
    assert!(dispatch(&first, json!({"action":"save", "fact":"prefers concise answers"})).is_success());

    let resumed = context(files.clone(), "new-session");
    let listed = dispatch(&resumed, json!({"action":"list"}));
    assert!(listed.is_success());
    assert_eq!(listed.content, "- prefers concise answers\n");
    assert!(dispatch(&resumed, json!({"action":"clear"})).is_success());
    assert!(files.snapshot(STORE).is_none());
}
