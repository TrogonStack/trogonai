use super::{READ_DEFAULT_BYTES, READ_MAX_BYTES, decode};
use trogonai_harness_contracts::{ToolError, WindowStart};

fn refused(arguments: serde_json::Value) -> String {
    match decode(&arguments) {
        Err(ToolError::InvalidArguments(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_call_carries_a_window_or_a_query() {
    let input = decode(&serde_json::json!({
        "handle": "h.txt",
        "start_byte": 2,
        "byte_count": 9,
        "query": "needle",
    }))
    .expect("a complete call");

    assert_eq!(input.handle, "h.txt");
    assert_eq!(input.start, WindowStart::Byte(2));
    assert_eq!(input.byte_count, 9);
    assert_eq!(input.query.as_deref(), Some("needle"));
}

#[test]
fn a_call_that_names_no_window_gets_the_default_one() {
    let input = decode(&serde_json::json!({"handle": "h.txt"})).expect("a handle on its own");

    assert_eq!(input.start, WindowStart::Byte(1));
    assert_eq!(input.byte_count, READ_DEFAULT_BYTES);
    assert_eq!(input.query, None);
}

#[test]
fn a_named_line_is_where_the_window_starts() {
    let input = decode(&serde_json::json!({"handle": "h.txt", "start_line": 40})).expect("a line to start at");

    assert_eq!(input.start, WindowStart::Line(40));
}

#[test]
fn a_line_counts_from_one() {
    assert_eq!(
        refused(serde_json::json!({"handle": "h.txt", "start_line": 0})),
        "read_tool_result field \"start_line\" must be a positive integer",
    );
}

#[test]
fn a_window_wider_than_the_ceiling_is_the_ceiling() {
    let input = decode(&serde_json::json!({"handle": "h.txt", "byte_count": 1_000_000}))
        .expect("an oversized window is narrowed, not refused");

    assert_eq!(input.byte_count, READ_MAX_BYTES);
}

#[test]
fn a_handle_is_matched_exactly_so_it_is_trimmed_first() {
    let input = decode(&serde_json::json!({"handle": " h.txt\n"})).expect("a handle copied with space");

    assert_eq!(input.handle, "h.txt");
    assert_eq!(
        refused(serde_json::json!({"handle": "   "})),
        "read_tool_result field \"handle\" must not be empty",
    );
    assert_eq!(
        refused(serde_json::json!({"handle": "  ", "start_byte": 0})),
        "read_tool_result field \"start_byte\" must be a positive integer",
    );
}

#[test]
fn a_call_that_is_not_a_call_says_which_part_is_wrong() {
    assert_eq!(
        refused(serde_json::json!([])),
        "read_tool_result arguments must be an object",
    );
    assert_eq!(
        refused(serde_json::json!({})),
        "read_tool_result requires string field \"handle\"",
    );
    assert_eq!(
        refused(serde_json::json!({"handle": 1})),
        "read_tool_result field \"handle\" must be a string",
    );
    assert_eq!(
        refused(serde_json::json!({"handle": "h", "start_byte": 0})),
        "read_tool_result field \"start_byte\" must be a positive integer",
    );
    assert_eq!(
        refused(serde_json::json!({"handle": "h", "byte_count": "9"})),
        "read_tool_result field \"byte_count\" must be a positive integer",
    );
    assert_eq!(
        refused(serde_json::json!({"handle": "h", "query": 1})),
        "read_tool_result field \"query\" must be a string",
    );
}
