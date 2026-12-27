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

fn write(files: &MemoryFileSystem, arguments: Value) -> Result<ToolOutcome, ToolError> {
    block_on(WriteTool::new().call(arguments, &context(files.clone())))
}

fn contents(files: &MemoryFileSystem, path: &str) -> String {
    block_on(files.read_to_string(Path::new(path))).expect("file reads")
}

#[test]
fn a_new_file_is_written_with_its_directories() {
    let files = MemoryFileSystem::new();

    let outcome = write(&files, json!({"path": "src/new/a.txt", "content": "hello\n"})).expect("written");

    assert!(!outcome.is_error);
    assert_eq!(outcome.content, "Wrote 6 bytes to src/new/a.txt.");
    assert_eq!(outcome.touched_paths, vec![Path::new("/w/src/new/a.txt").to_path_buf()]);
    assert_eq!(contents(&files, "/w/src/new/a.txt"), "hello\n");
}

#[test]
fn an_existing_file_is_replaced_whole() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "old and longer\n");

    write(&files, json!({"path": "/w/a.txt", "content": "new\n"})).expect("written");

    assert_eq!(contents(&files, "/w/a.txt"), "new\n");
}

#[test]
fn empty_content_leaves_an_empty_file() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "something\n");

    let outcome = write(&files, json!({"path": "a.txt", "content": ""})).expect("written");

    assert_eq!(outcome.content, "Wrote 0 bytes to a.txt.");
    assert_eq!(contents(&files, "/w/a.txt"), "");
}

#[test]
fn a_directory_is_not_written_over() {
    let files = MemoryFileSystem::new().with_file("/w/src/a.txt", "kept\n");

    let error = write(&files, json!({"path": "src", "content": "x"})).expect_err("directory");

    assert_eq!(error.to_string(), "src is a directory, not a file");
    assert_eq!(contents(&files, "/w/src/a.txt"), "kept\n");
}

#[test]
fn a_file_outside_the_workspace_is_refused() {
    let files = MemoryFileSystem::new();

    let error = write(&files, json!({"path": "../escape.txt", "content": "x"})).expect_err("outside");

    assert_eq!(
        error.to_string(),
        "invalid arguments: ../escape.txt is outside the workspace"
    );
}

#[test]
fn arguments_are_checked_before_the_call() {
    let tool = WriteTool::new();

    assert!(tool.validate(&json!({"path": "a", "content": ""})).is_ok());
    assert!(tool.validate(&json!({"path": "a"})).is_err());
    assert!(tool.validate(&json!({"path": " ", "content": "x"})).is_err());
    assert!(tool.validate(&json!({"path": "a", "content": 3})).is_err());
}

#[test]
fn pi_file_schema_keeps_write_validation_and_approval_independent_of_extra_keys() {
    let shared = WriteTool::new();
    let pi = WriteTool::presented(WritePresentation::Pi);
    let schema = &pi.spec().input_schema;
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], json!(["path", "content"]));
    assert_eq!(schema["properties"]["path"]["type"], "string");
    assert_eq!(schema["properties"]["content"]["type"], "string");
    assert!(schema.get("additionalProperties").is_none());
    assert_eq!(shared.spec().input_schema["additionalProperties"], false);
    assert_eq!(shared.spec().permission_target, pi.spec().permission_target);
    assert_eq!(shared.spec().risk, pi.spec().risk);
    assert!(pi.requires_approval());
    assert!(pi.validate(&json!({"path": "a", "content": 3})).is_err());
    let outside = json!({"path": "../outside", "content": "x"});
    let result = block_on(pi.call(outside, &context(MemoryFileSystem::new())));
    assert!(matches!(result, Err(ToolError::InvalidArguments(_))));
}

#[test]
fn the_tool_is_named_write_and_takes_a_path_and_content() {
    let tool = WriteTool::new();

    assert_eq!(tool.spec().name.as_str(), "write");
    assert!(tool.requires_approval());
    assert_eq!(tool.spec().input_schema["required"], json!(["path", "content"]));
}

#[test]
fn a_program_may_call_it_because_it_declares_the_change_it_makes() {
    let tool = WriteTool::new();
    assert!(tool.script_callable());
    assert_eq!(
        tool.declared_file_change(),
        Some(trogonai_harness_contracts::FileChangeKind::Write)
    );
}
