use std::path::Path;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

fn context(files: MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![Path::new("/w").to_path_buf()],
        home: None,
        tool_result_store: None,
    }
}

fn edit(files: &MemoryFileSystem, arguments: Value) -> Result<ToolOutcome, ToolError> {
    block_on(EditTool::new().call(arguments, &context(files.clone())))
}

fn contents(files: &MemoryFileSystem, path: &str) -> String {
    block_on(files.read_to_string(Path::new(path))).expect("file reads")
}

#[test]
fn the_one_matching_place_is_replaced() {
    let files = MemoryFileSystem::new().with_file("/w/a.rs", "fn a() {}\nfn b() {}\n");

    let outcome = edit(
        &files,
        json!({"path": "a.rs", "old_text": "fn b() {}", "new_text": "fn b() -> u8 { 1 }"}),
    )
    .expect("edited");

    assert!(!outcome.is_error);
    assert_eq!(outcome.content, "Replaced one place in a.rs.");
    assert_eq!(outcome.touched_paths, vec![Path::new("/w/a.rs").to_path_buf()]);
    assert_eq!(contents(&files, "/w/a.rs"), "fn a() {}\nfn b() -> u8 { 1 }\n");
}

#[test]
fn text_found_nowhere_leaves_the_file_alone() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "alpha\n");

    let error = edit(
        &files,
        json!({"path": "a.txt", "old_text": "beta", "new_text": "gamma"}),
    )
    .expect_err("absent");

    assert_eq!(error.to_string(), "`old_text` was not found in a.txt");
    assert_eq!(contents(&files, "/w/a.txt"), "alpha\n");
}

#[test]
fn text_found_twice_leaves_the_file_alone() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "x = 1\nx = 1\n");

    let error = edit(
        &files,
        json!({"path": "a.txt", "old_text": "x = 1", "new_text": "x = 2"}),
    )
    .expect_err("twice");

    assert_eq!(
        error.to_string(),
        "`old_text` matches more than one place in a.txt; include more of the text around it so it matches one"
    );
    assert_eq!(contents(&files, "/w/a.txt"), "x = 1\nx = 1\n");
}

#[test]
fn places_that_overlap_count_as_more_than_one() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "aaa");

    let error = edit(&files, json!({"path": "a.txt", "old_text": "aa", "new_text": "b"})).expect_err("overlap");

    assert_eq!(
        error.to_string(),
        "`old_text` matches more than one place in a.txt; include more of the text around it so it matches one"
    );
    assert_eq!(contents(&files, "/w/a.txt"), "aaa");
}

#[test]
fn a_multibyte_match_is_replaced_whole() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "café ☕ time\n");

    edit(&files, json!({"path": "a.txt", "old_text": "☕", "new_text": "tea"})).expect("edited");

    assert_eq!(contents(&files, "/w/a.txt"), "café tea time\n");
}

#[test]
fn a_missing_file_names_the_path_it_was_given() {
    let error = edit(
        &MemoryFileSystem::new(),
        json!({"path": "gone.txt", "old_text": "a", "new_text": "b"}),
    )
    .expect_err("missing");

    assert_eq!(error.to_string(), "gone.txt does not exist");
}

#[test]
fn a_file_outside_the_workspace_is_refused() {
    let files = MemoryFileSystem::new().with_file("/etc/hosts", "localhost\n");

    let error = edit(
        &files,
        json!({"path": "/etc/hosts", "old_text": "localhost", "new_text": "x"}),
    )
    .expect_err("outside");

    assert_eq!(
        error.to_string(),
        "invalid arguments: /etc/hosts is outside the workspace"
    );
    assert_eq!(contents(&files, "/etc/hosts"), "localhost\n");
}

#[test]
fn arguments_are_checked_before_the_call() {
    let tool = EditTool::new();

    assert!(
        tool.validate(&json!({"path": "a", "old_text": "x", "new_text": ""}))
            .is_ok()
    );
    assert!(
        tool.validate(&json!({"path": "a", "old_text": "", "new_text": "y"}))
            .is_err()
    );
    assert!(
        tool.validate(&json!({"path": "a", "old_text": "x", "new_text": "x"}))
            .is_err()
    );
    assert!(tool.validate(&json!({"path": "a", "old_text": "x"})).is_err());
}

#[test]
fn the_tool_is_named_edit_and_takes_a_path_and_two_texts() {
    let tool = EditTool::new();

    assert_eq!(tool.spec().name.as_str(), "edit");
    assert!(tool.requires_approval());
    assert_eq!(
        tool.spec().input_schema["required"],
        json!(["path", "old_text", "new_text"])
    );
}

#[test]
fn the_shared_constructor_keeps_the_original_schema_and_identity() {
    let shared = EditTool::new();
    let presented = EditTool::presented(EditPresentation::Shared);

    assert_eq!(shared.spec().input_schema, presented.spec().input_schema);
    assert_eq!(shared.spec().name, presented.spec().name);
    assert_eq!(shared.spec().permission_target, presented.spec().permission_target);
    assert_eq!(shared.edit_presentation(), EditPresentation::Shared);
}

#[test]
fn a_program_may_call_it_because_it_declares_the_change_it_makes() {
    let tool = EditTool::new();
    assert!(tool.script_callable());
    assert_eq!(
        tool.declared_file_change(),
        Some(trogonai_harness_contracts::FileChangeKind::Edit)
    );
}
