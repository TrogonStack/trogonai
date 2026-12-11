use std::path::Path;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::PermissionMode;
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

fn read(files: MemoryFileSystem, arguments: Value) -> Result<ToolOutcome, ToolError> {
    block_on(ReadTool::new(OutputShape::pi()).call(arguments, &context(files)))
}

fn numbered(count: usize) -> String {
    (1..=count).map(|line| format!("line {line}\n")).collect()
}

#[test]
fn a_whole_file_comes_back_as_written() {
    let files = MemoryFileSystem::new().with_file("/w/notes.txt", "one\ntwo\n");

    let outcome = read(files, json!({"path": "notes.txt"})).expect("read");

    assert!(!outcome.is_error);
    assert_eq!(outcome.content, "one\ntwo\n");
}

#[test]
fn an_offset_and_limit_select_lines_and_say_where_to_read_on() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(10));

    let outcome = read(files, json!({"path": "n.txt", "offset": 3, "limit": 2})).expect("read");

    assert_eq!(
        outcome.content,
        "line 3\nline 4\n[6 more lines in the file; read on with offset 5]"
    );
}

#[test]
fn a_limit_past_the_end_stops_at_the_end_with_no_note() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(3));

    let outcome = read(files, json!({"path": "n.txt", "offset": 2, "limit": 50})).expect("read");

    assert_eq!(outcome.content, "line 2\nline 3\n");
}

#[test]
fn a_long_read_keeps_its_last_lines_and_says_what_it_left_out() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(2_005));

    let outcome = read(files, json!({"path": "n.txt"})).expect("read");

    assert!(
        outcome.content.starts_with("[5 lines and 35 bytes omitted]\nline 6\n"),
        "{}",
        &outcome.content[..60]
    );
    assert!(outcome.content.ends_with("line 2005\n"));
}

#[test]
fn an_offset_past_the_end_is_refused_with_the_line_count() {
    let files = MemoryFileSystem::new().with_file("/w/n.txt", numbered(2));

    let error = read(files, json!({"path": "n.txt", "offset": 3})).expect_err("past the end");

    assert_eq!(
        error.to_string(),
        "invalid arguments: `offset` 3 is past the end of n.txt, which has 2 lines"
    );
}

#[test]
fn an_empty_file_says_so() {
    let files = MemoryFileSystem::new().with_file("/w/empty.txt", "");

    let outcome = read(files, json!({"path": "empty.txt"})).expect("read");

    assert_eq!(outcome.content, "[the file is empty]");
}

#[test]
fn a_missing_file_names_the_path_it_was_given() {
    let error = read(MemoryFileSystem::new(), json!({"path": "gone.txt"})).expect_err("missing");

    assert_eq!(error.to_string(), "gone.txt does not exist");
}

#[test]
fn a_file_outside_the_workspace_is_refused() {
    let files = MemoryFileSystem::new().with_file("/etc/passwd", "root\n");

    let error = read(files, json!({"path": "../etc/passwd"})).expect_err("outside");

    assert_eq!(
        error.to_string(),
        "invalid arguments: ../etc/passwd is outside the workspace"
    );
}

#[test]
fn bytes_that_are_not_text_are_refused() {
    let files = MemoryFileSystem::new().with_bytes("/w/blob", vec![0xff, 0xfe, 0x00]);

    let error = read(files, json!({"path": "blob"})).expect_err("binary");

    assert_eq!(error.to_string(), "blob is not UTF-8 text; look into it with bash");
}

#[test]
fn arguments_are_checked_before_the_call() {
    let tool = ReadTool::new(OutputShape::pi());

    assert!(tool.validate(&json!({"path": "a"})).is_ok());
    assert!(tool.validate(&json!({"path": "a", "offset": 0})).is_err());
    assert!(tool.validate(&json!({"path": ""})).is_err());
    assert!(tool.validate(&json!({})).is_err());
    assert!(tool.call_reads_only(&json!({"path": "a"})));
}

#[test]
fn the_tool_is_named_read_and_takes_a_path_an_offset_and_a_limit() {
    let tool = ReadTool::new(OutputShape::pi());

    assert_eq!(tool.spec().name.as_str(), "read");
    assert_eq!(tool.spec().risk, ToolRisk::ReadOnly);
    let schema = &tool.spec().input_schema;
    assert_eq!(schema["required"], json!(["path"]));
    assert_eq!(schema["properties"]["offset"]["minimum"], json!(1));
    assert_eq!(schema["properties"]["limit"]["type"], json!("integer"));
}
