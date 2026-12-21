use std::path::PathBuf;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: None,
        tool_result_store: None,
    }
}

#[test]
fn a_build_with_no_mcp_runtime_behind_it_cannot_search() {
    let failure = block_on(McpSearchToolsTool::new().call(serde_json::json!({"query": "sql"}), &context()))
        .expect_err("there is nothing to search");

    assert!(matches!(failure, ToolError::Failed(_)));
}

#[test]
fn a_build_with_no_mcp_runtime_behind_it_cannot_select() {
    let failure = block_on(McpSelectToolTool::new().call(serde_json::json!({"name": "mcp_db_query"}), &context()))
        .expect_err("there is nothing to select from");

    assert!(matches!(failure, ToolError::Failed(_)));
}

#[test]
fn a_search_with_nothing_to_look_for_is_refused_before_the_catalogue_is_reached() {
    let failure = block_on(McpSearchToolsTool::new().call(serde_json::json!({}), &context()))
        .expect_err("a search needs a query");

    assert!(matches!(failure, ToolError::InvalidArguments(_)));
}

#[test]
fn a_build_with_no_mcp_runtime_behind_it_reaches_no_features() {
    let failure = block_on(McpFeaturesTool::new().call(
        serde_json::json!({"action": "prompt_list", "server": "docs"}),
        &context(),
    ))
    .expect_err("there is no runtime to ask");

    assert!(matches!(failure, ToolError::Failed(_)));
}

#[test]
fn a_runtime_that_serves_no_features_says_so_rather_than_saying_nothing_is_there() {
    let without = block_on(McpFeaturesTool::new().without_features().call(
        serde_json::json!({"action": "prompt_list", "server": "docs"}),
        &context(),
    ))
    .expect_err("the runtime serves no prompts");
    let missing = block_on(McpFeaturesTool::new().call(
        serde_json::json!({"action": "prompt_list", "server": "docs"}),
        &context(),
    ))
    .expect_err("there is no runtime at all");

    assert_ne!(format!("{without}"), format!("{missing}"));
}

#[test]
fn a_feature_call_naming_no_server_is_refused_before_the_runtime_is_reached() {
    let failure = block_on(McpFeaturesTool::new().call(serde_json::json!({"action": "prompt_list"}), &context()))
        .expect_err("a feature call names its server");

    assert!(matches!(failure, ToolError::InvalidArguments(_)));
}

#[test]
fn both_meta_tools_only_ever_read() {
    assert_eq!(McpSearchToolsTool::new().spec().risk, MCP_DISPATCH_RISK);
    assert_eq!(McpSelectToolTool::new().spec().risk, MCP_DISPATCH_RISK);
}
