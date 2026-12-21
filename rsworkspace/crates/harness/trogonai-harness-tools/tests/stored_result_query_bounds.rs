#![allow(clippy::expect_used)]
//! Stored-result queries remain bounded and retain their continuation information.

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_contracts::{AllowAll, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};
use trogonai_harness_tooling::{DispatchOutcome, Dispatcher, OutputLimit};
use trogonai_harness_tools::builtin_tools::builtin_registry;
use trogonai_harness_tools::read_tool_result::READ_MAX_BYTES;
use trogonai_harness_tools::result_store::{PREVIEW_BYTES, SessionToolResults, store_large_result};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName};

fn stored(text: &str) -> (ToolContext, String) {
    let root = MemoryPrivateDir::new();
    let dir: Arc<dyn PrivateDirHandle> = root;
    let mut capability = block_on(SessionChildCapability::init(
        Arc::clone(&dir),
        "/profile/sessions/query",
        Mode::Writable,
    ))
    .expect("session capability");
    let handle =
        block_on(store_large_result(&mut capability, "source-call", "run_command", text)).expect("stored text");
    let context = ToolContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("query-session").expect("session"),
        call_id: ToolCallId::new("query-call").expect("call"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: None,
        tool_result_store: Some(Arc::new(SessionToolResults::new(dir, "/profile/sessions/query"))),
    };
    (context, handle.as_str().to_owned())
}

fn dispatch(context: &ToolContext, arguments: Value, limit: usize) -> DispatchOutcome {
    let dispatcher = Dispatcher::new(builtin_registry("/managed/skills"), Arc::new(AllowAll))
        .with_limit(OutputLimit { max_bytes: limit });
    let call = ToolCall::local(
        context.call_id.clone(),
        ToolName::new("read_tool_result").expect("tool"),
        arguments.to_string(),
    );
    let outcome = block_on(dispatcher.dispatch(&call, context));
    assert!(outcome.is_success(), "{}", outcome.content);
    outcome
}

fn query(context: &ToolContext, handle: &str, query: &str, limit: usize) -> String {
    dispatch(context, json!({"handle":handle,"query":query}), limit).content
}

fn assert_bounded_frame(output: &str) {
    assert!(
        output.len() <= READ_MAX_BYTES,
        "query exceeded its own byte ceiling: {} bytes",
        output.len()
    );
    assert!(output.ends_with("</tool_result_query>"));
}

#[test]
fn a_long_matching_line_cannot_exceed_the_query_ceiling() {
    let text = format!("needle{}", "x".repeat(READ_MAX_BYTES * 2));
    let (context, handle) = stored(&text);
    let output = query(&context, &handle, "needle", READ_MAX_BYTES * 8);
    assert_bounded_frame(&output);
    assert!(output.contains("1|start_byte=1|needle"));
    assert!(output.contains("query output truncated"));
}

#[test]
fn the_default_dispatcher_retains_the_query_closing_frame_and_continuation() {
    let text = format!("needle{}", "x".repeat(READ_MAX_BYTES * 2));
    let (context, handle) = stored(&text);
    let output = query(&context, &handle, "needle", OutputLimit::DEFAULT.max_bytes);
    assert_bounded_frame(&output);
    assert!(output.contains("use start_byte="));
}

#[test]
fn a_truncated_unicode_line_can_be_resumed_at_its_first_omitted_byte() {
    let text = format!("needle{}", "界".repeat(READ_MAX_BYTES));
    let (context, handle) = stored(&text);
    let output = query(&context, &handle, "needle", READ_MAX_BYTES * 8);
    assert_bounded_frame(&output);
    let start = output
        .split_once("use start_byte=")
        .expect("continuation offset")
        .1
        .split(|character: char| !character.is_ascii_digit())
        .next()
        .expect("offset digits")
        .parse::<usize>()
        .expect("byte offset");
    assert!(start > 1 && text.is_char_boundary(start - 1));
    let prefix = output.split_once("1|start_byte=1|").expect("matching line").1;
    assert!(prefix.starts_with(&text[..start - 1]));
    let resumed = dispatch(
        &context,
        json!({"handle":handle,"start_byte":start,"byte_count":99}),
        OutputLimit::DEFAULT.max_bytes,
    );
    assert!(resumed.content.contains(&text[start - 1..start - 1 + 99]));
    assert!(resumed.content.ends_with("</tool_result>"));
}

#[test]
fn an_expanding_query_echo_cannot_exceed_the_query_ceiling() {
    let (context, handle) = stored("small stored result");
    let query_text = format!("begin{}end", "\u{1}".repeat(READ_MAX_BYTES));
    let output = query(&context, &handle, &query_text, READ_MAX_BYTES * 8);
    assert_bounded_frame(&output);
    assert!(output.contains("query display truncated"));
    assert!(output.contains("(no matches)"));
}

#[test]
fn a_shortened_query_display_still_matches_the_full_query() {
    let query_text = "a".repeat(PREVIEW_BYTES + 200);
    let (context, handle) = stored(&"a".repeat(PREVIEW_BYTES + 1));
    let output = query(&context, &handle, &query_text, READ_MAX_BYTES * 8);
    assert_bounded_frame(&output);
    assert!(output.contains("query display truncated"));
    assert!(output.contains("(no matches)"));
    assert!(!output.contains("1|"));
}

#[test]
fn a_line_limit_discloses_the_continuation_instead_of_looking_complete() {
    let (context, handle) = stored(&"needle\n".repeat(51));
    let output = query(&context, &handle, "needle", READ_MAX_BYTES * 8);
    assert_bounded_frame(&output);
    assert_eq!(output.matches("|needle\n").count(), 50);
    assert!(output.contains("query output truncated"));
    assert!(output.contains("start_byte=351"));
}

#[test]
fn an_uncut_query_preserves_literal_matching_and_line_numbers() {
    let (context, handle) = stored("alpha\n\"quoted\"\nomega\n");
    let output = query(&context, &handle, "\"quoted\"", READ_MAX_BYTES * 8);
    assert_eq!(
        output,
        format!(
            "<tool_result_query handle=\"{handle}\">\nquery: \"\\\"quoted\\\"\"\n2|start_byte=7|\"quoted\"\n</tool_result_query>"
        )
    );
}
