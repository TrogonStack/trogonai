use super::decode;
use trogonai_harness_contracts::ToolError;

fn refused(arguments: serde_json::Value) -> String {
    match decode(&arguments) {
        Err(ToolError::InvalidArguments(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_search_carries_its_query_and_whichever_filter_it_has() {
    let request = decode(&serde_json::json!({
        "query": "zig allocators",
        "allowed_domains": ["ziglang.org", "example.com"],
        "blocked_domains": [],
    }))
    .expect("one populated filter and one empty one");

    assert_eq!(request.query, "zig allocators");
    assert_eq!(request.allowed_domains, ["ziglang.org", "example.com"]);
    assert!(request.blocked_domains.is_empty());
    assert!(request.filters().allowed_domains);
    assert!(!request.filters().blocked_domains);
}

#[test]
fn a_search_with_no_filters_asked_for_none() {
    let request = decode(&serde_json::json!({"query": "zig"})).expect("a query on its own");

    assert!(request.allowed_domains.is_empty());
    assert!(request.blocked_domains.is_empty());
    assert_eq!(request.filters(), trogonai_harness_tooling::RequestedFilters::default());
}

#[test]
fn a_call_that_is_not_a_call_says_which_part_is_wrong() {
    assert_eq!(refused(serde_json::json!([])), "web_search arguments must be an object",);
    assert_eq!(
        refused(serde_json::json!({"query": "ok", "extra": true})),
        "web_search field \"extra\" is not supported",
    );
    assert_eq!(refused(serde_json::json!({})), "web_search field \"query\" is required",);
    assert_eq!(
        refused(serde_json::json!({"query": 1})),
        "web_search field \"query\" must be a string",
    );
    assert_eq!(
        refused(serde_json::json!({"query": "a"})),
        "web_search field \"query\" must contain at least two characters",
    );
    assert_eq!(
        refused(serde_json::json!({"query": "zig", "allowed_domains": "example.com"})),
        "web_search field \"allowed_domains\" must be an array of strings",
    );
    assert_eq!(
        refused(serde_json::json!({"query": "zig", "blocked_domains": ["example.com", 1]})),
        "web_search field \"blocked_domains\" item 1 must be a string",
    );
}

#[test]
fn a_query_two_characters_long_is_long_enough_however_it_is_written() {
    assert!(decode(&serde_json::json!({"query": "\u{4f60}\u{597d}"})).is_ok());
    assert_eq!(
        refused(serde_json::json!({"query": "\u{4f60}"})),
        "web_search field \"query\" must contain at least two characters",
    );
}

#[test]
fn a_search_cannot_be_told_where_to_look_and_where_not_to() {
    assert_eq!(
        refused(serde_json::json!({
            "query": "zig allocators",
            "allowed_domains": ["ziglang.org"],
            "blocked_domains": ["example.com"],
        })),
        "web_search accepts only one non-empty domain filter",
    );
}
