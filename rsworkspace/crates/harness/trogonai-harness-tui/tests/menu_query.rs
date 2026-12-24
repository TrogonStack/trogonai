//! MCP menu search count and selection acceptance.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use trogonai_harness_mcp::server_runtime::catalog::PromptSummary;
use trogonai_harness_tui::mcp_menu_presentation::{McpMenuProjection, McpMenuSection};

#[test]
fn mcp_tools_and_prompts_filter_the_same_rows_they_select() {
    let tools = ["great-project-tool", "gpt", "gpt-next"];
    let mut projection = McpMenuProjection {
        tools: &tools,
        ..McpMenuProjection::default()
    };
    projection.state.section = McpMenuSection::Tools;
    projection.state.query = "gpt".into();
    assert_eq!(projection.item_count(), 2);
    assert_eq!(projection.tool_at(0), Some("gpt"));
    assert_eq!(projection.tool_at(1), Some("gpt-next"));
    assert_eq!(projection.tool_at(2), None);
    projection.state.query = "grpt".into();
    assert_eq!(projection.item_count(), 1);
    assert_eq!(projection.tool_at(0), Some("great-project-tool"));

    let prompts = [PromptSummary {
        server_name: "docs".into(),
        name: "review-docs".into(),
        title: None,
        description: Some("read documentation".into()),
        arguments: vec![],
    }];
    projection.prompts = &prompts;
    projection.state.section = McpMenuSection::Prompts;
    projection.state.query = "rvd".into();
    assert_eq!(projection.item_count(), 1);
    assert_eq!(projection.prompt_at(0).unwrap().name, "review-docs");
    projection.state.query = "rdcm".into();
    assert_eq!(projection.item_count(), 0);
}
