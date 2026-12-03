use std::sync::Arc;
use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_contracts::{PermissionMode, ToolResultStore, ToolRisk};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

#[derive(Default)]
struct Asked {
    window: Mutex<Vec<(String, WindowStart, usize)>>,
    query: Mutex<Vec<(String, String)>>,
    answer: Option<ToolResultFailure>,
}

#[async_trait]
impl ToolResultStore for Asked {
    async fn read_window(
        &self,
        handle: &str,
        start: WindowStart,
        byte_count: usize,
    ) -> Result<String, ToolResultFailure> {
        self.window
            .lock()
            .expect("nothing else holds the record")
            .push((handle.to_owned(), start, byte_count));
        match &self.answer {
            Some(failure) => Err(failure.clone()),
            None => Ok("a window".to_owned()),
        }
    }

    async fn search(&self, handle: &str, query: &str) -> Result<String, ToolResultFailure> {
        self.query
            .lock()
            .expect("nothing else holds the record")
            .push((handle.to_owned(), query.to_owned()));
        match &self.answer {
            Some(failure) => Err(failure.clone()),
            None => Ok("a search answer".to_owned()),
        }
    }
}

fn context(store: Option<Arc<dyn ToolResultStore>>) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: store,
    }
}

fn answered(store: &Arc<Asked>, arguments: serde_json::Value) -> Result<String, String> {
    let context = context(Some(Arc::clone(store) as Arc<dyn ToolResultStore>));
    match block_on(ReadToolResultTool::new().call(arguments, &context)) {
        Ok(outcome) => Ok(outcome.content),
        Err(error) => Err(error.to_string()),
    }
}

#[test]
fn a_call_naming_no_query_asks_the_store_for_the_window_it_named() {
    let store = Arc::new(Asked::default());
    let answer = answered(
        &store,
        serde_json::json!({"handle": "h.txt", "start_byte": 7, "byte_count": 9}),
    );
    assert_eq!(answer.expect("the window"), "a window");
    assert_eq!(
        *store.window.lock().expect("the record"),
        vec![("h.txt".to_owned(), WindowStart::Byte(7), 9)]
    );
    assert!(store.query.lock().expect("the record").is_empty());
}

#[test]
fn a_call_naming_a_line_asks_the_store_for_a_window_from_that_line_whatever_byte_it_names() {
    let store = Arc::new(Asked::default());
    answered(
        &store,
        serde_json::json!({"handle": "h.txt", "start_line": 2417, "start_byte": 110000}),
    )
    .expect("the window");
    assert_eq!(
        *store.window.lock().expect("the record"),
        vec![("h.txt".to_owned(), WindowStart::Line(2417), READ_DEFAULT_BYTES)]
    );
}

#[test]
fn a_call_naming_a_query_is_a_search_and_not_a_window() {
    let store = Arc::new(Asked::default());
    let answer = answered(
        &store,
        serde_json::json!({"handle": "h.txt", "start_byte": 7, "query": "needle"}),
    );
    assert_eq!(answer.expect("the search answer"), "a search answer");
    assert_eq!(
        *store.query.lock().expect("the record"),
        vec![("h.txt".to_owned(), "needle".to_owned())]
    );
    assert!(store.window.lock().expect("the record").is_empty());
}

#[test]
fn a_call_naming_no_window_asks_for_the_usual_one() {
    let store = Arc::new(Asked::default());
    answered(&store, serde_json::json!({"handle": "h.txt"})).expect("the window");
    assert_eq!(
        *store.window.lock().expect("the record"),
        vec![("h.txt".to_owned(), WindowStart::Byte(1), READ_DEFAULT_BYTES)]
    );
}

#[test]
fn a_handle_nothing_is_held_under_is_answered_with_where_to_find_a_real_one() {
    let store = Arc::new(Asked {
        answer: Some(ToolResultFailure::HandleNotFound),
        ..Asked::default()
    });
    let refusal = answered(&store, serde_json::json!({"handle": "h.txt"})).expect_err("nothing under the handle");
    assert_eq!(
        refusal,
        format!("read_tool_result failed for handle h.txt: ResultHandleNotFound. {NOT_FOUND_ADVICE}")
    );
}

#[test]
fn a_store_that_refused_for_another_reason_is_reported_in_the_word_it_used() {
    let store = Arc::new(Asked {
        answer: Some(ToolResultFailure::Refused("InvalidQuery".to_owned())),
        ..Asked::default()
    });
    let refusal =
        answered(&store, serde_json::json!({"handle": "h.txt", "query": "x"})).expect_err("a store that refused");
    assert_eq!(refusal, "read_tool_result failed for handle h.txt: InvalidQuery");
}

#[test]
fn a_call_with_no_session_store_behind_it_says_so_rather_than_guessing() {
    let refusal = block_on(ReadToolResultTool::new().call(serde_json::json!({"handle": "h.txt"}), &context(None)))
        .expect_err("no store to read from");
    assert_eq!(refusal.to_string(), NO_STORE);
}

#[test]
fn a_call_that_names_no_handle_never_reaches_the_store() {
    let store = Arc::new(Asked::default());
    let refusal = answered(&store, serde_json::json!({"start_byte": 2})).expect_err("no handle named");
    assert!(refusal.contains("requires string field \"handle\""));
    assert!(store.window.lock().expect("the record").is_empty());
}

#[test]
fn the_tool_says_what_it_is_for_and_asks_for_nothing_it_cannot_change() {
    let tool = ReadToolResultTool::new();
    assert_eq!(tool.spec().name.as_str(), "read_tool_result");
    assert_eq!(tool.spec().risk, ToolRisk::ReadOnly);
    assert_eq!(tool.spec().permission_target, PermissionTarget::ToolName);
    assert_eq!(tool.spec().input_schema["required"], serde_json::json!(["handle"]));
}
