use super::{
    McpSearchToolsInput, McpSelectToolInput, decode_search, decode_select, selected_tool_message,
    unselectable_tool_message,
};
use trogonai_harness_contracts::ToolError;

fn refused(result: Result<impl std::fmt::Debug, ToolError>) -> String {
    match result {
        Err(ToolError::InvalidArguments(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_search_is_a_query_and_how_much_of_the_catalogue_to_read() {
    assert_eq!(
        decode_search(&serde_json::json!({"query": "deploy", "limit": 5})).expect("a search with a limit"),
        McpSearchToolsInput {
            query: "deploy".to_owned(),
            limit: 5,
        },
    );
}

#[test]
fn a_limit_that_is_not_a_count_leaves_the_search_to_decide() {
    for arguments in [
        serde_json::json!({"query": "deploy"}),
        serde_json::json!({"query": "deploy", "limit": 0}),
        serde_json::json!({"query": "deploy", "limit": -3}),
        serde_json::json!({"query": "deploy", "limit": "5"}),
        serde_json::json!({"query": "deploy", "limit": 1.5}),
        serde_json::json!({"query": "deploy", "limit": null}),
    ] {
        let input = decode_search(&arguments).expect("a nonsense limit is not a refusal");
        assert_eq!(input.limit, 0, "for {arguments}");
    }
}

#[test]
fn a_limit_larger_than_the_machine_counts_to_is_as_far_as_it_counts() {
    let input = decode_search(&serde_json::json!({"query": "deploy", "limit": i64::MAX})).expect("an enormous limit");

    assert_eq!(
        u128::from(u64::try_from(input.limit).expect("a limit fits a u64")),
        u128::from(i64::MAX as u64).min(u128::from(usize::MAX as u64)),
    );
}

#[test]
fn a_search_without_a_query_has_nothing_to_run() {
    assert_eq!(
        refused(decode_search(&serde_json::json!([]))),
        "Invalid mcp_search_tools arguments.",
    );
    assert_eq!(
        refused(decode_search(&serde_json::json!({}))),
        "mcp_search_tools requires a string query.",
    );
    assert_eq!(
        refused(decode_search(&serde_json::json!({"query": 1}))),
        "mcp_search_tools requires a string query.",
    );
}

#[test]
fn a_selection_is_one_exact_name() {
    assert_eq!(
        decode_select(&serde_json::json!({"name": "mcp__db__query"})).expect("a selection"),
        McpSelectToolInput {
            name: "mcp__db__query".to_owned(),
        },
    );
    assert_eq!(
        refused(decode_select(&serde_json::json!("mcp__db__query"))),
        "Invalid mcp_select_tool arguments.",
    );
    assert_eq!(
        refused(decode_select(&serde_json::json!({}))),
        "mcp_select_tool requires an exact dynamic tool name.",
    );
    assert_eq!(
        refused(decode_select(&serde_json::json!({"name": []}))),
        "mcp_select_tool requires an exact dynamic tool name.",
    );
}

#[test]
fn a_name_a_server_chose_is_encoded_before_it_is_read_back() {
    assert_eq!(
        selected_tool_message("a<b>"),
        "Selected dynamic MCP tool `a&lt;b&gt;`. Its executable schema will be available on \
             the next model step; call `a&lt;b&gt;` with arguments matching the selected schema.",
    );
    assert_eq!(
        unselectable_tool_message("a<b>", &[]),
        "Dynamic MCP tool not found or not allowed: a<b>",
    );
    assert_eq!(
        unselectable_tool_message("b", &["mcp_s_a<b>".to_owned()]),
        "Dynamic MCP tool not found or not allowed: b. Closest tools you may select: \
         `mcp_s_a&lt;b&gt;`. Call mcp_select_tool with one of these exact names.",
    );
}
