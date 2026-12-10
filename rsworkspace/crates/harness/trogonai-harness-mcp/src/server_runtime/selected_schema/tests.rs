use super::*;
use crate::server_runtime::catalog::McpTool;

fn bound(bytes: usize) -> ContextBound<'static> {
    ContextBound {
        effective_bytes: bytes,
        source: "default",
    }
}

fn sample_tool() -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: "search".to_owned(),
        prefixed_name: "mcp_docs_search".to_owned(),
        title: None,
        description: "Finds things".to_owned(),
        input_schema_json: r#"{"type":"object"}"#.to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        search_text: String::new(),
        server_instructions: None,
    }
}

#[test]
fn a_schema_that_fits_is_selected() {
    let tool = sample_tool();
    let result = project(
        &tool,
        None,
        Limits {
            server_instructions: bound(1024),
            selected_schema: bound(4096),
        },
    );
    let ToolSchemaResult::Selected(payload) = result else {
        panic!("expected a selected schema");
    };
    assert!(payload.model_output.contains("mcp_docs_search"));
    assert!(payload.notice.is_none());
}

#[test]
fn a_schema_over_the_byte_limit_is_rejected_with_a_notice() {
    let tool = sample_tool();
    let result = project(
        &tool,
        None,
        Limits {
            server_instructions: bound(1024),
            selected_schema: bound(8),
        },
    );
    let ToolSchemaResult::Rejected(payload) = result else {
        panic!("expected a rejection");
    };
    assert!(payload.model_output.contains("context_limit_rejection"));
    assert!(payload.notice.is_some());
}

#[test]
fn truncated_server_instructions_produce_a_notice() {
    let tool = sample_tool();
    let instructions = "x".repeat(40);
    let result = project(
        &tool,
        Some(&instructions),
        Limits {
            server_instructions: bound(10),
            selected_schema: bound(4096),
        },
    );
    let ToolSchemaResult::Selected(payload) = result else {
        panic!("expected a selected schema");
    };
    assert!(payload.notice.is_some());
    assert!(payload.model_output.contains("context_limit"));
}

#[test]
fn the_model_is_shown_a_schema_without_its_generated_titles() {
    let tool = McpTool {
        input_schema_json: r#"{"properties":{"to":{"description":"Who gets it.","title":"To","type":"string"}},"title":"Input schema for `send`","type":"object"}"#.to_owned(),
        ..sample_tool()
    };
    let result = project(
        &tool,
        None,
        Limits {
            server_instructions: bound(1024),
            selected_schema: bound(4096),
        },
    );
    let ToolSchemaResult::Selected(payload) = result else {
        panic!("expected a selected schema");
    };
    assert!(
        payload.model_output.ends_with(
            r#""inputSchema":{"properties":{"to":{"description":"Who gets it.","type":"string"}},"type":"object"}}"#
        ),
        "{}",
        payload.model_output
    );
}
