use serde_json::json;

use super::*;

const REPLAY: &str = "trogonai-command-replay-0123.bin";

fn labels(arguments: &Value) -> (String, String, String) {
    let presentation = presentation(arguments).expect("a handle names the call");
    (
        presentation.action_label.into_owned(),
        presentation.completed_action_label.into_owned(),
        presentation.label_arg_default.into_owned(),
    )
}

fn triple(a: &str, b: &str, c: &str) -> (String, String, String) {
    (a.to_owned(), b.to_owned(), c.to_owned())
}

#[test]
fn rows_name_what_each_request_reads() {
    assert_eq!(
        labels(&json!({"handle": REPLAY})),
        triple("Reading", "Read", "more command output")
    );
    assert_eq!(
        labels(&json!({"handle": "result-x.txt", "start_byte": 9})),
        triple("Reading", "Read", "more output")
    );
    assert_eq!(
        labels(&json!({"handle": REPLAY, "query": "error:"})),
        triple("Searching", "Searched", "command output")
    );
    assert_eq!(
        labels(&json!({"handle": "result-x", "query": "error:"})),
        triple("Searching", "Searched", "saved output")
    );
    assert_eq!(
        labels(&json!({"handle": "result-x", "query": ""})),
        triple("Reading", "Read", "more output")
    );
    assert_eq!(
        labels(&json!({"handle": "image-result-abc"})),
        triple("Reloading", "Reloaded", "saved images")
    );
    assert_eq!(presentation(&json!({"handle": "  "})), None);
    assert_eq!(presentation(&json!("handle")), None);
}

#[test]
fn display_targets_name_the_source_and_the_query() {
    let range = json!({"handle": REPLAY});
    assert_eq!(
        display_target(&range, Some("zig build test")).as_deref(),
        Some("more output from zig build test")
    );
    assert_eq!(display_target(&range, None), None);

    let search = json!({"handle": REPLAY, "query": "error:"});
    assert_eq!(
        display_target(&search, Some("zig build test")).as_deref(),
        Some("zig build test output for \"error:\"")
    );
    assert_eq!(
        display_target(&search, None).as_deref(),
        Some("command output for \"error:\"")
    );
    assert_eq!(
        display_target(&json!({"handle": "result-x", "query": "needle"}), None).as_deref(),
        Some("saved output for \"needle\"")
    );
    assert_eq!(
        display_target(&json!({"handle": "image-result-abc"}), Some("vision")),
        None
    );
    assert_eq!(display_target(&json!([]), Some("zig build test")), None);
}

#[test]
fn file_url_and_tool_sources_read_the_same_way() {
    let range = json!({"handle": "result-read_file-ab-cd.txt"});
    for source in ["src/main.zig", "https://example.com/a", "clerk.list_users"] {
        assert_eq!(
            display_target(&range, Some(source)),
            Some(format!("more output from {source}"))
        );
    }
}

#[test]
fn search_text_stays_terminal_safe_and_short() {
    let query = format!("\u{1b}[31mred{}", "x".repeat(120));
    let target = display_target(&json!({"handle": "result-x", "query": query}), None).expect("a query names the row");
    assert!(!target.contains('\u{1b}'));
    assert!(target.len() < "saved output for \"\"".len() + MAX_QUERY_LABEL_BYTES + 1);
}

#[test]
fn requested_handles_match_what_the_store_opens() {
    assert_eq!(
        requested_handle(&json!({"handle": " result-shell-abc "})).as_deref(),
        Some("result-shell-abc.txt")
    );
    assert_eq!(
        requested_handle(&json!({"handle": REPLAY, "query": "x"})).as_deref(),
        Some(REPLAY)
    );
    assert_eq!(requested_handle(&json!([])), None);
}
