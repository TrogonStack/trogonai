use crate::test_support::refusal_text;
use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

const MEMORIES: &str = "/home/dev/.trogonai-agent/memories.json";

fn context(files: MemoryFileSystem, home: Option<&str>) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: home.map(PathBuf::from),
        tool_result_store: None,
    }
}

fn answer(context: &ToolContext, arguments: serde_json::Value) -> String {
    block_on(MemoryTool::new().call(arguments, context))
        .expect("the call was answered")
        .content
}

fn refusal(arguments: &serde_json::Value) -> String {
    MemoryTool::new().validate(arguments).expect_err("the call was refused")
}

#[test]
fn a_call_that_names_no_action_names_nothing_the_tool_can_do() {
    assert_eq!(refusal(&serde_json::json!([])), "memory arguments must be an object");
    assert_eq!(refusal(&serde_json::json!({})), "memory field \"action\" is required");
    assert_eq!(
        refusal(&serde_json::json!({"action": 1})),
        "memory field \"action\" must be a string"
    );
    assert_eq!(
        refusal(&serde_json::json!({"action": "replace", "fact": "new value"})),
        "memory field \"action\" must be one of: save, list, clear"
    );
}

#[test]
fn a_host_that_cannot_say_where_home_is_has_nowhere_to_remember_anything() {
    let context = context(MemoryFileSystem::new(), None);
    assert_eq!(
        answer(&context, serde_json::json!({"action": "list"})),
        HOME_UNAVAILABLE
    );
    assert_eq!(
        answer(&context, serde_json::json!({"action": "clear"})),
        HOME_UNAVAILABLE
    );
}

#[test]
fn a_fact_is_remembered_once_and_read_back_as_a_line() {
    let files = MemoryFileSystem::new();
    let context = context(files.clone(), Some("/home/dev"));

    assert_eq!(
        answer(&context, serde_json::json!({"action": "list"})),
        "No saved memories"
    );
    assert_eq!(
        answer(&context, serde_json::json!({"action": "save"})),
        "no fact provided"
    );
    assert_eq!(
        answer(&context, serde_json::json!({"action": "save", "fact": "likes Rust"})),
        "remembered"
    );
    assert_eq!(
        answer(&context, serde_json::json!({"action": "save", "fact": "likes Rust"})),
        "remembered"
    );
    assert_eq!(
        answer(&context, serde_json::json!({"action": "list"})),
        "- likes Rust\n"
    );
    assert_eq!(files.snapshot(MEMORIES).as_deref(), Some("[\n  \"likes Rust\"\n]\n"));

    assert_eq!(
        answer(&context, serde_json::json!({"action": "clear"})),
        "memories cleared"
    );
    assert_eq!(
        answer(&context, serde_json::json!({"action": "list"})),
        "No saved memories"
    );
}

#[test]
fn a_second_fact_is_written_beside_the_first() {
    let files = MemoryFileSystem::new();
    let context = context(files.clone(), Some("/home/dev"));
    answer(&context, serde_json::json!({"action": "save", "fact": "likes Rust"}));
    answer(
        &context,
        serde_json::json!({"action": "save", "fact": "dislikes \"quotes\""}),
    );
    assert_eq!(
        files.snapshot(MEMORIES).as_deref(),
        Some("[\n  \"likes Rust\",\n  \"dislikes \\\"quotes\\\"\"\n]\n")
    );
    assert_eq!(
        answer(&context, serde_json::json!({"action": "list"})),
        "- likes Rust\n- dislikes \"quotes\"\n"
    );
}

#[test]
fn a_file_nobody_can_read_as_memories_is_reported_without_changing_it() {
    for stored in ["not json at all", "{\"action\":\"save\"}", "[1, true, \"kept\"]"] {
        let files = MemoryFileSystem::new().with_file(MEMORIES, stored);
        let context = context(files.clone(), Some("/home/dev"));
        let error = block_on(MemoryTool::new().call(serde_json::json!({"action": "list"}), &context))
            .expect_err("unreadable memories must remain distinguishable from empty memories");
        assert!(refusal_text(&error).contains("valid JSON array of strings"));
        assert_eq!(files.snapshot(MEMORIES).as_deref(), Some(stored));
    }
}

#[test]
fn a_clear_that_left_the_memories_where_they_were_says_so() {
    let files =
        MemoryFileSystem::new().with_file("/home/dev/.trogonai-agent/memories.json/must-survive.txt", "still here");
    let context = context(files.clone(), Some("/home/dev"));

    let error = block_on(MemoryTool::new().call(serde_json::json!({"action": "clear"}), &context))
        .expect_err("the clear failed");
    assert_eq!(error.to_string(), CLEAR_FAILED);
    assert_eq!(
        files
            .snapshot("/home/dev/.trogonai-agent/memories.json/must-survive.txt")
            .as_deref(),
        Some("still here")
    );
}

#[test]
fn clearing_memories_nobody_ever_saved_is_not_a_failure() {
    let context = context(MemoryFileSystem::new(), Some("/home/dev"));
    assert_eq!(
        answer(&context, serde_json::json!({"action": "clear"})),
        "memories cleared"
    );
}

#[test]
fn only_reading_the_memories_back_reads_nothing_else() {
    let tool = MemoryTool::new();
    assert!(tool.call_reads_only(&serde_json::json!({"action": "list"})));
    assert!(!tool.call_reads_only(&serde_json::json!({"action": "save", "fact": "x"})));
    assert!(!tool.call_reads_only(&serde_json::json!({"action": "clear"})));
    assert!(!tool.call_reads_only(&serde_json::json!({"action": "replace"})));
}

#[test]
fn a_listing_is_shown_as_the_reading_it_is() {
    let tool = MemoryTool::new();
    let listing = tool.presentation_for(&serde_json::json!({"action": "list"}));
    assert_eq!(listing.activity_kind, ToolActivityKind::Read);
    assert_eq!(listing.action_label, "Listing");
    assert_eq!(listing.completed_action_label, "Listed");
    assert_eq!(listing.label_arg_kind, LabelArgKind::None);
    assert_eq!(listing.label_arg_default, "memories");

    let saving = tool.presentation_for(&serde_json::json!({"action": "save", "fact": "x"}));
    assert_eq!(saving, tool.presentation());
    assert_eq!(saving.activity_kind, ToolActivityKind::Write);
    assert_eq!(saving.action_label, "Remembering");
    assert_eq!(saving.label_arg_kind, LabelArgKind::Action);
    assert_eq!(saving.label_value(&serde_json::json!({"action": "save"})), Some("save"));
}
